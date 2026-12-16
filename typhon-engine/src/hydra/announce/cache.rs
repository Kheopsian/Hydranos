//! What the trackers last said about each torrent.
//!
//! An announce is the only place the swarm's size is ever known: the engine's
//! own view is connected peers, which is zero for a torrent nobody is talking
//! to right now. 3.x kept these counts in the Go front's cache; here they are
//! kept where they are produced.
//!
//! Two things read it. The trackers tab shows it. The download slot manager
//! ranks by it -- and that is why it matters: ranking by connected peers made
//! the priority effectively random, because a parked torrent reports none.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use typhon_engine::torrent::meta::InfoHash;

/// The host part of a tracker announce URL (a bare host is returned as it
/// is). Port and path are dropped: the tab groups by host, and
/// `tracker.example:2810` and `tracker.example` are the same tracker to an
/// operator. Borrowed from `tracker`, so a caller that interns it allocates
/// only for a host it has never seen.
pub(crate) fn host_of(tracker: &str) -> &str {
    let s = tracker.split("://").nth(1).unwrap_or(tracker);
    s.split(['/', ':']).next().unwrap_or("")
}

/// The last answer one tracker gave about one torrent.
///
/// One of these is kept per torrent that ever got an answer, so every field
/// is paid 300k times over.
#[derive(Debug, Clone)]
pub struct Entry {
    /// Seeders, as the tracker counts them.
    pub complete: i64,
    /// Leechers.
    pub incomplete: i64,
    /// The tracker that answered, by host as `host_of` gives it, and shared
    /// (`intern_host`): a few hosts answer for a whole catalogue. Not the
    /// announce URL, which is long and carries the passkey.
    pub host: Arc<str>,
    pub at: Instant,
}

/// What one announce self-check observed about our own presence.
///
/// Three states, not a boolean. A tracker usually omits the announcing peer
/// from its own answer, so "absent" alone proves nothing. What does prove
/// something is an ASYMMETRY: seen in one family and not the other means the
/// tracker kept one address and dropped the other -- either it dedups by peer
/// id, or one family never reached it. That is the failure that cost us three
/// days of upload in September 2026, and it is invisible from inside.
#[derive(Clone, Debug)]
pub struct Verify {
    pub at: Instant,
    /// Our listen port seen on an IPv4 address in the returned peer list.
    pub v4: bool,
    /// ... and on an IPv6 one.
    pub v6: bool,
    /// The tracker returned fewer peers than we asked for, so the list was
    /// whole and an absence is real rather than a truncation.
    pub conclusive: bool,
    pub swarm: i64,
}

impl Verify {
    /// One word for the interface.
    pub fn verdict(&self) -> &'static str {
        match (self.v4, self.v6, self.conclusive) {
            (true, true, _) => "ok",
            (true, false, true) => "v6_missing",
            (false, true, true) => "v4_missing",
            (false, false, true) => "absent",
            _ => "unknown",
        }
    }
}

/// How far back the error counts look. Everything older is forgotten.
const WINDOW_MINS: u64 = 60;

/// Minutes since this process started.
///
/// Monotonic on purpose: an epoch clock can step backwards (NTP, or the RTC
/// fixups this fleet has already been bitten by) and a bucket index that moves
/// backwards would drop counts that are still inside the window.
fn now_min() -> u64 {
    static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed().as_secs() / 60
}

/// One-minute buckets over the last hour, oldest first.
///
/// A deque of (minute, count) rather than a fixed [u64; 60]: a tracker that
/// fails twice a day holds two entries instead of sixty zeroes, and expiry is
/// a pop from the front instead of a scan.
#[derive(Default, Debug)]
struct Window {
    buckets: std::collections::VecDeque<(u64, u64)>,
    /// The distinct messages behind the count, most recent last. A class says
    /// which gesture an error calls for; only the tracker's own words say what
    /// "other" was, or which torrent it refused.
    samples: Vec<ErrorSample>,
}

/// Distinct messages kept per (host, class). Enough to tell two causes apart,
/// few enough that a tracker failing 26 000 times an hour costs five strings.
const SAMPLES_PER_CLASS: usize = 5;
/// A message is cut here: the operator needs its gist, and a tracker is free to
/// answer with a whole HTML page.
const SAMPLE_MAX_CHARS: usize = 300;

/// One distinct error message seen inside the window.
#[derive(Debug, Clone, PartialEq)]
pub struct ErrorSample {
    /// Already redacted by the caller: a raw announce error embeds the URL,
    /// and the URL carries the passkey.
    pub message: String,
    /// How many failures carried this message since it was first kept.
    pub count: u64,
    /// Minutes since the last one.
    pub ago_mins: u64,
    /// The torrent the last one was about, hex.
    pub info_hash: String,
    /// The announce event it was sent with ("started", "" for a regular one).
    pub event: String,
    last_min: u64,
}

/// Two messages that differ only in their numbers are one message: "retry in
/// 37s" and "retry in 41s" would otherwise take every slot.
fn same_message(a: &str, b: &str) -> bool {
    let strip = |s: &str| {
        s.chars()
            .filter(|c| !c.is_ascii_digit())
            .collect::<String>()
    };
    a.len().abs_diff(b.len()) <= 8 && strip(a) == strip(b)
}

impl Window {
    fn note(&mut self, now: u64, message: &str, info_hash: &str, event: &str) {
        let message: String = message.chars().take(SAMPLE_MAX_CHARS).collect();
        if let Some(i) = self
            .samples
            .iter()
            .position(|s| same_message(&s.message, &message))
        {
            let mut s = self.samples.remove(i);
            s.count += 1;
            s.last_min = now;
            s.message = message;
            s.info_hash = info_hash.to_string();
            s.event = event.to_string();
            self.samples.push(s);
            return;
        }
        if self.samples.len() >= SAMPLES_PER_CLASS {
            self.samples.remove(0);
        }
        self.samples.push(ErrorSample {
            message,
            count: 1,
            ago_mins: 0,
            info_hash: info_hash.to_string(),
            event: event.to_string(),
            last_min: now,
        });
    }

    fn cutoff(now: u64) -> u64 {
        now.saturating_sub(WINDOW_MINS - 1)
    }

    fn add(&mut self, now: u64) {
        self.expire(now);
        match self.buckets.back_mut() {
            Some((m, n)) if *m == now => *n += 1,
            _ => self.buckets.push_back((now, 1)),
        }
    }

    fn expire(&mut self, now: u64) {
        let cutoff = Self::cutoff(now);
        while self.buckets.front().is_some_and(|(m, _)| *m < cutoff) {
            self.buckets.pop_front();
        }
        self.samples.retain(|s| s.last_min >= cutoff);
    }

    /// What is still inside the window. Expiry is applied on read too, so a
    /// tracker that stopped failing reads zero without waiting for a write
    /// that may never come.
    fn total(&self, now: u64) -> u64 {
        let cutoff = Self::cutoff(now);
        self.buckets
            .iter()
            .filter(|(m, _)| *m >= cutoff)
            .map(|(_, n)| n)
            .sum()
    }
}

#[derive(Default)]
pub struct Cache {
    entries: RwLock<HashMap<InfoHash, Entry>>,
    /// The engine's one tracker breaker, here so that the announcer and a
    /// departure (`runner::depart`) read the same evidence.
    breaker: Arc<super::breaker::Breaker>,
    /// Lifetime announce outcomes for this engine. Monotonic: the bench
    /// sampler turns them into a per-second rate by differencing two samples,
    /// and a counter that reset would draw a negative spike.
    announces_ok: std::sync::atomic::AtomicU64,
    announces_failed: std::sync::atomic::AtomicU64,
    /// Running sums of what the trackers last said about the whole library.
    ///
    /// Kept incrementally because the alternative is walking 300k entries on
    /// every header refresh. `record` has the displaced entry in hand, so the
    /// update is exact rather than a periodic recount.
    swarm_seeds_total: std::sync::atomic::AtomicI64,
    swarm_leechers_total: std::sync::atomic::AtomicI64,
    /// (host, error class) -> how many announces failed that way IN THE LAST HOUR.
    ///
    /// A single number for "failed" says a tracker is unhappy; it does not say
    /// whether we are rate limited, banned, unreachable, or announcing torrents
    /// it deleted -- which are four different jobs for the operator. The class
    /// is derived from the REDACTED message: a raw reqwest error embeds the
    /// announce URL, and that URL carries the passkey.
    ///
    /// ⚠ This was a LIFETIME count until 2026-09-17, and a lifetime count is
    /// the wrong shape for a health signal: it only ever grows, so a tracker
    /// that broke once at boot stayed red for the life of the process and the
    /// only way to clear it was a restart -- the worst possible trigger for a
    /// panel that exists to say what is wrong RIGHT NOW. Measured that day:
    /// bt1.archive.org sat at 64126 errors while announcing successfully.
    errors: RwLock<HashMap<(String, String), Window>>,
    /// host -> what the last announce self-check saw.
    verify: RwLock<HashMap<String, Verify>>,
    /// host -> lifetime (ok, failed) announces, for /metrics. Monotonic like
    /// the engine totals, so Prometheus can `rate()` them per tracker; the
    /// windowed `errors` above answers "what is wrong now" and cannot.
    per_host: RwLock<HashMap<String, Arc<HostOutcomes>>>,
    /// What this engine's reachable seeds may still ask for this minute.
    seed_reach: super::seedreach::Budget,
    /// Seeding announces so far, for the one-in-N self-check sample. Per
    /// engine, not per process: a test with its own cache knows which of its
    /// announces is a sample, whatever other tests run alongside it.
    verify_tick: std::sync::atomic::AtomicU64,
}

/// One tracker's lifetime announce outcomes.
#[derive(Default)]
pub struct HostOutcomes {
    pub ok: std::sync::atomic::AtomicU64,
    pub failed: std::sync::atomic::AtomicU64,
    /// The last `interval` (high 32 bits) and `min interval` (low 32 bits,
    /// [`NO_MIN_INTERVAL`] when the protocol has none) this host answered with,
    /// in ONE word so a reader never pairs one answer's interval with the
    /// next one's floor.
    last_interval: std::sync::atomic::AtomicU64,
    /// Epoch seconds of that answer. 0 = no answer seen yet.
    interval_seen_at: std::sync::atomic::AtomicI64,
    /// Smallest and largest `interval` seen since start (the smallest stored
    /// as `u32::MAX - interval`). 0 = none yet.
    interval_min_inv: std::sync::atomic::AtomicU32,
    interval_max: std::sync::atomic::AtomicU32,
}

/// `min_interval` of a response whose protocol has no such field (UDP, BEP 15).
const NO_MIN_INTERVAL: u32 = u32::MAX;

/// What one tracker host last said about its re-announce interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntervalSeen {
    pub interval: u32,
    /// None for UDP, which has no `min interval`. HTTP without one is Some(0).
    pub min_interval: Option<u32>,
    pub seen_at: i64,
    pub interval_min: u32,
    pub interval_max: u32,
}

impl Cache {
    /// The engine's tracker breaker.
    pub fn breaker(&self) -> &Arc<super::breaker::Breaker> {
        &self.breaker
    }

    pub fn count_ok(&self, host: &str) {
        self.announces_ok
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.host(host)
            .ok
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Keep what a tracker answered about its interval: a handful of atomics
    /// on the per-host entry (a read lock to find it), nothing per torrent.
    /// `min_interval` is None for a UDP answer. A zero `interval` is stored as
    /// received but leaves the smallest/largest alone.
    pub fn record_interval(&self, host: &str, interval: u32, min_interval: Option<u32>, now: i64) {
        use std::sync::atomic::Ordering::Relaxed;
        let h = self.host(host);
        let min = min_interval.unwrap_or(NO_MIN_INTERVAL);
        h.last_interval
            .store(((interval as u64) << 32) | min as u64, Relaxed);
        h.interval_seen_at.store(now.max(1), Relaxed);
        if interval > 0 {
            // Smallest, kept as `u32::MAX - interval` so a `fetch_max` finds it
            // and 0 still means "none yet".
            h.interval_min_inv.fetch_max(u32::MAX - interval, Relaxed);
            h.interval_max.fetch_max(interval, Relaxed);
        }
    }

    /// host -> the interval answers seen; hosts with none are absent.
    pub fn interval_seen(&self) -> HashMap<String, IntervalSeen> {
        use std::sync::atomic::Ordering::Relaxed;
        self.per_host
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|(host, h)| {
                let seen_at = h.interval_seen_at.load(Relaxed);
                if seen_at == 0 {
                    return None;
                }
                let w = h.last_interval.load(Relaxed);
                let min = w as u32;
                Some((
                    host.clone(),
                    IntervalSeen {
                        interval: (w >> 32) as u32,
                        min_interval: (min != NO_MIN_INTERVAL).then_some(min),
                        seen_at,
                        interval_min: match h.interval_min_inv.load(Relaxed) {
                            0 => 0,
                            inv => u32::MAX - inv,
                        },
                        interval_max: h.interval_max.load(Relaxed),
                    },
                ))
            })
            .collect()
    }

    pub fn count_failed(&self) {
        self.announces_failed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// The outcome counters of one host, created on first use. A read lock on
    /// the announce path: the table holds one entry per tracker, and only a
    /// tracker seen for the first time takes the write lock.
    fn host(&self, host: &str) -> Arc<HostOutcomes> {
        if let Some(h) = self
            .per_host
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(host)
        {
            return h.clone();
        }
        self.per_host
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .entry(host.to_string())
            .or_default()
            .clone()
    }

    /// host -> (ok, failed) announces since this process started.
    pub fn host_outcomes(&self) -> Vec<(String, u64, u64)> {
        use std::sync::atomic::Ordering::Relaxed;
        let mut out: Vec<(String, u64, u64)> = self
            .per_host
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(h, c)| (h.clone(), c.ok.load(Relaxed), c.failed.load(Relaxed)))
            .collect();
        out.sort();
        out
    }

    /// Record a failure under its class, for the trackers tab.
    #[cfg(test)]
    pub fn count_failed_kind(&self, host: &str, class: &str) {
        self.count_failed();
        self.host(host)
            .failed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.count_failed_kind_at(host, class, now_min());
    }

    /// Record a failure under its class, keeping what the tracker said.
    /// `message` must already be redacted.
    pub fn count_failed_message(
        &self,
        host: &str,
        class: &str,
        message: &str,
        info_hash: &str,
        event: &str,
    ) {
        self.count_failed();
        self.host(host)
            .failed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.count_failed_message_at(host, class, Some((message, info_hash, event)), now_min());
    }

    /// The clock is a parameter so the window can be tested without sleeping
    /// for an hour.
    #[cfg(test)]
    fn count_failed_kind_at(&self, host: &str, class: &str, now: u64) {
        self.count_failed_message_at(host, class, None, now);
    }

    fn count_failed_message_at(
        &self,
        host: &str,
        class: &str,
        sample: Option<(&str, &str, &str)>,
        now: u64,
    ) {
        let mut errors = self.errors.write().unwrap();
        let w = errors
            .entry((host.to_string(), class.to_string()))
            .or_default();
        w.add(now);
        if let Some((message, info_hash, event)) = sample {
            w.note(now, message, info_hash, event);
        }
        // Drop what has aged out entirely, so a host that recovered stops
        // costing a map entry -- and, more importantly, stops being named by
        // `error_breakdown`, which is what paints its row red.
        errors.retain(|_, w| w.total(now) > 0);
    }

    /// host -> [(class, count)] over the last hour, most frequent first.
    ///
    /// A host whose failures have all aged out is ABSENT from the map rather
    /// than present with zero: the callers use the key set to decide that a
    /// tracker is in trouble, so an empty entry would keep it red for ever --
    /// which is the whole bug this window replaced.
    pub fn error_breakdown(&self) -> HashMap<String, Vec<(String, u64)>> {
        self.error_breakdown_at(now_min())
    }

    /// One host's failures over the last hour: (class, count, the distinct
    /// messages behind it, most recent first), most frequent class first.
    pub fn error_samples(&self, host: &str) -> Vec<(String, u64, Vec<ErrorSample>)> {
        self.error_samples_at(host, now_min())
    }

    fn error_samples_at(&self, host: &str, now: u64) -> Vec<(String, u64, Vec<ErrorSample>)> {
        let cutoff = Window::cutoff(now);
        let mut out: Vec<(String, u64, Vec<ErrorSample>)> = self
            .errors
            .read()
            .unwrap()
            .iter()
            .filter(|((h, _), _)| h == host)
            .filter_map(|((_, class), w)| {
                let n = w.total(now);
                (n > 0).then(|| {
                    let samples = w
                        .samples
                        .iter()
                        .rev()
                        .filter(|s| s.last_min >= cutoff)
                        .map(|s| ErrorSample {
                            ago_mins: now.saturating_sub(s.last_min),
                            ..s.clone()
                        })
                        .collect();
                    (class.clone(), n, samples)
                })
            })
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.1));
        out
    }

    fn error_breakdown_at(&self, now: u64) -> HashMap<String, Vec<(String, u64)>> {
        let mut out: HashMap<String, Vec<(String, u64)>> = HashMap::new();
        for ((host, class), w) in self.errors.read().unwrap().iter() {
            let n = w.total(now);
            if n == 0 {
                continue;
            }
            out.entry(host.clone())
                .or_default()
                .push((class.clone(), n));
        }
        for v in out.values_mut() {
            v.sort_by_key(|a| std::cmp::Reverse(a.1));
        }
        out
    }

    /// The budget [`super::seedreach::numwant`] spends, one per engine.
    pub fn seed_reach(&self) -> &super::seedreach::Budget {
        &self.seed_reach
    }

    /// The next seeding announce's number, from 0.
    pub fn next_verify_tick(&self) -> u64 {
        self.verify_tick
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    pub fn record_verify(&self, host: &str, v: Verify) {
        self.verify.write().unwrap().insert(host.to_string(), v);
    }

    /// The last self-check for one tracker.
    ///
    /// Separate from `verifications()` because this is read on the announce
    /// path: cloning the whole table per announce is a cost that scales with
    /// the number of trackers times the number of torrents.
    pub fn verify_for(&self, host: &str) -> Option<Verify> {
        self.verify.read().unwrap().get(host).cloned()
    }

    pub fn verifications(&self) -> HashMap<String, Verify> {
        self.verify.read().unwrap().clone()
    }

    /// (successful, failed) announces since this process started.
    pub fn outcomes(&self) -> (u64, u64) {
        use std::sync::atomic::Ordering;
        (
            self.announces_ok.load(Ordering::Relaxed),
            self.announces_failed.load(Ordering::Relaxed),
        )
    }

    pub fn record(&self, info_hash: &InfoHash, entry: Entry) {
        use std::sync::atomic::Ordering;
        let (seeds, leechers) = (entry.complete, entry.incomplete);
        let previous = self.entries.write().unwrap().insert(*info_hash, entry);
        let (old_seeds, old_leechers) = previous
            .map(|e| (e.complete, e.incomplete))
            .unwrap_or((0, 0));
        self.swarm_seeds_total
            .fetch_add(seeds - old_seeds, Ordering::Relaxed);
        self.swarm_leechers_total
            .fetch_add(leechers - old_leechers, Ordering::Relaxed);
    }

    /// Seeders and leechers the trackers report across every torrent that has
    /// answered at least once.
    ///
    /// The leecher figure is the honest denominator for "peers connected vs
    /// peers available". Until 4.4.5 the header divided `unseeded_peers` by
    /// `swarm_leechers` while the API served the same number under both names,
    /// so the ratio read 100.0% on any node, always.
    pub fn swarm_totals(&self) -> (i64, i64) {
        use std::sync::atomic::Ordering;
        (
            self.swarm_seeds_total.load(Ordering::Relaxed).max(0),
            self.swarm_leechers_total.load(Ordering::Relaxed).max(0),
        )
    }

    /// Has any tracker answered an announce for this torrent? Without the
    /// copy `get` makes.
    pub fn has(&self, info_hash: &InfoHash) -> bool {
        self.entries.read().unwrap().contains_key(info_hash)
    }

    pub fn get(&self, info_hash: &InfoHash) -> Option<Entry> {
        self.entries.read().unwrap().get(info_hash).cloned()
    }

    /// Seeders last reported for this torrent, or zero when no tracker has
    /// answered yet.
    ///
    /// Zero and "unknown" are deliberately the same answer here: a torrent
    /// nobody has heard about should sort last, and that is what zero does.
    pub fn swarm_seeds(&self, info_hash: &InfoHash) -> i64 {
        self.entries
            .read()
            .unwrap()
            .get(info_hash)
            .map_or(0, |e| e.complete)
    }

    pub fn forget(&self, info_hash: &InfoHash) {
        use std::sync::atomic::Ordering;
        if let Some(e) = self.entries.write().unwrap().remove(info_hash) {
            self.swarm_seeds_total
                .fetch_sub(e.complete, Ordering::Relaxed);
            self.swarm_leechers_total
                .fetch_sub(e.incomplete, Ordering::Relaxed);
        }
    }

    /// How many torrents each tracker last answered about, and how long ago
    /// the most recent of those answers was.
    ///
    /// This is what the trackers tab is actually asking: a tracker is known
    /// because torrents announce to it, not because the operator declared a
    /// client override for it. Listing only the declared ones showed a single
    /// row on a node announcing to several trackers.
    pub fn per_tracker(&self) -> HashMap<String, (i64, Duration)> {
        // Grouped by the shared host string: a pass over every entry costs an
        // allocation per host, not one per torrent.
        let mut by_host: HashMap<Arc<str>, (i64, Duration)> = HashMap::new();
        for entry in self.entries.read().unwrap().values() {
            if entry.host.is_empty() {
                continue;
            }
            let age = entry.at.elapsed();
            match by_host.get_mut(&*entry.host) {
                Some(slot) => {
                    slot.0 += 1;
                    if age < slot.1 {
                        slot.1 = age;
                    }
                }
                None => {
                    by_host.insert(entry.host.clone(), (1, age));
                }
            }
        }
        by_host
            .into_iter()
            .map(|(host, slot)| (host.to_string(), slot))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.entries.read().unwrap().len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// /metrics' per-tracker counters: lifetime and per host, both outcomes,
    /// and the engine totals still add up.
    #[test]
    fn outcomes_are_counted_per_host() {
        let c = Cache::default();
        c.count_ok("a.example");
        c.count_ok("a.example");
        c.count_failed_kind("a.example", "timeout");
        c.count_failed_message("b.example", "other", "boom", "00", "started");
        assert_eq!(
            c.host_outcomes(),
            vec![
                ("a.example".to_string(), 2, 1),
                ("b.example".to_string(), 0, 1)
            ]
        );
        assert_eq!(c.outcomes(), (2, 2));
    }

    fn entry(complete: i64) -> Entry {
        Entry {
            complete,
            incomplete: 0,
            host: "tr-a.test".into(),
            at: Instant::now(),
        }
    }

    /// One per torrent that ever got an answer: it must not grow by accident.
    /// The bound is the size measured on x86_64 when this was written.
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn an_entry_does_not_grow() {
        let n = std::mem::size_of::<Entry>();
        assert!(n <= 48, "cache::Entry grew to {n} bytes");
    }

    const AA: InfoHash = [0xaa; 20];
    const BB: InfoHash = [0xbb; 20];

    #[test]
    fn a_torrent_no_tracker_answered_for_sorts_last() {
        let c = Cache::default();
        c.record(&AA, entry(42));
        assert_eq!(c.swarm_seeds(&AA), 42);
        assert_eq!(c.swarm_seeds(&BB), 0);
    }

    #[test]
    fn the_latest_answer_replaces_the_previous_one() {
        let c = Cache::default();
        c.record(&AA, entry(1));
        c.record(&AA, entry(9));
        assert_eq!(c.swarm_seeds(&AA), 9);
        assert_eq!(c.swarm_totals().0, 9, "the totals follow the replacement");
        assert_eq!(c.len(), 1, "one entry per torrent, not one per announce");
        c.forget(&AA);
        assert!(c.is_empty());
        assert_eq!(c.swarm_totals().0, 0);
    }

    /// The trackers tab counts each host once.
    #[test]
    fn per_tracker_counts_each_host_once() {
        let c = Cache::default();
        c.record(&AA, entry(1));
        c.record(&BB, entry(2));
        c.record(
            &[0xcc; 20],
            Entry {
                host: "tr-b.test".into(),
                ..entry(3)
            },
        );
        let p = c.per_tracker();
        assert_eq!(p.len(), 2, "{p:?}");
        assert_eq!(p["tr-a.test"].0, 2);
        assert_eq!(p["tr-b.test"].0, 1);
    }

    /// The interval a host last answered, and the range seen since start.
    #[test]
    fn the_interval_a_host_answers_is_kept_with_its_range() {
        let c = Cache::default();
        assert!(c.interval_seen().is_empty());
        c.record_interval("a.test", 1800, Some(900), 100);
        c.record_interval("a.test", 2700, Some(0), 200);
        c.record_interval("u.test", 900, None, 150);
        let m = c.interval_seen();
        assert_eq!(
            m["a.test"],
            IntervalSeen {
                interval: 2700,
                min_interval: Some(0),
                seen_at: 200,
                interval_min: 1800,
                interval_max: 2700
            }
        );
        assert_eq!(m["u.test"].min_interval, None, "UDP has no min interval");
    }

    /// What an entry holds is what `host_of` leaves of the announce URL.
    #[test]
    fn host_of_keeps_the_host_only() {
        assert_eq!(
            host_of("https://tr-b.test:443/announce/secret"),
            "tr-b.test"
        );
        assert_eq!(host_of("udp://tr-a.test:6969"), "tr-a.test");
        assert_eq!(host_of("tr-a.test"), "tr-a.test");
    }

    /// ⭐ The point of the whole change: an hour after it stopped failing, a
    /// tracker is not named at all -- so the row that reads this key set goes
    /// back to green WITHOUT a restart. Until 2026-09-17 this count was kept
    /// for the life of the process and only a restart could clear it.
    #[test]
    fn a_tracker_that_stopped_failing_leaves_the_breakdown() {
        let c = Cache::default();
        for _ in 0..40 {
            c.count_failed_kind_at("tracker.example", "timeout", 100);
        }
        assert_eq!(
            c.error_breakdown_at(100).get("tracker.example").unwrap()[0],
            ("timeout".to_string(), 40)
        );
        // 59 minutes on: the bucket is the oldest one still inside the window.
        assert_eq!(
            c.error_breakdown_at(159).get("tracker.example").unwrap()[0].1,
            40,
            "the window is inclusive of its oldest minute"
        );
        // One more minute and it has aged out entirely.
        assert!(
            !c.error_breakdown_at(160).contains_key("tracker.example"),
            "an hour later the host is absent, not present with zero"
        );
    }

    /// Failures spread across minutes add up while they share the window, and
    /// only the part that aged out is lost.
    #[test]
    fn the_window_forgets_only_what_fell_out_of_it() {
        let c = Cache::default();
        c.count_failed_kind_at("t", "connect", 10);
        c.count_failed_kind_at("t", "connect", 50);
        c.count_failed_kind_at("t", "connect", 69);
        assert_eq!(c.error_breakdown_at(69).get("t").unwrap()[0].1, 3);
        // At minute 70 the cutoff is 11, so the first one is gone and the
        // other two remain.
        assert_eq!(c.error_breakdown_at(70).get("t").unwrap()[0].1, 2);
    }

    /// The classes stay apart: "rate limited" and "banned" are different jobs
    /// for the operator, which is why they were split in the first place.
    #[test]
    fn classes_are_counted_separately_and_sorted_by_weight() {
        let c = Cache::default();
        c.count_failed_kind_at("t", "timeout", 5);
        for _ in 0..3 {
            c.count_failed_kind_at("t", "connect", 5);
        }
        let b = c.error_breakdown_at(5);
        let v = b.get("t").unwrap();
        assert_eq!(v[0], ("connect".to_string(), 3), "most frequent first");
        assert_eq!(v[1], ("timeout".to_string(), 1));
    }

    /// The lifetime `announces_failed` counter must NOT become a window: the
    /// bench sampler differences it to draw a rate, and a counter that resets
    /// would draw a negative spike.
    #[test]
    fn the_rate_counter_stays_monotonic_while_the_breakdown_expires() {
        let c = Cache::default();
        c.count_failed_kind_at("t", "timeout", 0);
        c.count_failed_kind_at("t", "timeout", 0);
        assert!(
            c.error_breakdown_at(500).is_empty(),
            "the breakdown forgets"
        );
        assert_eq!(
            c.outcomes().1,
            0,
            "counted by count_failed, not by the window"
        );
        c.count_failed_kind("t", "timeout");
        assert_eq!(c.outcomes().1, 1, "the lifetime counter still only grows");
    }

    /// "other x10" says nothing; the message does. The words are kept with the
    /// count, the same words with other numbers are one message, and the most
    /// recent comes first.
    #[test]
    fn the_messages_behind_a_count_are_kept_once_each() {
        let c = Cache::default();
        let s = Some(("HTTP 429: retry in 37s", "aa", "started"));
        c.count_failed_message_at("t", "rate_limited", s, 10);
        c.count_failed_message_at(
            "t",
            "rate_limited",
            Some(("HTTP 429: retry in 41s", "bb", "")),
            12,
        );
        c.count_failed_message_at("t", "rate_limited", Some(("banned client", "cc", "")), 13);
        let got = c.error_samples_at("t", 15);
        assert_eq!(got.len(), 1);
        let (class, n, samples) = &got[0];
        assert_eq!((class.as_str(), *n), ("rate_limited", 3));
        assert_eq!(samples.len(), 2, "two messages, not three: {samples:?}");
        assert_eq!(samples[0].message, "banned client", "most recent first");
        assert_eq!(
            samples[1].message, "HTTP 429: retry in 41s",
            "the latest wording is shown"
        );
        assert_eq!(samples[1].count, 2);
        assert_eq!(samples[1].info_hash, "bb", "the torrent of the latest one");
        assert_eq!(samples[1].ago_mins, 3);
        assert!(c.error_samples_at("other.host", 15).is_empty());
    }

    /// A tracker failing all hour costs a handful of strings, not one per
    /// failure, and a message that aged out of the window goes with it.
    #[test]
    fn samples_are_bounded_and_expire_with_the_window() {
        let c = Cache::default();
        for i in 0..20 {
            let msg = format!("error kind {}", ["a", "b", "c", "d", "e", "f", "g"][i % 7]);
            c.count_failed_message_at("t", "other", Some((&msg, "aa", "")), 0);
        }
        let got = c.error_samples_at("t", 0);
        assert_eq!(got[0].2.len(), SAMPLES_PER_CLASS);
        c.count_failed_message_at("t", "other", Some(("fresh", "bb", "")), 100);
        let got = c.error_samples_at("t", 100);
        assert_eq!(got[0].1, 1, "the count is the window's");
        assert_eq!(
            got[0].2.len(),
            1,
            "only the message inside the window: {:?}",
            got[0].2
        );
        let long = "x".repeat(5000);
        c.count_failed_message_at("t", "other", Some((&long, "cc", "")), 100);
        assert!(c.error_samples_at("t", 100)[0].2[0].message.chars().count() <= SAMPLE_MAX_CHARS);
    }

    /// A host that never failed was never in the map, and a window that is
    /// pruned must not resurrect it.
    #[test]
    fn an_expired_host_stops_costing_an_entry() {
        let c = Cache::default();
        c.count_failed_kind_at("old", "timeout", 0);
        c.count_failed_kind_at("new", "timeout", 500);
        let b = c.error_breakdown_at(500);
        assert!(!b.contains_key("old"));
        assert!(b.contains_key("new"));
        assert_eq!(
            c.errors.read().unwrap().len(),
            1,
            "the dead entry is dropped, not kept at zero"
        );
    }
}
