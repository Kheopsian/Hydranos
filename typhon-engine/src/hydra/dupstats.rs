//! How much payload is held more than once, for the Config tab.
//!
//! The count reads the whole content index, seconds over a million torrents. A
//! request never carries it: one count runs at a time, on a thread of its own,
//! and the requests read the last one. A small library is counted within the
//! request's short wait, so it always reads the present.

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

/// The last count, a new one started when it is too old. `None` while the
/// first one is still running.
pub async fn summary(store: &Arc<StoreLock>) -> Option<Result<Summary, String>> {
    let slot = || store.duplicates.0.lock().unwrap_or_else(|e| e.into_inner());
    let mut done = {
        let mut s = slot();
        if let Some((at, took, r)) = &s.last {
            if at.elapsed() < (*took * WORTH).min(MAX_AGE) {
                return Some(r.clone());
            }
        }
        match &s.running {
            Some(rx) => rx.clone(),
            None => {
                let (tx, rx) = tokio::sync::watch::channel(());
                s.running = Some(rx.clone());
                let store = store.clone();
                tokio::task::spawn_blocking(move || {
                    // Dropped last, however this ends: it wakes who waits.
                    let _tx = tx;
                    let t0 = Instant::now();
                    let r =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| count(&store)))
                            .unwrap_or_else(|_| Err(anyhow::anyhow!("the count failed")))
                            .map_err(|e| e.to_string());
                    let mut s = store.duplicates.0.lock().unwrap_or_else(|e| e.into_inner());
                    s.last = Some((Instant::now(), t0.elapsed(), r));
                    s.running = None;
                });
                rx
            }
        }
    };
    // Ends with an error when the sender is dropped: the count is over.
    let _ = tokio::time::timeout(WAIT, done.changed()).await;
    let s = slot();
    s.last.as_ref().map(|(_, _, r)| r.clone())
}
