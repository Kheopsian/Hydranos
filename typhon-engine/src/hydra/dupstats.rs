//! How much payload is held more than once, for the Config tab.
//!
//! The count reads the whole content index, about a minute over a million
//! torrents. A request never carries it: one count runs at a time, on a thread
//! of its own, and the requests read the last one, with word of a newer one on
//! its way. A small library is counted within the request's short wait, so it
//! always reads the present.

use crate::store::StoreLock;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a request waits for the count it started or found running.
const WAIT: Duration = Duration::from_millis(1500);

/// A count is good for this many times what it took...
const WORTH: u32 = 30;
/// ...and never for longer than this.
const MAX_AGE: Duration = Duration::from_secs(600);

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Summary {
    pub groups: usize,
    pub torrents: usize,
    pub same_location: usize,
    pub separate: usize,
    pub shared_files: usize,
    pub distinct_files: usize,
    pub unmeasured: usize,
    pub cross_seed_torrents: usize,
}

#[derive(Default)]
struct Slot {
    last: Option<(Instant, Duration, Result<Summary, String>)>,
    running: Option<tokio::sync::watch::Receiver<()>>,
}

#[derive(Default)]
pub struct Counted(Mutex<Slot>);

pub fn count(store: &StoreLock) -> anyhow::Result<Summary> {
    let mut s = Summary::default();
    store.for_each_duplicate_group(|g| {
        s.groups += 1;
        s.torrents += g.len();
        if g.iter().all(|m| m.save_path == g[0].save_path) {
            s.same_location += 1;
        } else {
            s.separate += 1;
        }
        // Metadata identifies management, never physical disk sharing.
        s.cross_seed_torrents += g
            .iter()
            .filter(|m| m.category == "cross-seed-link" || m.tags.iter().any(|t| t == "cross-seed"))
            .count();
        let measurements: Vec<_> = g.iter().map(|m| m.stats.as_deref()).collect();
        match crate::linkindex::shared_payload_files(&measurements) {
            Some(true) => s.shared_files += 1,
            Some(false) => s.distinct_files += 1,
            None => s.unmeasured += 1,
        }
    })?;
    Ok(s)
}

/// What a request is told.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// The last count. `None` until the first one is over.
    pub last: Option<Result<Summary, String>>,
    /// A newer count is running: ask again for it.
    pub counting: bool,
}

/// Count on a thread of its own, not the runtime's: a runtime waits for its
/// blocking tasks before it ends, and the daemon would stop a minute late.
fn start(store: &Arc<StoreLock>) -> std::io::Result<tokio::sync::watch::Receiver<()>> {
    let (tx, rx) = tokio::sync::watch::channel(());
    let store = store.clone();
    std::thread::Builder::new()
        .name("dup-count".into())
        .spawn(move || {
            // Dropped last, however this ends: it wakes who waits.
            let _tx = tx;
            let t0 = Instant::now();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| count(&store)))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("the count failed")))
                .map_err(|e| e.to_string());
            let mut s = store.duplicates.0.lock().unwrap_or_else(|e| e.into_inner());
            s.last = Some((Instant::now(), t0.elapsed(), r));
            s.running = None;
        })?;
    Ok(rx)
}

/// The last count, a new one started when it is too old.
pub async fn summary(store: &Arc<StoreLock>) -> Answer {
    let slot = || store.duplicates.0.lock().unwrap_or_else(|e| e.into_inner());
    let mut done = {
        let mut s = slot();
        if let Some((at, took, r)) = &s.last {
            if at.elapsed() < (*took * WORTH).min(MAX_AGE) {
                return Answer {
                    last: Some(r.clone()),
                    counting: false,
                };
            }
        }
        match &s.running {
            Some(rx) => rx.clone(),
            None => match start(store) {
                Ok(rx) => s.running.insert(rx).clone(),
                Err(e) => {
                    return Answer {
                        last: Some(Err(format!("cannot start the count: {e}"))),
                        counting: false,
                    }
                }
            },
        }
    };
    // Ends with an error when the sender is dropped: the count is over.
    let _ = tokio::time::timeout(WAIT, done.changed()).await;
    let s = slot();
    Answer {
        last: s.last.as_ref().map(|(_, _, r)| r.clone()),
        counting: s.running.is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn store() -> Arc<StoreLock> {
        let s = Store::open_in_memory().unwrap();
        s.ensure_content_index().unwrap();
        s.ensure_link_index().unwrap();
        Arc::new(StoreLock::new(s))
    }

    /// An old count is given with word that a newer one is running, so that
    /// the page asks again instead of keeping yesterday's figures.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_old_count_says_a_newer_one_is_coming() {
        let store = store();
        let old = Summary {
            groups: 7,
            ..Default::default()
        };
        store.duplicates.0.lock().unwrap().last =
            Some((Instant::now(), Duration::ZERO, Ok(old.clone())));
        let (up, held) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let s = store.clone();
        let holder = std::thread::spawn(move || {
            let _g = s.lock().unwrap();
            up.send(()).unwrap();
            let _ = wait.recv_timeout(Duration::from_secs(10));
        });
        held.recv().unwrap();
        let a = summary(&store).await;
        let _ = release.send(());
        holder.join().unwrap();
        assert_eq!((a.last, a.counting), (Some(Ok(old)), true));
        for _ in 0..100 {
            let a = summary(&store).await;
            if !a.counting {
                assert_eq!(a.last, Some(Ok(Summary::default())), "counted again");
                return;
            }
        }
        panic!("the new count never came");
    }

    /// The daemon stops without waiting for a count.
    #[test]
    fn a_running_count_does_not_hold_up_the_stop() {
        let store = store();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        // The count cannot end while this is held.
        let held = store.lock().unwrap();
        let a = rt.block_on(summary(&store));
        assert!(a.counting);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(rt);
            let _ = tx.send(());
        });
        let stopped = rx.recv_timeout(Duration::from_secs(5));
        drop(held);
        assert!(stopped.is_ok(), "the stop waited for the count");
    }
}
