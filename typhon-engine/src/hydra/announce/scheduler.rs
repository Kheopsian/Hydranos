//! One scheduler and workers allocated only for in-flight announces.
//!
//! 3.x first ran one goroutine per torrent. At 65k torrents that left ~63k
//! parked goroutines whose stacks the garbage collector had to walk, and the
//! scan alone measured 25% of CPU -- about seven cores, found by pprof on
//! 2026-07-22. The fix was this shape: one scheduler owning a heap of
//! deadlines, N workers, and a count of tasks that does not depend on the
//! catalogue.
//!
//! Tokio has no such collector, so the original reason does not carry over --
//! but the shape still does. 244k sleeping tasks are 244k futures held in
//! memory, each with its own state, for work that is idle by definition: a
//! torrent announces once every thirty minutes.
//!
//! The scheduler owns `states` and the heap outright and never locks them. The
//! workers only ever speak through channels. Its limits bound their number;
//! an idle engine holds no announce futures.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use typhon_engine::torrent::meta::InfoHash;

use crate::config::AnnounceSort;

use typhon_engine::torrent::{hex_decode, hex_encode};

/// The most announces in flight across every tracker, including queued jobs.
const MAX_CONCURRENCY: usize = 4096;
/// Announces in flight to ONE tracker: where it starts, and its bounds.
///
/// ⚠ History, because both earlier shapes failed in production.
/// A fixed pool of 512 for everything capped a 950k catalogue at ~350/s. The
/// first adaptive pool sized itself from throughput x latency (Little's law)
/// -- and a saturated tracker answers SLOWER the harder it is pushed, so the
/// measured latency asked for more concurrency, which raised the latency:
/// on 2026-09-28 it climbed to 4096 in flight, the tracker went from 1 s to 11 s
/// and timed out, and throughput did not move from ~350/s.
/// Now each tracker has its own limit, found the way TCP Vegas finds a
/// window: grow while the tracker answers at its natural speed and work is
/// waiting, shrink as soon as latency shows a queue on its side, or it
/// refuses (429) or times out. A slow tracker only ever slows itself.
const HOST_START: usize = 32;
const HOST_MIN: usize = 4;
const HOST_MAX: usize = 2048;
/// Latency over this multiple of the tracker's best means it is queueing us.
const QUEUE_FACTOR: f64 = 2.0;
/// Under this multiple it answers at its natural speed and may take more.
const CALM_FACTOR: f64 = 1.5;
/// The best latency is the lowest cycle mean of this many recent cycles (5
/// minutes): a route that became slower for good becomes the new normal once
/// the faster cycles have aged out.
///
/// ⚠ It used to be let go by 2% a cycle, and on the bench a queue building
/// slowly on the tracker's side rose at about that pace: the "best" followed it
/// up to 2.6 s on a tracker that answers in 0.5 s, "> 2x best" never fired, and
/// the limit climbed to 1 257 -- the first adaptive pool's runaway, only slower.
const BEST_WINDOW: usize = 30;
/// A limit raised last cycle must have bought at least this share of the rise
/// in more answers (+1/8 in flight, +1/16 answered); if not, the tracker is
/// saturated and the rise is taken back. That catches the queue that latency
/// alone reads too late. A share rather than a fixed gain: the last rise to the
/// ceiling, or +1 on a small limit, is a small rise.
const GROWTH_MUST_PAY: f64 = 0.5;
/// A cut for latency must bring the latency down at least this much; if not,
/// the latency is the route's, not a queue of ours, and becomes the new best.
const CUT_MUST_PAY: f64 = 0.95;
/// Share of a cycle's answers that were 429, and that timed out, above which
/// the tracker's limit shrinks whatever the latency says.
const THROTTLE_BACKOFF: f64 = 0.02;
const TIMEOUT_BACKOFF: f64 = 0.05;
/// Weight of each new sample in the latency shown to the operator.
const LATENCY_ALPHA: f64 = 0.02;
/// A torrent counts as late once its deadline is this far behind: dispatch
/// itself takes a moment, and that is not lateness.
const LATE_AFTER: Duration = Duration::from_secs(5);
/// How often the set of torrents is re-read from the engine.
const RECONCILE: Duration = Duration::from_secs(10);
/// Used when a tracker gives no usable interval.
const DEFAULT_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// Floor on a tracker-supplied interval. A tracker asking to be announced to
/// every second is either broken or hostile, and honouring it would be a
/// self-inflicted flood.
const MIN_INTERVAL: Duration = Duration::from_secs(60);
/// The shortest wait a registration retry may ask for, whatever the runner
/// says: a guard against a bug turning the retry into a spin.
const REGISTRATION_RETRY_FLOOR: Duration = Duration::from_secs(5);
/// Let the engine finish loading its resume data before the first announce.
const BOOT_DELAY: Duration = Duration::from_secs(5);
/// Floor on how many torrents may JOIN the schedule per reconcile cycle.
///
/// ⚠ This used to be a FLAT 500, justified as "fifty announces a second, which
/// trackers tolerate". Two things were wrong with that.
///
/// The division was fiction: nothing spread those 500 across the ten seconds,
/// so they left in one burst and the next nine seconds were silent. Measured on
/// 2026-09-17, the announce rate alternated 127/s and 0 with a 10s period --
/// the shape of `RECONCILE`, not of a rate limit.
///
/// And the ceiling was stricter than the regime it protected. A 293k catalogue
/// in steady state announces at `total / interval` = 163/s; admitting at 50/s
/// meant 98 minutes of climb toward a state running three times faster, during
/// which the torrents not yet admitted were announced NOWHERE. At the 1M target
/// it would have been 5h33 toward a regime ten times faster.
///
/// The quota is now derived from that regime (`admit_quota`), and this is only
/// the floor so a small catalogue still joins promptly.
const MIN_NEW_PER_CYCLE: usize = 100;

/// How many torrents just added may announce at once per cycle, instead of
/// joining with the catalogue.
///
/// Someone who adds a torrent waits for its peers, and joining with the
/// catalogue costs up to a cycle to be seen and another to be spread over it:
/// 12 s at the median on ten races, 20 s at worst, before the tracker was even
/// asked. A bulk add is what the quota and the spreading are for, however fast
/// or slow it comes in: past this many, the rest of the cycle's adds join the
/// ordinary way. Two a second at most, whatever is added.
const NEW_AT_ONCE: usize = 20;

/// How many torrents may join this cycle, given how many there are in total.
///
/// `total / DEFAULT_INTERVAL` announces per second is what the catalogue will
/// demand once every torrent has a deadline, so admitting at that rate never
/// exceeds the steady state -- it just reaches it. The catalogue is taken on in
/// ONE interval whatever its size: half an hour for 5k as for 1M.
fn admit_quota(total: usize) -> usize {
    let per_cycle =
        total.saturating_mul(RECONCILE.as_secs() as usize) / DEFAULT_INTERVAL.as_secs() as usize;
    per_cycle.max(MIN_NEW_PER_CYCLE)
}

/// A stable offset in `[0, window)`, derived from the info hash.
///
/// Deterministic on purpose, where `rand` would have done: the same torrent
/// always lands on the same offset, so a group admitted together stays spread
/// apart for good instead of re-converging at the next deadline. It is also the
/// only version of this that can be tested -- and an untestable guard is how
/// the unbounded race burst survived a whole release.
///
/// FNV-1a over the hash: no dependency, and info hashes differing in one byte
/// land far apart.
///
/// Salted with a value drawn once per process: stable for the whole session,
/// so everything above holds, but the phase is not a function of the info hash
/// alone -- it differs between two installs and across a restart.
fn spread(info_hash: &InfoHash, window: Duration) -> Duration {
    static SALT: OnceLock<u64> = OnceLock::new();
    spread_with_salt(*SALT.get_or_init(rand::random::<u64>), info_hash, window)
}

fn spread_with_salt(salt: u64, info_hash: &[u8], window: Duration) -> Duration {
    let millis = window.as_millis() as u64;
    if millis == 0 {
        return Duration::ZERO;
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in salt.to_le_bytes().iter().chain(info_hash) {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    Duration::from_millis(h % millis)
}
/// The reschedule offset is at most `wait / JITTER_FRACTION`, and never more
/// than `MAX_JITTER`. Announcing LATE is always safe -- it is announcing early
/// that a tracker minds -- so the offset is only ever added.
const JITTER_FRACTION: u32 = 10;
const MAX_JITTER: Duration = Duration::from_secs(120);

/// Floor between two manual reannounces of the same torrent.
///
/// The button exists to jump the queue, not to become a hammer: a private
/// tracker notices an account that announces the same hash ten times a minute,
/// and that is the one cost this feature could inflict. Same value as
/// `MIN_INTERVAL` on purpose -- the scheduler already treats a minute as the
/// shortest honest gap between two announces of one torrent.
const BUMP_COOLDOWN: Duration = Duration::from_secs(60);

/// A port change brings every torrent forward into a window this long per
/// torrent (100 a second), within the bounds below.
///
/// Until #116 a new forwarded port reached a tracker only at each torrent's
/// next announce, so after a VPN reconnect every tracker handed leechers a
/// dead port for up to a whole interval. Bringing all of it forward at once
/// would be the burst admission spreads out (`admit_quota`); the window
/// spreads it the same way, by hash.
const REANNOUNCE_PER_TORRENT: Duration = Duration::from_millis(10);
/// The shortest window: a handful of torrents still leave across a cycle.
const REANNOUNCE_MIN_WINDOW: Duration = RECONCILE;
/// The longest window: a third of an interval, so a hoard re-announces at no
/// more than three times its steady rate (250k: ~420/s against ~140/s), and
/// each tracker's own limit (`Tracker`) still paces what reaches it.
const REANNOUNCE_MAX_WINDOW: Duration = Duration::from_secs(DEFAULT_INTERVAL.as_secs() / 3);

/// How long a re-announce of `total` torrents is spread over.
fn reannounce_window(total: usize) -> Duration {
    REANNOUNCE_PER_TORRENT
        .saturating_mul(u32::try_from(total).unwrap_or(u32::MAX))
        .clamp(REANNOUNCE_MIN_WINDOW, REANNOUNCE_MAX_WINDOW)
}

/// How long a torrent waits after an announce, given what the runner asked.
///
/// Under a minute is not an honest gap between two announces of one torrent
/// and is raised to a minute; no answer at all (zero) takes the default. A
/// registration retry is bounded by the runner and floored here.
fn wait_after(outcome: &Outcome) -> Duration {
    if outcome.registration_retry {
        outcome.next_in.max(REGISTRATION_RETRY_FLOOR)
    } else if outcome.next_in.is_zero() {
        DEFAULT_INTERVAL
    } else if outcome.next_in < MIN_INTERVAL {
        // A tracker asking for less than a minute gets a minute. 4.3 sent it
        // to the 30-minute default instead, which is also what silenced the
        // race cadence it was meant to protect.
        MIN_INTERVAL
    } else {
        outcome.next_in
    }
}

/// What the scheduler actually did with one hand-pressed reannounce.
///
/// Until 4.28.0 `bump_now` answered `bool` and the receive arm threw it away,
/// so a refused bump was indistinguishable from an applied one -- and the HTTP
/// route had already answered `{"status":"ok"}` the instant the message entered
/// the channel. A bulk reannounce of 540 torrents could therefore be a complete
/// no-op and report success for every one of them. The outcome travels back now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BumpOutcome {
    /// Moved to the head of the queue.
    Bumped,
    /// Refused: this hash was bumped less than `BUMP_COOLDOWN` ago.
    Cooldown { retry_in: Duration },
    /// Refused: a worker is announcing this hash right now, which is the
    /// announce the caller was asking for.
    InFlight,
}

/// One hand-pressed reannounce, and where to report what became of it.
///
/// `reply` is an `Option` so an internal caller can still fire and forget
/// without inventing a receiver it will never read.
pub struct BumpReq {
    pub info_hash: InfoHash,
    /// A re-announce a person asked for (the button, the API). It is allowed
    /// past each tracker's `min interval`, as qBittorrent's "Force reannounce"
    /// is (libtorrent's `ignore_min_interval`). An internal bump -- an owed
    /// event going out now -- is not forced: the event crosses the floor on its
    /// own, and nothing else should.
    pub forced: bool,
    pub reply: Option<oneshot::Sender<BumpOutcome>>,
}

/// What one torrent owes the scheduler. Its hash is the key it is filed
/// under in `states`, and nowhere else.
struct State {
    first_announce: bool,
    /// The next dispatch carries a forced bump. Cleared once it has.
    forced_next: bool,
    in_flight: bool,
    /// What happened too late for the announce in flight to tell it:
    /// `MISSED_PORT`, `MISSED_EVENT`. One byte, not two flags: a fifth `bool`
    /// costs eight bytes per torrent.
    missed: u8,
    /// Bumped every time this torrent is rescheduled out of band.
    ///
    /// A manual reannounce pushes a second deadline for a hash that already has
    /// one in the heap. Without a way to tell them apart the old deadline fires
    /// later and announces a second time, so the button would cost two
    /// announces instead of one. Deadlines carry the epoch they were made with
    /// and a stale one is dropped on the way out -- lazy deletion, because a
    /// BinaryHeap cannot remove from the middle.
    epoch: u64,
    /// When this torrent was last bumped by hand, for `BUMP_COOLDOWN`.
    last_bump: Option<Instant>,
    /// The interval it was last rescheduled with, in seconds: what it will
    /// cost per second in steady state is its inverse.
    interval_s: u32,
    /// The tracker this torrent is announced to first: the one whose
    /// concurrency limit it waits on.
    host: Arc<str>,
}

/// The port moved: that announce carried the old one, so the torrent comes
/// back soon, not an interval on.
const MISSED_PORT: u8 = 1;
/// The engine asked for an announce (`completed`, `stopped`, a resume):
/// another follows as soon as this one is back.
const MISSED_EVENT: u8 = 2;

impl State {
    /// Whether `what` was missed; it is then settled.
    fn take_missed(&mut self, what: u8) -> bool {
        let was = self.missed & what != 0;
        self.missed &= !what;
        was
    }

    /// A torrent that has not announced yet.
    fn new(host: Arc<str>) -> Self {
        Self {
            first_announce: true,
            forced_next: false,
            in_flight: false,
            missed: 0,
            epoch: 0,
            last_bump: None,
            interval_s: DEFAULT_INTERVAL.as_secs() as u32,
            host,
        }
    }
}

/// A deadline in the heap. Ordered by time only; the hash breaks ties so the
/// order is total and the heap is deterministic.
///
/// The hash is held inline, 20 bytes. It used to be the hex `String`, which is
/// a 40-byte heap allocation on every deadline of every torrent, next to two
/// more of the same in `states` (its key, and a copy in `State`).
#[derive(PartialEq, Eq)]
struct Deadline {
    at: Instant,
    info_hash: InfoHash,
    epoch: u64,
}

impl Ord for Deadline {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.at
            .cmp(&other.at)
            .then_with(|| self.info_hash.cmp(&other.info_hash))
            .then_with(|| self.epoch.cmp(&other.epoch))
    }
}

impl PartialOrd for Deadline {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// A torrent handed to a worker. Its hash is spelled in hex, as the runner
/// uses it; the scheduler writes it from its key and reads the `Outcome`'s
/// back.
pub struct Job {
    pub info_hash: String,
    // Carried on the job; no worker reads it today.
    #[allow(dead_code)]
    pub first: bool,
    /// Asked for by a person: allowed past `min interval` (see `BumpReq`).
    pub forced: bool,
}

/// What a worker reports back.
pub struct Outcome {
    pub info_hash: String,
    /// When to come back. Anything under the floor is replaced by the default.
    pub next_in: Duration,
    /// The torrent is gone from the engine; stop tracking it.
    pub gone: bool,
    /// A tracker answered 429. Fed to the concurrency control, which backs
    /// off instead of pushing harder at a tracker that asks for less.
    pub throttled: bool,
    /// The request timed out: the tracker is not answering in time, which is
    /// load to take off it. A tracker ANSWERING with a failure (unregistered
    /// torrent, bad passkey) is not this -- it answered, and fast.
    /// The pass as a whole; the control reads `hosts`, which say which
    /// tracker it was. Kept for the runner's own use and the tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pub timed_out: bool,
    /// A race whose tracker has not registered the torrent yet, asking to be
    /// retried in seconds. The one case allowed under `MIN_INTERVAL`: the
    /// traffic autobrr's reannounce already sends for a racing qBittorrent
    /// (every 7 s, 50 times), here every 5 s for 6 minutes at most
    /// (`book::REGISTRATION_RETRY`, `REGISTRATION_WINDOW`), for a torrent the
    /// tracker is still refusing -- so no `min interval` exists to cross, and
    /// the attempts are bounded by the runner.
    pub registration_retry: bool,
    /// What each request of the pass met, by the host it went to. One pass can
    /// visit several trackers (a race, a public torrent, a backup after a
    /// failure); the flags above are the pass as a whole, which says nothing
    /// of WHICH tracker answered 429 or slowly. The concurrency control reads
    /// these instead, so a backup's trouble is charged to the backup and not
    /// to the tracker that happens to be first in the list. Empty when no
    /// tracker was contacted: nothing is learnt about any of them.
    pub hosts: Vec<HostResult>,
}

/// One request of a pass, as its tracker's concurrency control needs it.
/// `host` is as `cache::host_of` gives it, the key the scheduler groups by.
#[derive(Clone, Debug)]
pub struct HostResult {
    pub host: String,
    /// Time from sending to the answer or the failure.
    pub took: Duration,
    /// That tracker answered 429.
    pub throttled: bool,
    /// That request timed out.
    pub timed_out: bool,
}

/// What the scheduler needs from the engine it serves.
pub trait Catalogue: Send + Sync + 'static {
    /// Every torrent that should be announced right now.
    fn hashes(&self) -> Vec<InfoHash>;
    /// The host of the tracker this torrent announces to first. Torrents of
    /// one host share its concurrency limit.
    fn host_of(&self, _info_hash: &InfoHash) -> String {
        String::new()
    }
    /// The order torrents not admitted yet join in, read every cycle so a
    /// settings save applies to what is still waiting. `Default` spreads them
    /// by hash, as before the setting existed.
    fn admission_sort(&self) -> AnnounceSort {
        AnnounceSort::Default
    }
    /// Where this torrent ranks under `sort`, highest first. Asked once, when
    /// it starts waiting, and again only if the order changes while it waits.
    fn rank_key(&self, _info_hash: &InfoHash, _sort: AnnounceSort) -> u64 {
        0
    }
    /// How long before every tracker holding this torrent takes a periodic
    /// announce again: each one's `min interval`. Asked only when the port
    /// moved and the whole catalogue is brought forward.
    fn reopens_in(&self, _info_hash: &InfoHash) -> Duration {
        Duration::ZERO
    }
}

/// Torrents waiting to be admitted in a ranked order, one queue per tracker.
///
/// Kept from one cycle to the next: a torrent is ranked when it starts
/// waiting, not on every cycle it waits. Right after a restart that is the
/// whole catalogue once, rather than the whole catalogue every ten seconds
/// inside the loop that sends the announces that are due.
///
/// One queue per host, served in turn: a ranking that puts one tracker's
/// torrents on top must not hand that tracker every slot of the startup
/// backlog, which is the rate-limited case the ranking is for.
#[derive(Default)]
struct Waiting {
    /// What the queues are ranked by. `Default` while there are none.
    sort: AnnounceSort,
    /// Per host, best ranked on top: highest key, then lowest info hash.
    queues: BTreeMap<Arc<str>, BinaryHeap<(u64, Reverse<InfoHash>)>>,
    /// Everything in a queue, with the last cycle the catalogue still held
    /// it: a cycle tells a torrent it has already ranked from one that has
    /// just appeared, and one that left while it waited, with this one lookup.
    /// Not SipHash: an info hash is already uniform.
    queued: HashMap<InfoHash, u32, std::hash::BuildHasherDefault<crate::store::InfoHashHasher>>,
    /// Counts the cycles, for `queued`.
    cycle: u32,
    /// The host served last, so the next cycle starts with the one after it.
    last_host: Option<Arc<str>>,
}

impl Waiting {
    fn clear(&mut self) {
        // Assigned, not cleared: the startup backlog can be the whole
        // catalogue, and its memory is not wanted once it has drained.
        *self = Self::default();
    }

    fn push<C: Catalogue>(
        &mut self,
        catalogue: &C,
        hosts: &mut HashMap<String, Arc<str>>,
        hash: InfoHash,
    ) {
        let key = catalogue.rank_key(&hash, self.sort);
        let host = intern(hosts, catalogue.host_of(&hash));
        self.queues
            .entry(host)
            .or_default()
            .push((key, Reverse(hash)));
        self.queued.insert(hash, self.cycle);
    }

    /// Up to `quota` torrents, one host at a time in turn, each host's in rank
    /// order. One that left the catalogue this cycle, or was admitted some
    /// other way (a manual announce) while it waited, is dropped as it comes
    /// up.
    fn take(
        &mut self,
        quota: usize,
        mut admissible: impl FnMut(&InfoHash) -> bool,
    ) -> Vec<(InfoHash, Arc<str>)> {
        let mut out = Vec::with_capacity(quota.min(self.queued.len()));
        let mut order: Vec<Arc<str>> = self.queues.keys().cloned().collect();
        if let Some(last) = &self.last_host {
            let after = order.partition_point(|h| h <= last);
            order.rotate_left(after);
        }
        while out.len() < quota && !order.is_empty() {
            order.retain(|host| {
                if out.len() >= quota {
                    return true;
                }
                let Some(queue) = self.queues.get_mut(host) else {
                    return false;
                };
                while let Some((_, Reverse(hash))) = queue.pop() {
                    let still_held = self.queued.remove(&hash) == Some(self.cycle);
                    if still_held && admissible(&hash) {
                        out.push((hash, host.clone()));
                        self.last_host = Some(host.clone());
                        return !queue.is_empty();
                    }
                }
                false
            });
        }
        self.queues.retain(|_, q| !q.is_empty());
        if self.queued.is_empty() {
            let sort = self.sort;
            self.clear();
            self.sort = sort;
        }
        out
    }
}

/// Interned: a million torrents share a handful of trackers.
fn intern(hosts: &mut HashMap<String, Arc<str>>, host: String) -> Arc<str> {
    if let Some(h) = hosts.get(&host) {
        return h.clone();
    }
    let h: Arc<str> = Arc::from(host.as_str());
    hosts.insert(host, h.clone());
    h
}

/// One tracker as the scheduler last saw it, for the API and the panel.
#[derive(Debug, Clone, Default)]
pub struct TrackerSnapshot {
    pub host: String,
    pub limit: usize,
    pub in_flight: usize,
    /// Due and waiting for a slot on this tracker.
    pub waiting: usize,
    pub latency_ms: u64,
    pub best_ms: u64,
}

/// How far the scheduler has got admitting the catalogue.
///
/// A catalogue joins at `admit_quota()` per `RECONCILE` -- one interval for the
/// whole of it -- so early in a boot many torrents have no deadline yet and no
/// announce behind them. Nothing published that, so the detail panel had to
/// guess -- and guessed "Success", which is the one answer that is certainly
/// wrong about a tracker nobody has spoken to.
///
/// The scheduler owns its `states` map and shares nothing, so this is a
/// snapshot it publishes, not a lock anyone takes.
#[derive(Default)]
pub struct Admission {
    /// Torrents the scheduler has taken on.
    pub admitted: AtomicU64,
    /// Torrents the catalogue holds that it has not reached yet.
    pub waiting: AtomicU64,
    /// Announces per second the schedule needs, x1000: the sum of
    /// 1/interval over every admitted torrent. The line the achieved rate has
    /// to meet; below it, lateness grows.
    pub needed_milli: AtomicU64,
    /// Torrents whose deadline passed more than `LATE_AFTER` ago.
    pub late: AtomicU64,
    /// How late they are, in seconds: median and 90th percentile.
    pub lag_p50_s: AtomicU64,
    pub lag_p90_s: AtomicU64,
    /// Announces allowed in flight right now, and in flight at the sample.
    pub concurrency: AtomicU64,
    pub in_flight: AtomicU64,
    /// Moving average of how long one announce takes, in milliseconds.
    pub latency_ms: AtomicU64,
    /// Share of the last cycle's answers that were 429, in thousandths.
    pub throttled_permille: AtomicU64,
    /// Per tracker, largest queue first.
    pub trackers: std::sync::Mutex<Vec<TrackerSnapshot>>,
}

impl Admission {
    /// Seconds before the last torrent still waiting can expect its turn.
    ///
    /// An upper bound for the whole queue, not a promise for one torrent: the
    /// scheduler admits in catalogue order and this side does not know where
    /// in that order any given hash sits. "At most this long" is the honest
    /// claim, and it is the one worth showing.
    pub fn drain_seconds(&self) -> i64 {
        let waiting = self.waiting.load(Ordering::Relaxed);
        if waiting == 0 {
            return 0;
        }
        // Against the quota for the WHOLE catalogue, which is what the
        // scheduler will actually apply -- not the floor.
        let total = self
            .admitted
            .load(Ordering::Relaxed)
            .saturating_add(waiting);
        let cycles = waiting.div_ceil(admit_quota(total as usize) as u64);
        (cycles * RECONCILE.as_secs()) as i64
    }
}

/// Run the scheduler until the process ends.
///
/// `announce` is called on a worker for one torrent, and returns when to come
/// back. It is given no lock and no shared state on purpose: everything the
/// scheduler owns stays on this task.
///
/// `added_rx` names each torrent as it is added, ready to announce
/// (`admit_added`). One that is not sent, or not taken, is found by the next
/// reconcile: nothing depends on it but the wait.
///
/// `port_changed` is notified when the announced port moves; the catalogue is
/// then re-announced (`reannounce_all`). A `Notify`, so a port that flaps
/// several times before the scheduler wakes costs one pass, not one each.
pub async fn run<C, F, Fut>(
    catalogue: Arc<C>,
    announce: Arc<F>,
    mut bump_rx: mpsc::Receiver<BumpReq>,
    mut added_rx: mpsc::Receiver<InfoHash>,
    port_changed: Arc<tokio::sync::Notify>,
    admission: Arc<Admission>,
) where
    C: Catalogue,
    F: Fn(Job) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Outcome> + Send + 'static,
{
    let stop = typhon_engine::stop::global();
    if !stop.sleep(BOOT_DELAY).await {
        return;
    }

    let (work_tx, work_rx) = mpsc::channel::<Job>(2 * MAX_CONCURRENCY);
    let (result_tx, mut result_rx) = mpsc::channel::<(Outcome, Duration)>(2 * MAX_CONCURRENCY);
    tokio::spawn(work(announce, work_rx, result_tx));

    let mut states: HashMap<InfoHash, State> = HashMap::new();
    let mut heap: BinaryHeap<Reverse<Deadline>> = BinaryHeap::new();
    let mut reconcile = tokio::time::interval(RECONCILE);
    let mut pool = Pool::default();
    let mut hosts: HashMap<String, Arc<str>> = HashMap::new();
    let mut waiting = Waiting::default();
    let mut at_once = NEW_AT_ONCE;

    off_the_runtime(|| {
        reconcile_now(
            &catalogue,
            &mut states,
            &mut heap,
            &admission,
            &mut hosts,
            &mut waiting,
        )
    });

    loop {
        // Hand out what is due, tracker by tracker, as far as each one's limit
        // allows. Everything due leaves the heap here -- into its tracker's
        // queue if the tracker is full -- so the heap only ever holds future
        // deadlines and the sleep below cannot spin on one already past.
        pool.dispatch(Instant::now(), &mut heap, &mut states, &work_tx);

        // Sleep until the next deadline, or an hour if there is nothing to do.
        // An empty heap is normal on an engine with no torrents; it must not
        // become a busy loop. A result arriving frees a slot and wakes us too.
        let next = heap
            .peek()
            .map(|Reverse(d)| d.at)
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));

        tokio::select! {
            // Nothing new is sent once the stop has begun: a regular announce
            // after the `stopped` of the departure would list the client
            // again. The answers still in flight finish on their own.
            _ = stop.wait() => return,
            _ = tokio::time::sleep_until(next) => {}
            Some((outcome, took)) = result_rx.recv() => {
                // `dispatch` wrote the job's hex from a key, so it reads back,
                // once, for both uses below. One that does not is a runner
                // answering for a torrent it was never sent -- said loudly,
                // because whatever was sent stays "in flight" for good.
                let key = hex_decode(&outcome.info_hash).ok();
                debug_assert!(
                    key.is_some(),
                    "an outcome for {:?}, which no job named",
                    outcome.info_hash
                );
                pool.done(key.as_ref(), &outcome, took);
                let Some(key) = key else {
                    tracing::error!(info_hash = %outcome.info_hash, "announce outcome for a hash the scheduler never sent");
                    continue;
                };
                let Some(state) = states.get_mut(&key) else {
                    continue;
                };
                state.in_flight = false;
                if outcome.gone {
                    // Asked for since (a resume while `stopped` was out): it
                    // is gone for that announce only. One more tells.
                    if state.take_missed(MISSED_EVENT) {
                        heap.push(Reverse(Deadline {
                            at: Instant::now(),
                            info_hash: key,
                            epoch: state.epoch,
                        }));
                    } else {
                        states.remove(&key);
                    }
                    continue;
                }
                state.first_announce = false;
                let wait = wait_for(state, &outcome, || catalogue.reopens_in(&key));
                // Spread the return too, or the group re-forms: everyone
                // admitted together gets the same `wait` and comes due in the
                // same millisecond, thirty minutes later, for ever. The offset
                // is a fraction of the wait and is capped, so it disperses the
                // pack without meaningfully delaying any single torrent.
                let jitter = spread(&key, (wait / JITTER_FRACTION).min(MAX_JITTER));
                state.interval_s = wait.as_secs().clamp(1, u32::MAX as u64) as u32;
                // Once: an announce that cannot say it yet (a check in
                // progress) comes back when it said it would.
                let delay = if state.take_missed(MISSED_EVENT) {
                    Duration::ZERO
                } else {
                    wait + jitter
                };
                heap.push(Reverse(Deadline {
                    at: Instant::now() + delay,
                    info_hash: key,
                    epoch: state.epoch,
                }));
            }
            Some(req) = bump_rx.recv() => {
                let outcome = bump_now(&mut states, &mut heap, req.info_hash, req.forced);
                if let Some(reply) = req.reply {
                    // The caller may have given up waiting; that is its right
                    // and not an error here.
                    let _ = reply.send(outcome);
                }
            }
            Some(hash) = added_rx.recv() => {
                admit_added(catalogue.as_ref(), &mut states, &mut heap, &mut hosts, hash, &mut at_once);
            }
            _ = port_changed.notified() => {
                let now = Instant::now();
                let moved = off_the_runtime(|| reannounce_all(catalogue.as_ref(), &mut states, &mut heap, now));
                tracing::info!(
                    moved,
                    tracked = states.len(),
                    window_s = reannounce_window(states.len()).as_secs(),
                    "announced port changed: re-announcing every torrent"
                );
            }
            _ = reconcile.tick() => {
                let health = off_the_runtime(|| measure(&states, &heap, &pool, Instant::now()));
                pool.adjust();
                at_once = NEW_AT_ONCE;
                health.publish(&admission, &pool);
                off_the_runtime(|| reconcile_now(&catalogue, &mut states, &mut heap, &admission, &mut hosts, &mut waiting));
            }
        }
    }
}

/// One tracker's share of the pool.
struct Tracker {
    limit: usize,
    in_flight: usize,
    /// Due, waiting for a slot on this tracker, earliest deadline first.
    pending: std::collections::VecDeque<Deadline>,
    /// Best CYCLE-MEAN latency seen, let go a little every cycle
    /// (`BEST_WINDOW`).
    ///
    /// ⚠ The mean of a cycle, never its fastest answer. The first version
    /// compared this cycle's mean to the fastest single answer ever seen, and
    /// a tracker's answers are spread: on the bench, fastest 0.16 s against a
    /// mean of 0.39 s with no queue at all. The ratio read as congestion, and
    /// the limit fell to 17. Like must be compared with like.
    best_s: f64,
    /// Cycle means of the last `BEST_WINDOW` cycles that had answers.
    means: std::collections::VecDeque<f64>,
    /// Answers in the previous cycle, and whether that cycle raised the limit.
    prev_n: u64,
    /// The limit before last cycle's rise, if it rose.
    grew: Option<usize>,
    /// The cycle mean when last cycle cut the limit for latency, if it did.
    cut_at: Option<f64>,
    /// This cycle's answers.
    n: u64,
    sum_s: f64,
    throttled: u64,
    timed_out: u64,
    /// Mean latency of the last cycle that had answers, for display.
    shown_s: f64,
}

impl Tracker {
    fn new() -> Self {
        Tracker {
            limit: HOST_START,
            in_flight: 0,
            pending: std::collections::VecDeque::new(),
            best_s: f64::INFINITY,
            means: std::collections::VecDeque::new(),
            prev_n: 0,
            grew: None,
            cut_at: None,
            n: 0,
            sum_s: 0.0,
            throttled: 0,
            timed_out: 0,
            shown_s: 0.0,
        }
    }

    /// A slot comes back, whatever the torrent met.
    fn release(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
    }

    /// One request this tracker answered, or failed to.
    fn record(&mut self, took: Duration, throttled: bool, timed_out: bool) {
        self.n += 1;
        self.sum_s += took.as_secs_f64();
        self.throttled += throttled as u64;
        self.timed_out += timed_out as u64;
    }

    /// A whole outcome taken as one request to this tracker: what the pass
    /// reports when it met a single one.
    #[cfg(test)]
    fn done(&mut self, outcome: &Outcome, took: Duration) {
        self.release();
        // A torrent found gone never reached a tracker.
        if !outcome.gone {
            self.record(took, outcome.throttled, outcome.timed_out);
        }
    }

    /// One control step, at the end of a cycle.
    fn adjust(&mut self) {
        // No answers, nothing learnt: an idle tracker keeps its limit.
        if self.n == 0 {
            return;
        }
        let n = self.n as f64;
        let mean = self.sum_s / n;
        self.shown_s = mean;
        self.means.push_back(mean);
        if self.means.len() > BEST_WINDOW {
            self.means.pop_front();
        }
        self.best_s = self.means.iter().cloned().fold(f64::INFINITY, f64::min);
        if let Some(was) = self.cut_at.take() {
            if mean > was * CUT_MUST_PAY {
                // ⭐ Prod, 2026-09-28: archive.org answered one early cycle in
                // 0.29 s, then 0.6-1 s whatever we sent. Every cycle read as a
                // queue, and the limit sat at the floor with 26 000 announces
                // waiting. Sending less did not make it faster: that latency
                // is where the tracker is, not a queue we built.
                self.means.clear();
                self.means.push_back(mean);
                self.best_s = mean;
            }
        }
        let busy = !self.pending.is_empty() || self.in_flight * 10 >= self.limit * 9;
        let unpaid = self.grew.take().filter(|&before| {
            let rise = self.limit as f64 / before as f64 - 1.0;
            n < self.prev_n as f64 * (1.0 + rise * GROWTH_MUST_PAY)
        });
        if let Some(before) = unpaid {
            // The rise bought nothing: take it back, exactly. Not a step down
            // from where it got to -- +1/8 then -1/10 is still a net rise, and
            // the limit crept past the knee 1% every other cycle. Not below
            // where it started either: at a limit of 12 a rise is one request,
            // its gain drowns in the noise, and each missed probe cost 10% --
            // archive.org fell from 28 to 12 while answering at its usual speed.
            self.limit = before;
        } else if self.throttled as f64 / n > THROTTLE_BACKOFF
            || self.timed_out as f64 / n > TIMEOUT_BACKOFF
        {
            self.limit = (self.limit * 4 / 5).max(HOST_MIN);
        } else if mean > QUEUE_FACTOR * self.best_s {
            // The tracker is queueing us: more concurrency is only a longer queue.
            self.limit = (self.limit * 9 / 10).max(HOST_MIN);
            self.cut_at = Some(mean);
        } else if mean < CALM_FACTOR * self.best_s && busy {
            let before = self.limit;
            self.limit = (self.limit + (self.limit / 8).max(1)).min(HOST_MAX);
            if self.limit > before {
                self.grew = Some(before);
            }
        }
        self.prev_n = self.n;
        self.n = 0;
        self.sum_s = 0.0;
        self.throttled = 0;
        self.timed_out = 0;
    }
}

/// `Pool::dispatch` counts queued and running jobs against the same limits.
/// Spawn only those jobs: a parked announce future used 7 KiB, or 28 MiB
/// per engine when all 4096 workers were reserved up front.
async fn work<F, Fut>(
    announce: Arc<F>,
    mut work_rx: mpsc::Receiver<Job>,
    result_tx: mpsc::Sender<(Outcome, Duration)>,
) where
    F: Fn(Job) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Outcome> + Send + 'static,
{
    while let Some(job) = work_rx.recv().await {
        let announce = announce.clone();
        let tx = result_tx.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let outcome = announce(job).await;
            let _ = tx.send((outcome, started.elapsed())).await;
        });
    }
}

/// Every tracker's share, and what ties them together.
#[derive(Default)]
struct Pool {
    trackers: HashMap<Arc<str>, Tracker>,
    /// Which tracker each in-flight torrent holds a slot on.
    holding: HashMap<InfoHash, Arc<str>>,
    in_flight: usize,
    /// Latency across all answers, for display only.
    latency_s: f64,
    /// Across all trackers, this cycle: answers and 429s. Read by `measure`
    /// before `adjust` resets the per-tracker counters.
    answered: u64,
    throttled: u64,
    last_throttled: f64,
}

impl Pool {
    /// Move every due deadline to its tracker's queue, then hand out work from
    /// each queue as far as that tracker's limit allows.
    fn dispatch(
        &mut self,
        now: Instant,
        heap: &mut BinaryHeap<Reverse<Deadline>>,
        states: &mut HashMap<InfoHash, State>,
        work_tx: &mpsc::Sender<Job>,
    ) {
        while let Some(Reverse(d)) = heap.peek() {
            if d.at > now {
                break;
            }
            let Reverse(d) = heap.pop().expect("peeked");
            let Some(state) = states.get(&d.info_hash) else {
                continue;
            };
            // A deadline made before a bump: its replacement is in the heap.
            if d.epoch != state.epoch || state.in_flight {
                continue;
            }
            self.trackers
                .entry(state.host.clone())
                .or_insert_with(Tracker::new)
                .pending
                .push_back(d);
        }
        for (host, t) in self.trackers.iter_mut() {
            while t.in_flight < t.limit && self.in_flight < MAX_CONCURRENCY {
                let Some(d) = t.pending.pop_front() else {
                    break;
                };
                // Checked again: it may have been bumped or dispatched while
                // it waited here.
                let Some(state) = states.get_mut(&d.info_hash) else {
                    continue;
                };
                if d.epoch != state.epoch || state.in_flight {
                    continue;
                }
                let job = Job {
                    info_hash: hex_encode(&d.info_hash),
                    first: state.first_announce,
                    forced: state.forced_next,
                };
                // try_send, not send: a full queue means the workers are
                // behind, and blocking here would stop the scheduler from
                // reading results -- which is what empties that queue.
                match work_tx.try_send(job) {
                    Ok(()) => {
                        state.in_flight = true;
                        state.forced_next = false;
                        t.in_flight += 1;
                        self.in_flight += 1;
                        self.holding.insert(d.info_hash, host.clone());
                    }
                    Err(_) => {
                        t.pending.push_front(d);
                        return;
                    }
                }
            }
        }
    }

    /// `key` is the outcome's hash, read once by the caller.
    fn done(&mut self, key: Option<&InfoHash>, outcome: &Outcome, took: Duration) {
        self.in_flight = self.in_flight.saturating_sub(1);
        // The slot goes back to the tracker that gave it: the one the torrent
        // waited on, which is not always one it spoke to.
        if let Some(host) = key.and_then(|k| self.holding.remove(k)) {
            if let Some(t) = self.trackers.get_mut(&host) {
                t.release();
            }
        }
        // What the requests met goes to the tracker each went to. A tracker
        // this pool holds no state for (no torrent waits on it) is not
        // regulated, and what it said is not charged to another.
        for r in &outcome.hosts {
            if let Some(t) = self.trackers.get_mut(r.host.as_str()) {
                t.record(r.took, r.throttled, r.timed_out);
            }
        }
        if !outcome.gone {
            let t = took.as_secs_f64();
            self.latency_s = if self.answered == 0 && self.latency_s == 0.0 {
                t
            } else {
                self.latency_s + LATENCY_ALPHA * (t - self.latency_s)
            };
            self.answered += 1;
            self.throttled += outcome.throttled as u64;
        }
    }

    fn adjust(&mut self) {
        self.last_throttled = if self.answered == 0 {
            0.0
        } else {
            self.throttled as f64 / self.answered as f64
        };
        self.answered = 0;
        self.throttled = 0;
        for t in self.trackers.values_mut() {
            t.adjust();
        }
        // A tracker nothing is queued on and nothing is in flight to holds no
        // state worth keeping; it starts over if it comes back.
        self.trackers
            .retain(|_, t| t.in_flight > 0 || !t.pending.is_empty() || t.n > 0);
    }

    fn limit(&self) -> usize {
        self.trackers
            .values()
            .map(|t| t.limit)
            .sum::<usize>()
            .min(MAX_CONCURRENCY)
    }
}

/// The schedule's health at one instant.
struct Health {
    needed_per_s: f64,
    late: usize,
    lag_p50: Duration,
    lag_p90: Duration,
}

impl Health {
    fn publish(&self, a: &Admission, pool: &Pool) {
        a.needed_milli
            .store((self.needed_per_s * 1000.0) as u64, Ordering::Relaxed);
        a.late.store(self.late as u64, Ordering::Relaxed);
        a.lag_p50_s.store(self.lag_p50.as_secs(), Ordering::Relaxed);
        a.lag_p90_s.store(self.lag_p90.as_secs(), Ordering::Relaxed);
        a.concurrency.store(pool.limit() as u64, Ordering::Relaxed);
        a.in_flight.store(pool.in_flight as u64, Ordering::Relaxed);
        a.latency_ms
            .store((pool.latency_s * 1000.0) as u64, Ordering::Relaxed);
        a.throttled_permille.store(
            (pool.last_throttled * 1000.0).round() as u64,
            Ordering::Relaxed,
        );
        let mut v: Vec<TrackerSnapshot> = pool
            .trackers
            .iter()
            .map(|(h, t)| TrackerSnapshot {
                host: h.to_string(),
                limit: t.limit,
                in_flight: t.in_flight,
                waiting: t.pending.len(),
                latency_ms: (t.shown_s * 1000.0) as u64,
                best_ms: if t.best_s.is_finite() {
                    (t.best_s * 1000.0) as u64
                } else {
                    0
                },
            })
            .collect();
        v.sort_by(|a, b| {
            b.waiting
                .cmp(&a.waiting)
                .then(b.in_flight.cmp(&a.in_flight))
        });
        if let Ok(mut g) = a.trackers.lock() {
            *g = v;
        }
    }
}

/// What the schedule needs and how far behind it is.
///
/// Late torrents are the ones queued on a full tracker, plus any past-due
/// deadline still in the heap. Stale entries (older epochs, forgotten
/// torrents, torrents a worker holds) are not lateness and are skipped.
fn measure(
    states: &HashMap<InfoHash, State>,
    heap: &BinaryHeap<Reverse<Deadline>>,
    pool: &Pool,
    now: Instant,
) -> Health {
    let needed_per_s: f64 = states
        .values()
        .map(|s| 1.0 / s.interval_s.max(1) as f64)
        .sum();
    let live = |d: &Deadline| -> Option<Duration> {
        let s = states.get(&d.info_hash)?;
        if s.epoch != d.epoch || s.in_flight || d.at + LATE_AFTER > now {
            return None;
        }
        Some(now.duration_since(d.at))
    };
    let mut lags: Vec<Duration> = heap
        .iter()
        .filter_map(|Reverse(d)| live(d))
        .chain(
            pool.trackers
                .values()
                .flat_map(|t| t.pending.iter())
                .filter_map(live),
        )
        .collect();
    let late = lags.len();
    let pct = |lags: &mut Vec<Duration>, p: usize| -> Duration {
        if lags.is_empty() {
            return Duration::ZERO;
        }
        let i = (lags.len() * p / 100).min(lags.len() - 1);
        *lags.select_nth_unstable(i).1
    };
    let lag_p50 = pct(&mut lags, 50);
    let lag_p90 = pct(&mut lags, 90);
    Health {
        needed_per_s,
        late,
        lag_p50,
        lag_p90,
    }
}

/// Run a synchronous pass without holding a runtime worker hostage.
///
/// `reconcile_now` walks the whole catalogue: at 300k torrents it takes over
/// half a second, every ten seconds, with no await inside. On the worker it
/// ran on, every other task waited it out -- the API's accept loop included,
/// so `/health` itself stalled on the same beat. `block_in_place` hands those
/// tasks to another worker first. It needs the multi-thread runtime; on any
/// other (the unit tests) the pass simply runs inline.
fn off_the_runtime<R>(f: impl FnOnce() -> R) -> R {
    match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// Bring the tracked set in line with the engine's: add what appeared, forget
/// what left.
fn reconcile_now<C: Catalogue>(
    catalogue: &Arc<C>,
    states: &mut HashMap<InfoHash, State>,
    heap: &mut BinaryHeap<Reverse<Deadline>>,
    admission: &Admission,
    hosts: &mut HashMap<String, Arc<str>>,
    waiting: &mut Waiting,
) -> usize {
    let live = catalogue.hashes();
    let total = live.len() as u64;
    // Derived from the catalogue in hand: the bigger it is, the faster it has
    // to be taken on, because the steady state it is heading for is faster too.
    let quota = admit_quota(live.len());
    let sort = catalogue.admission_sort();
    let mut seen = HashSet::with_capacity(if sort == AnnounceSort::Default {
        live.len()
    } else {
        states.len() + quota
    });
    let mut added = 0usize;
    // A torrent that has just appeared announces now: it is either newly added
    // or the engine has just started, and both want the tracker told rather
    // than a thirty-minute wait.
    let mut admit = |states: &mut HashMap<InfoHash, State>, hash: InfoHash, host, at| {
        states.insert(hash, State::new(host));
        heap.push(Reverse(Deadline {
            at,
            info_hash: hash,
            epoch: 0,
        }));
    };

    if sort != waiting.sort {
        // Ranked by something else, or not at all: what is still waiting is
        // ranked again, once, by the new order. Back to `Default`, there is
        // no queue at all.
        let requeue: Vec<InfoHash> = waiting.queued.keys().copied().collect();
        waiting.clear();
        waiting.sort = sort;
        if sort != AnnounceSort::Default {
            for hash in requeue {
                waiting.push(catalogue.as_ref(), hosts, hash);
            }
        }
    }

    if sort == AnnounceSort::Default {
        for hash in live {
            seen.insert(hash);
            if states.contains_key(&hash) {
                continue;
            }
            // The rest join on the next cycle. `seen` already holds them, so
            // they are not mistaken for departures in the meantime.
            if added >= quota {
                continue;
            }
            added += 1;
            let host = intern(hosts, catalogue.host_of(&hash));
            // "Now" is spread across the cycle rather than taken literally: a
            // whole quota leaving in the same millisecond is the burst this
            // admission limit exists to prevent, and it would only get bigger
            // now that the quota scales with the catalogue.
            admit(
                states,
                hash,
                host,
                Instant::now() + spread(&hash, RECONCILE),
            );
        }
    } else {
        // Two lookups per torrent, as in `default`. `seen` holds only the admitted
        // ones here, which is all the departures below need; a waiting one
        // is marked in `queued` instead.
        waiting.cycle = waiting.cycle.wrapping_add(1);
        for hash in live {
            if states.contains_key(&hash) {
                seen.insert(hash);
            } else if let Some(cycle) = waiting.queued.get_mut(&hash) {
                *cycle = waiting.cycle;
            } else {
                waiting.push(catalogue.as_ref(), hosts, hash);
            }
        }
        // Spread across the cycle in the order handed out, so the ranking
        // holds and hosts take turns in time as well.
        let cycle_start = Instant::now();
        let taken = waiting.take(quota, |h| !states.contains_key(h));
        let n = taken.len();
        for (i, (hash, host)) in taken.into_iter().enumerate() {
            seen.insert(hash);
            let at = cycle_start + RECONCILE.mul_f64(i as f64 / n as f64);
            admit(states, hash, host, at);
        }
        added = n;
    }
    // A torrent in flight is left alone: its worker still holds it, and its
    // result will remove it.
    states.retain(|h, s| seen.contains(h) || s.in_flight);

    // Published after the retain, so the two numbers describe the same moment.
    let admitted = states.len() as u64;
    admission.admitted.store(admitted, Ordering::Relaxed);
    admission
        .waiting
        .store(total.saturating_sub(admitted), Ordering::Relaxed);
    added
}

/// The announced port moved: bring every torrent's next announce forward so
/// trackers stop handing out the old port, spread across
/// `reannounce_window` by hash and never before each tracker's `min
/// interval` (`Catalogue::reopens_in`). A deadline already sooner is kept.
///
/// The heap is rebuilt rather than pushed onto: a second deadline per torrent
/// would double it for a 250k hoard, and the stale ones are dropped on the
/// way. A torrent in flight carried the old port; its result brings it back
/// soon (`wait_for`). One waiting for a tracker slot is due already, and
/// reads the port when it goes.
///
/// Returns how many deadlines moved.
fn reannounce_all<C: Catalogue + ?Sized>(
    catalogue: &C,
    states: &mut HashMap<InfoHash, State>,
    heap: &mut BinaryHeap<Reverse<Deadline>>,
    now: Instant,
) -> usize {
    let window = reannounce_window(states.len());
    let mut moved = 0usize;
    let mut kept = Vec::with_capacity(states.len().min(heap.len()));
    for Reverse(d) in std::mem::take(heap).into_vec() {
        // What `dispatch` would drop anyway: gone, superseded, or in flight.
        let Some(state) = states.get(&d.info_hash) else {
            continue;
        };
        if d.epoch != state.epoch || state.in_flight {
            continue;
        }
        let mut at = now + spread(&d.info_hash, window);
        if at < d.at {
            // Read only for what may move: a book lock per torrent.
            at = at.max(now + catalogue.reopens_in(&d.info_hash));
        }
        if at < d.at {
            moved += 1;
            kept.push(Reverse(Deadline { at, ..d }));
        } else {
            kept.push(Reverse(d));
        }
    }
    *heap = BinaryHeap::from(kept);
    for state in states.values_mut() {
        if state.in_flight {
            state.missed |= MISSED_PORT;
        }
    }
    moved
}

/// How long a torrent waits after an announce, given the runner's answer and
/// whether the port moved while it was out (`MISSED_PORT`). That
/// announce told its trackers the old port, so it goes again as soon as they
/// accept it, rather than an interval on.
fn wait_for(state: &mut State, outcome: &Outcome, reopens: impl FnOnce() -> Duration) -> Duration {
    let wait = wait_after(outcome);
    if state.take_missed(MISSED_PORT) {
        wait.min(reopens().max(MIN_INTERVAL))
    } else {
        wait
    }
}

/// Announce a torrent that was just added now, while `at_once` lasts.
///
/// What is held under its hash already is either a reconcile that saw it
/// first, or the same torrent removed a moment ago: this deadline replaces
/// theirs. The runner sends nothing twice to a tracker that has just answered.
/// Not a bump, so `BUMP_COOLDOWN` does not start: a small torrent is
/// whole seconds later, and its `completed` must go out then. Everything else
/// an announce obeys, it obeys: it waits for its tracker's slot, and the
/// runner still refuses for a paused torrent or a tracker set aside.
fn admit_added<C: Catalogue + ?Sized>(
    catalogue: &C,
    states: &mut HashMap<InfoHash, State>,
    heap: &mut BinaryHeap<Reverse<Deadline>>,
    hosts: &mut HashMap<String, Arc<str>>,
    hash: InfoHash,
    at_once: &mut usize,
) {
    if *at_once == 0 {
        return;
    }
    let epoch = match states.entry(hash) {
        std::collections::hash_map::Entry::Occupied(mut e) => {
            let state = e.get_mut();
            if state.in_flight {
                state.missed |= MISSED_EVENT;
                *at_once -= 1;
                return;
            }
            state.first_announce = true;
            state.epoch += 1;
            state.epoch
        }
        std::collections::hash_map::Entry::Vacant(e) => {
            e.insert(State::new(intern(hosts, catalogue.host_of(&hash))));
            0
        }
    };
    *at_once -= 1;
    heap.push(Reverse(Deadline {
        at: Instant::now(),
        info_hash: hash,
        epoch,
    }));
}

/// Move one torrent to the head of the queue, out of band.
///
/// Returns whether it was actually scheduled: a caller too soon after the last
/// bump, or one whose torrent is already being announced, is told no rather
/// than silently dropped.
///
/// A torrent the scheduler has never seen is admitted here and now, deliberately
/// outside the admission quota: that quota exists to stop a whole catalogue
/// arriving at once, and one person pressing one button is not a herd.
fn bump_now(
    states: &mut HashMap<InfoHash, State>,
    heap: &mut BinaryHeap<Reverse<Deadline>>,
    hash: InfoHash,
    forced: bool,
) -> BumpOutcome {
    let now = Instant::now();
    let state = states
        .entry(hash)
        .or_insert_with(|| State::new(Arc::from("")));
    // The cooldown is for people and their tools. An event is said once, and
    // refused here it would wait for the next interval, half an hour away.
    if let Some(last) = state.last_bump.filter(|_| forced) {
        let since = now.duration_since(last);
        if since < BUMP_COOLDOWN {
            return BumpOutcome::Cooldown {
                retry_in: BUMP_COOLDOWN - since,
            };
        }
    }
    // Already with a worker: the announce the caller wants is in progress.
    if state.in_flight {
        if !forced {
            state.missed |= MISSED_EVENT;
        }
        return BumpOutcome::InFlight;
    }
    // The epoch moves first: every deadline made before this one is now stale
    // and will be dropped when it surfaces.
    state.epoch += 1;
    state.last_bump = Some(now);
    state.forced_next |= forced;
    heap.push(Reverse(Deadline {
        at: now,
        info_hash: hash,
        epoch: state.epoch,
    }));
    BumpOutcome::Bumped
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key from a short label: the label's bytes, zero-padded. Labels keep
    /// their order, so "a" < "b" as keys too.
    fn k(label: &str) -> InfoHash {
        let mut h = [0u8; 20];
        h[..label.len()].copy_from_slice(label.as_bytes());
        h
    }

    /// The `i`-th of a run of distinct keys.
    fn nth(i: usize) -> InfoHash {
        let mut h = [0u8; 20];
        h[12..].copy_from_slice(&(i as u64).to_be_bytes());
        h
    }

    #[tokio::test]
    async fn idle_workers_hold_no_announce_futures_and_jobs_run_concurrently() {
        let permits = Arc::new(tokio::sync::Semaphore::new(0));
        let announce_permits = permits.clone();
        let (started_tx, mut started_rx) = mpsc::channel(2);
        let announce = Arc::new(move |job: Job| {
            let permits = announce_permits.clone();
            let started_tx = started_tx.clone();
            async move {
                let large_state = [0u8; 16 << 10];
                started_tx.send(job.info_hash.clone()).await.unwrap();
                let _permit = permits.acquire().await.unwrap();
                std::hint::black_box(large_state);
                Outcome {
                    info_hash: job.info_hash,
                    ..answered(false)
                }
            }
        });
        let (work_tx, work_rx) = mpsc::channel(4);
        let (result_tx, mut result_rx) = mpsc::channel(4);
        let dispatcher = work(announce, work_rx, result_tx);
        assert!(
            std::mem::size_of_val(&dispatcher) < 1024,
            "the dispatcher must not embed the large announce future"
        );
        let metrics = tokio::runtime::Handle::current().metrics();
        let before = metrics.num_alive_tasks();
        let task = tokio::spawn(dispatcher);
        tokio::task::yield_now().await;
        assert_eq!(
            metrics.num_alive_tasks(),
            before + 1,
            "only the dispatcher is parked"
        );
        assert!(started_rx.try_recv().is_err());

        for label in ["a", "b"] {
            work_tx
                .send(Job {
                    info_hash: label.into(),
                    first: true,
                    forced: false,
                })
                .await
                .unwrap();
        }
        // Both must start before either finishes; a serial dispatcher hangs.
        for _ in 0..2 {
            tokio::time::timeout(Duration::from_secs(1), started_rx.recv())
                .await
                .unwrap()
                .unwrap();
        }
        // Closing the queue drains admitted work without losing its results.
        drop(work_tx);
        task.await.unwrap();
        assert!(matches!(
            result_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        permits.add_permits(2);
        let mut answers = Vec::new();
        for _ in 0..2 {
            let (outcome, _) = tokio::time::timeout(Duration::from_secs(1), result_rx.recv())
                .await
                .unwrap()
                .unwrap();
            answers.push(outcome.info_hash);
        }
        answers.sort();
        assert_eq!(answers, ["a", "b"]);
        assert!(
            tokio::time::timeout(Duration::from_secs(1), result_rx.recv())
                .await
                .unwrap()
                .is_none()
        );
    }

    /// One of each per torrent the scheduler holds: they must not grow by
    /// accident (a hex `String` back in a deadline would be a heap
    /// allocation per torrent). The bounds are the sizes measured on x86_64
    /// when this was written.
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn a_deadline_and_a_state_do_not_grow() {
        let d = std::mem::size_of::<Deadline>();
        assert!(d <= 48, "Deadline grew to {d} bytes");
        let s = std::mem::size_of::<State>();
        assert!(s <= 48, "State grew to {s} bytes");
    }

    /// A worker reads the job's hash as hex, and its answer comes back in
    /// the same spelling: the round trip must land on the key it left.
    #[test]
    fn a_job_hash_reads_back_to_its_key() {
        let key: InfoHash = std::array::from_fn(|i| (i as u8).wrapping_mul(37) ^ 0xf0);
        let spelled = hex_encode(&key);
        assert_eq!(spelled.len(), 40);
        assert_eq!(spelled, spelled.to_lowercase());
        assert_eq!(hex_decode(&spelled), Ok(key));
    }

    #[test]
    fn deadlines_come_out_earliest_first() {
        let mut heap = BinaryHeap::new();
        let now = Instant::now();
        heap.push(Reverse(Deadline {
            at: now + Duration::from_secs(30),
            info_hash: k("c"),
            epoch: 0,
        }));
        heap.push(Reverse(Deadline {
            at: now + Duration::from_secs(10),
            info_hash: k("a"),
            epoch: 0,
        }));
        heap.push(Reverse(Deadline {
            at: now + Duration::from_secs(20),
            info_hash: k("b"),
            epoch: 0,
        }));
        let order: Vec<InfoHash> =
            std::iter::from_fn(|| heap.pop().map(|Reverse(d)| d.info_hash)).collect();
        assert_eq!(
            order,
            [k("a"), k("b"), k("c")],
            "a min-heap, not a max-heap"
        );
    }

    #[test]
    fn two_torrents_due_at_the_same_instant_keep_a_total_order() {
        // Without the tie-break the ordering would be by insertion luck, and a
        // heap that is not a total order can loop on peek/pop.
        let now = Instant::now();
        let a = Deadline {
            at: now,
            info_hash: k("aaa"),
            epoch: 0,
        };
        let b = Deadline {
            at: now,
            info_hash: k("bbb"),
            epoch: 0,
        };
        assert!(a < b);
    }

    /// ⭐ The catalogue joins the schedule in slices, not all at once.
    ///
    /// Production answered 429 on the first switch because every torrent was
    /// admitted with a deadline of "now": 300k announces in one burst. Fifty a
    /// second is what a tracker tolerates.
    #[test]
    /// ⭐ An estimate that says "at most", and says nothing when there is
    /// nothing to wait for.
    ///
    /// The panel puts this next to real timings, so a zero backlog has to read
    /// as "no wait" rather than as a small one.
    fn the_drain_estimate_bounds_the_queue_and_is_zero_when_it_is_empty() {
        let a = Admission::default();
        assert_eq!(a.drain_seconds(), 0, "nothing waiting is no wait, not 10s");

        // One short cycle still costs a whole cycle: the scheduler admits on a
        // tick, not continuously.
        a.waiting.store(1, Ordering::Relaxed);
        assert_eq!(a.drain_seconds(), RECONCILE.as_secs() as i64);

        a.waiting.store(MIN_NEW_PER_CYCLE as u64, Ordering::Relaxed);
        assert_eq!(a.drain_seconds(), RECONCILE.as_secs() as i64);

        a.waiting
            .store(MIN_NEW_PER_CYCLE as u64 + 1, Ordering::Relaxed);
        assert_eq!(a.drain_seconds(), 2 * RECONCILE.as_secs() as i64);

        // The number that made this worth showing: a 300k catalogue at boot.
        // It used to be ~100 minutes, because admission was capped at a flat
        // 500/cycle whatever the size. Derived from the regime, the whole
        // catalogue is now taken on in ONE interval.
        a.waiting.store(300_000, Ordering::Relaxed);
        let minutes = a.drain_seconds() as f64 / 60.0;
        let target = DEFAULT_INTERVAL.as_secs_f64() / 60.0;
        assert!(
            (minutes - target).abs() <= 1.0,
            "{minutes} minutes for 300k, expected about {target}"
        );
    }

    /// The scheduler publishes what it admitted, and what is still queued.
    ///
    /// Without this the API can only guess, and its guess was "Success".
    #[test]
    fn admission_is_published_as_the_catalogue_joins() {
        struct Big(usize);
        impl Catalogue for Big {
            fn hashes(&self) -> Vec<InfoHash> {
                (0..self.0).map(nth).collect()
            }
        }
        let catalogue = Arc::new(Big(MIN_NEW_PER_CYCLE * 3));
        let admission = Admission::default();
        let mut states = HashMap::new();
        let mut heap = BinaryHeap::new();
        let mut waiting = Waiting::default();

        reconcile_now(
            &catalogue,
            &mut states,
            &mut heap,
            &admission,
            &mut HashMap::new(),
            &mut waiting,
        );
        assert_eq!(
            admission.admitted.load(Ordering::Relaxed),
            MIN_NEW_PER_CYCLE as u64
        );
        assert_eq!(
            admission.waiting.load(Ordering::Relaxed),
            (MIN_NEW_PER_CYCLE * 2) as u64
        );

        reconcile_now(
            &catalogue,
            &mut states,
            &mut heap,
            &admission,
            &mut HashMap::new(),
            &mut waiting,
        );
        assert_eq!(
            admission.admitted.load(Ordering::Relaxed),
            (MIN_NEW_PER_CYCLE * 2) as u64
        );
        assert_eq!(
            admission.waiting.load(Ordering::Relaxed),
            MIN_NEW_PER_CYCLE as u64
        );

        reconcile_now(
            &catalogue,
            &mut states,
            &mut heap,
            &admission,
            &mut HashMap::new(),
            &mut waiting,
        );
        assert_eq!(
            admission.waiting.load(Ordering::Relaxed),
            0,
            "the whole catalogue is in"
        );
        assert_eq!(admission.drain_seconds(), 0);
    }

    /// A catalogue for ranked admission: torrent `i` sits on `host(i)` and
    /// ranks `key(i)`, and every `rank_key` call is counted per torrent.
    struct Ranked {
        n: usize,
        sort: std::sync::Mutex<AnnounceSort>,
        host: fn(usize) -> String,
        key: fn(usize) -> u64,
        ranked: std::sync::Mutex<HashMap<InfoHash, usize>>,
    }

    impl Ranked {
        fn new(n: usize, host: fn(usize) -> String, key: fn(usize) -> u64) -> Arc<Self> {
            Arc::new(Self {
                n,
                sort: std::sync::Mutex::new(AnnounceSort::Size),
                host,
                key,
                ranked: Default::default(),
            })
        }
        fn index(h: &InfoHash) -> usize {
            u64::from_be_bytes(h[12..].try_into().unwrap()) as usize
        }
    }

    impl Catalogue for Ranked {
        fn hashes(&self) -> Vec<InfoHash> {
            (0..self.n).map(nth).collect()
        }
        fn host_of(&self, h: &InfoHash) -> String {
            (self.host)(Self::index(h))
        }
        fn admission_sort(&self) -> AnnounceSort {
            *self.sort.lock().unwrap()
        }
        fn rank_key(&self, h: &InfoHash, _sort: AnnounceSort) -> u64 {
            *self.ranked.lock().unwrap().entry(*h).or_default() += 1;
            (self.key)(Self::index(h))
        }
    }

    /// One reconcile cycle; what it admitted, in the order it is due.
    fn admit_cycle(
        catalogue: &Arc<Ranked>,
        states: &mut HashMap<InfoHash, State>,
        waiting: &mut Waiting,
    ) -> Vec<usize> {
        let mut heap = BinaryHeap::new();
        reconcile_now(
            catalogue,
            states,
            &mut heap,
            &Admission::default(),
            &mut HashMap::new(),
            waiting,
        );
        let mut due = Vec::new();
        let mut last = None;
        while let Some(Reverse(d)) = heap.pop() {
            if let Some(last) = last {
                assert!(d.at >= last, "due in the order handed out");
            }
            last = Some(d.at);
            due.push(Ranked::index(&d.info_hash));
        }
        due
    }

    /// ⭐ A waiting torrent is ranked once, not on every cycle it waits.
    ///
    /// Ranking everything not admitted yet on every cycle cost close to a
    /// second per cycle on a million torrents, inside the loop that sends the
    /// announces that are due.
    #[test]
    fn a_waiting_torrent_is_ranked_once_across_cycles() {
        let n = MIN_NEW_PER_CYCLE * 3 + 7;
        let catalogue = Ranked::new(n, |_| "t.test".into(), |i| i as u64);
        let (mut states, mut waiting) = (HashMap::new(), Waiting::default());
        for _ in 0..5 {
            admit_cycle(&catalogue, &mut states, &mut waiting);
        }
        assert_eq!(states.len(), n, "the whole catalogue is in");
        let ranked = catalogue.ranked.lock().unwrap();
        assert_eq!(ranked.len(), n);
        assert!(ranked.values().all(|&c| c == 1), "each one ranked once");
        assert!(waiting.queued.is_empty() && waiting.queues.is_empty());
    }

    /// `size`: largest first, and equal sizes in info hash order.
    #[test]
    fn size_admits_the_largest_first_ties_by_info_hash() {
        // Sizes 0, 0, 1, 1, 2, 2, ...: every size twice.
        let n = MIN_NEW_PER_CYCLE * 2;
        let catalogue = Ranked::new(n, |_| "t.test".into(), |i| (i / 2) as u64);
        let (mut states, mut waiting) = (HashMap::new(), Waiting::default());
        // The `j`-th admitted overall: of each pair of equal sizes, the
        // lower info hash goes first.
        let nth_admitted = |j: usize| 2 * (n / 2 - 1 - j / 2) + j % 2;
        for c in 0..2 {
            let due = admit_cycle(&catalogue, &mut states, &mut waiting);
            let expected: Vec<usize> = (0..MIN_NEW_PER_CYCLE)
                .map(|j| nth_admitted(c * MIN_NEW_PER_CYCLE + j))
                .collect();
            assert_eq!(due, expected);
        }
    }

    /// ⭐ The quota is shared between trackers in turn.
    ///
    /// Every torrent of tracker A outranks every torrent of B: a single
    /// global ranking would give A the whole quota of every cycle right after
    /// a restart, which is the rate-limited case the ranking is for.
    #[test]
    fn the_quota_goes_round_the_trackers() {
        let n = MIN_NEW_PER_CYCLE * 4;
        let half = n / 2;
        let catalogue = Ranked::new(
            n,
            |i| {
                if i < MIN_NEW_PER_CYCLE * 2 {
                    "a.test"
                } else {
                    "b.test"
                }
                .into()
            },
            |i| {
                if i < MIN_NEW_PER_CYCLE * 2 {
                    1_000 + i as u64
                } else {
                    i as u64
                }
            },
        );
        let (mut states, mut waiting) = (HashMap::new(), Waiting::default());
        let mut a_next = half - 1;
        let mut b_next = n - 1;
        for _ in 0..2 {
            let due = admit_cycle(&catalogue, &mut states, &mut waiting);
            assert_eq!(due.len(), MIN_NEW_PER_CYCLE);
            let (a, b): (Vec<usize>, Vec<usize>) = due.iter().copied().partition(|&i| i < half);
            assert_eq!(a.len(), MIN_NEW_PER_CYCLE / 2, "an even share each");
            assert_eq!(b.len(), MIN_NEW_PER_CYCLE / 2);
            // Each tracker's own torrents in rank order, best first.
            assert_eq!(a, (0..a.len()).map(|j| a_next - j).collect::<Vec<_>>());
            assert_eq!(b, (0..b.len()).map(|j| b_next - j).collect::<Vec<_>>());
            a_next -= a.len();
            b_next -= b.len();
            // And in turn within the cycle, not one tracker then the other.
            assert!(due.windows(2).all(|w| (w[0] < half) != (w[1] < half)));
        }
    }

    /// A host with less waiting than its turns gives way: the quota is still
    /// filled from the others.
    #[test]
    fn a_short_queue_does_not_shrink_the_quota() {
        let n = MIN_NEW_PER_CYCLE * 2;
        let catalogue = Ranked::new(
            n,
            |i| if i < 3 { "small.test" } else { "big.test" }.into(),
            |i| i as u64,
        );
        let (mut states, mut waiting) = (HashMap::new(), Waiting::default());
        let due = admit_cycle(&catalogue, &mut states, &mut waiting);
        assert_eq!(due.len(), MIN_NEW_PER_CYCLE);
        assert_eq!(due.iter().filter(|&&i| i < 3).count(), 3);
    }

    /// Changing the order while torrents wait ranks those, once, by the new
    /// one; back to `default`, they are spread by hash again and the queue
    /// is gone.
    #[test]
    fn a_new_order_ranks_what_is_waiting_again() {
        let n = MIN_NEW_PER_CYCLE * 3;
        let catalogue = Ranked::new(n, |_| "t.test".into(), |i| i as u64);
        let (mut states, mut waiting) = (HashMap::new(), Waiting::default());
        admit_cycle(&catalogue, &mut states, &mut waiting);
        *catalogue.sort.lock().unwrap() = AnnounceSort::Ratio;
        admit_cycle(&catalogue, &mut states, &mut waiting);
        {
            let ranked = catalogue.ranked.lock().unwrap();
            // The first cycle's admissions once; the rest twice, once per order.
            assert_eq!(
                ranked.values().filter(|&&c| c == 1).count(),
                MIN_NEW_PER_CYCLE
            );
            assert_eq!(
                ranked.values().filter(|&&c| c == 2).count(),
                n - MIN_NEW_PER_CYCLE
            );
        }
        *catalogue.sort.lock().unwrap() = AnnounceSort::Default;
        admit_cycle(&catalogue, &mut states, &mut waiting);
        assert_eq!(states.len(), n);
        assert!(waiting.queued.is_empty() && waiting.queues.is_empty());
    }

    /// A torrent that leaves while it waits is not admitted when its turn
    /// comes.
    #[test]
    fn a_torrent_gone_while_waiting_is_not_admitted() {
        let n = MIN_NEW_PER_CYCLE + 10;
        // The lowest indexes rank highest, so the ten left waiting are last.
        let catalogue = Ranked::new(n, |_| "t.test".into(), |i| (10_000 - i) as u64);
        let (mut states, mut waiting) = (HashMap::new(), Waiting::default());
        admit_cycle(&catalogue, &mut states, &mut waiting);
        // The ten lowest ranked are still waiting; the catalogue loses them.
        let shrunk = Arc::new(Ranked {
            n: MIN_NEW_PER_CYCLE,
            sort: std::sync::Mutex::new(AnnounceSort::Size),
            host: catalogue.host,
            key: catalogue.key,
            ranked: Default::default(),
        });
        let due = admit_cycle(&shrunk, &mut states, &mut waiting);
        assert!(due.is_empty(), "{due:?}");
        assert!(waiting.queued.is_empty());
        assert_eq!(states.len(), MIN_NEW_PER_CYCLE);
    }

    /// ⭐ Admission never runs faster than the steady state it leads to.
    ///
    /// That is the whole justification for the quota: a catalogue of N torrents
    /// will announce at `N / interval` per second once every one of them has a
    /// deadline, so taking them on at that same rate adds nothing a tracker was
    /// not going to see anyway. The old flat 500/cycle was BOTH too slow for a
    /// large catalogue (98 minutes of climb at 300k, 5h33 at 1M, during which
    /// the torrents not yet admitted announced nowhere) and unrelated to the
    /// load it claimed to bound.
    #[test]
    fn admission_never_exceeds_the_steady_state_it_leads_to() {
        // ⚠ Above the floor only. Below it the floor wins, on purpose: a 5k
        // catalogue has a 2.8/s regime, and admitting at the floor's 10/s to
        // get it in within minutes is a rate no tracker has an opinion about.
        // The rule is about large catalogues, where the absolute numbers bite.
        for total in [50_000usize, 300_000, 1_000_000] {
            let quota = admit_quota(total);
            assert!(
                quota > MIN_NEW_PER_CYCLE,
                "{total} should be past the floor"
            );
            let admit_per_s = quota as f64 / RECONCILE.as_secs_f64();
            let steady_per_s = total as f64 / DEFAULT_INTERVAL.as_secs_f64();
            assert!(
                admit_per_s <= steady_per_s * 1.05,
                "{total}: admitting {admit_per_s}/s exceeds the {steady_per_s}/s regime"
            );
        }
        // And the floor never lets a small catalogue announce at a rate worth
        // noticing in absolute terms.
        let floor_per_s = MIN_NEW_PER_CYCLE as f64 / RECONCILE.as_secs_f64();
        assert!(floor_per_s <= 20.0, "the floor alone is {floor_per_s}/s");
    }

    /// Whatever its size, the catalogue is taken on in about one interval.
    #[test]
    fn a_catalogue_joins_in_one_interval_whatever_its_size() {
        for total in [50_000usize, 300_000, 1_000_000] {
            let cycles = total as f64 / admit_quota(total) as f64;
            let minutes = cycles * RECONCILE.as_secs_f64() / 60.0;
            let target = DEFAULT_INTERVAL.as_secs_f64() / 60.0;
            assert!(
                (minutes - target).abs() <= 1.0,
                "{total} torrents take {minutes} minutes, expected about {target}"
            );
        }
    }

    /// A small catalogue must not crawl: `300 / 1800` is one torrent per cycle,
    /// which would take an hour to admit three hundred torrents.
    #[test]
    fn a_small_catalogue_gets_the_floor() {
        assert_eq!(admit_quota(300), MIN_NEW_PER_CYCLE);
        assert_eq!(admit_quota(0), MIN_NEW_PER_CYCLE);
    }

    /// ⭐ THE SHAPE, not just the rate. A quota that leaves in one burst is the
    /// thundering herd this limit exists to prevent -- and the burst gets bigger
    /// now that the quota scales. Measured on 2026-09-17 before this existed:
    /// the announce rate alternated 127/s and 0 on a 10s period.
    #[test]
    fn the_offset_spreads_a_group_across_the_window() {
        let window = RECONCILE;
        let offsets: Vec<u128> = (0..500)
            .map(|i| spread(&nth(i), window).as_millis())
            .collect();

        assert!(
            offsets.iter().all(|o| *o < window.as_millis()),
            "an offset must stay inside the window"
        );
        // Spread across the window rather than clumped: every tenth of the
        // window holds some of them.
        let tenth = window.as_millis() / 10;
        let buckets: std::collections::HashSet<u128> = offsets.iter().map(|o| o / tenth).collect();
        assert_eq!(
            buckets.len(),
            10,
            "500 torrents left {} of 10 slots empty",
            10 - buckets.len()
        );
    }

    /// Deterministic: the same torrent always lands on the same offset, so a
    /// group that was spread apart stays apart instead of re-converging.
    #[test]
    fn the_offset_is_stable_for_a_given_torrent() {
        let h = [0xaa; 20];
        assert_eq!(spread(&h, RECONCILE), spread(&h, RECONCILE));
        assert_ne!(
            spread(&h, RECONCILE),
            spread(&[0xbb; 20], RECONCILE),
            "two torrents must not share one offset"
        );
        assert_eq!(
            spread(&h, Duration::ZERO),
            Duration::ZERO,
            "a zero window is not a panic"
        );
    }

    /// The phase is not a property of the info hash alone: two processes (two
    /// installs, or one install across a restart) place the same torrent at
    /// different offsets, so where a torrent announces cannot be predicted
    /// from its hash by anyone outside.
    #[test]
    fn the_offset_changes_with_the_process_salt() {
        let h = [0xaa; 20];
        let window = RECONCILE;
        assert_eq!(
            spread_with_salt(1, &h, window),
            spread_with_salt(1, &h, window)
        );
        let distinct: std::collections::HashSet<Duration> = (0..16u64)
            .map(|salt| spread_with_salt(salt, &h, window))
            .collect();
        assert!(
            distinct.len() > 1,
            "16 different salts gave one phase: the offset is a function of the hash alone"
        );
    }

    fn fresh() -> State {
        State {
            first_announce: false,
            forced_next: false,
            in_flight: false,
            missed: 0,
            epoch: 0,
            last_bump: None,
            interval_s: DEFAULT_INTERVAL.as_secs() as u32,
            host: Arc::from(""),
        }
    }

    fn answered(throttled: bool) -> Outcome {
        Outcome {
            info_hash: "x".into(),
            next_in: DEFAULT_INTERVAL,
            gone: false,
            throttled,
            timed_out: false,
            registration_retry: false,
            hosts: Vec::new(),
        }
    }

    /// Feed a tracker one cycle of `n` answers at `lat` seconds and step it.
    fn cycle(t: &mut Tracker, lat: f64, n: usize, busy: bool) {
        for _ in 0..n {
            t.in_flight += 1;
            t.done(&answered(false), Duration::from_secs_f64(lat));
        }
        if busy {
            t.pending.push_back(Deadline {
                at: Instant::now(),
                info_hash: k("q"),
                epoch: 0,
            });
        } else {
            t.pending.clear();
        }
        t.adjust();
    }

    /// A tracker serving at most `cap` answers a second at `base` seconds each;
    /// past that, requests queue on its side (Little's law) -- what a tracker
    /// did on 2026-09-28. Work always waiting; one cycle at the current limit.
    fn saturable_cycle(t: &mut Tracker, base: f64, cap: f64) -> (f64, f64) {
        let rate = (t.limit as f64 / base).min(cap);
        let lat = (t.limit as f64 / rate).max(base);
        let n = (rate * RECONCILE.as_secs_f64()) as usize;
        cycle(t, lat, n, true);
        (rate, lat)
    }

    /// Answering at its natural speed, with work waiting and each rise buying
    /// more answers: an eighth more per cycle.
    #[test]
    fn a_calm_busy_tracker_is_given_more() {
        let mut t = Tracker::new();
        let mut seen = vec![t.limit];
        for _ in 0..4 {
            saturable_cycle(&mut t, 0.5, 100_000.0);
            seen.push(t.limit);
        }
        assert_eq!(seen, [32, 36, 40, 45, 50]);
    }

    /// ⭐ The runaway of both earlier versions: a tracker that saturates at
    /// 350/s with 0.5 s answers has its knee at 175 in flight. The limit must
    /// settle near it -- not climb into the thousands while the tracker's queue
    /// grows -- and throughput must stay at the tracker's ceiling.
    #[test]
    fn a_saturated_tracker_is_held_near_its_knee() {
        let mut t = Tracker::new();
        let (mut rates, mut lats, mut limits) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..400 {
            let (r, l) = saturable_cycle(&mut t, 0.5, 350.0);
            rates.push(r);
            lats.push(l);
            limits.push(t.limit);
        }
        let tail = 100;
        let max_limit = *limits[limits.len() - tail..].iter().max().unwrap();
        let mean_rate: f64 = rates[rates.len() - tail..].iter().sum::<f64>() / tail as f64;
        let max_lat = lats[lats.len() - tail..]
            .iter()
            .cloned()
            .fold(0.0, f64::max);
        assert!(
            max_limit < 175 * 2,
            "limit reached {max_limit}, the knee is 175"
        );
        assert!(
            mean_rate > 350.0 * 0.85,
            "throughput {mean_rate:.0}/s, ceiling 350/s"
        );
        assert!(
            max_lat < 0.5 * 2.0,
            "latency {max_lat:.2} s: the tracker's queue must not grow"
        );
    }

    /// Naturally spread answers -- half fast, half slow, no queue -- are not
    /// congestion: the limit must not fall.
    #[test]
    fn a_natural_spread_is_not_congestion() {
        let mut t = Tracker::new();
        for _ in 0..20 {
            // As many answers as slots: each rise pays.
            for i in 0..t.limit * 2 {
                t.in_flight += 1;
                let lat = if i % 2 == 0 { 0.1 } else { 0.9 };
                t.done(&answered(false), Duration::from_secs_f64(lat));
            }
            t.pending.push_back(Deadline {
                at: Instant::now(),
                info_hash: k("q"),
                epoch: 0,
            });
            t.adjust();
        }
        assert!(t.limit > HOST_START, "grew to {}, never cut", t.limit);
    }

    /// Nothing waiting, nothing to gain: the limit holds.
    #[test]
    fn an_idle_tracker_keeps_its_limit() {
        let mut t = Tracker::new();
        for _ in 0..10 {
            cycle(&mut t, 0.5, 5, false);
        }
        assert_eq!(t.limit, HOST_START);
    }

    /// Latency rising with our load must shrink the limit: a tracker falling
    /// to a tenth of its capacity is queueing us, and each cut shortens that
    /// queue -- so the cuts pay and continue down to the new knee.
    #[test]
    fn latency_rising_with_load_shrinks_the_limit() {
        let mut t = Tracker::new();
        for _ in 0..40 {
            saturable_cycle(&mut t, 0.5, 350.0);
        }
        let before = t.limit;
        for _ in 0..60 {
            saturable_cycle(&mut t, 0.5, 35.0);
        }
        // The new knee is 35/s x 0.5 s = 17.5 in flight.
        assert!(t.limit < 40, "{before} -> {}", t.limit);
    }

    /// A route that got slower for good becomes the new normal once the faster
    /// cycles have left the window, and the tracker grows again.
    #[test]
    fn a_permanent_slowdown_is_learnt() {
        let mut t = Tracker::new();
        for _ in 0..5 {
            saturable_cycle(&mut t, 0.5, 100_000.0);
        }
        let mut lowest = t.limit;
        for _ in 0..(BEST_WINDOW * 3) {
            saturable_cycle(&mut t, 1.2, 100_000.0);
            lowest = lowest.min(t.limit);
        }
        assert!(t.best_s > 1.0, "best moved to {}", t.best_s);
        assert!(
            t.limit > lowest,
            "grew again at the new normal: {} from {lowest}",
            t.limit
        );
    }

    /// A tracker slower than its one lucky cycle, whatever we send, is not
    /// congested: the limit must grow, not sit at the floor.
    #[test]
    fn latency_that_is_not_ours_is_learnt() {
        let mut t = Tracker::new();
        cycle(&mut t, 0.29, 20, true);
        for i in 0..40 {
            let lat = if i % 3 == 0 { 0.6 } else { 0.9 };
            let n = t.limit * 10;
            cycle(&mut t, lat, n, true);
        }
        assert!(t.limit > HOST_START, "stuck at {}", t.limit);
    }

    /// A probe that misses because of noise costs nothing: a tracker answering
    /// at its usual speed never ends below where it started.
    #[test]
    fn a_missed_probe_costs_nothing() {
        let mut t = Tracker::new();
        t.limit = 12;
        for i in 0..60 {
            // Answers flat at 180 a cycle whatever the limit, +-3%.
            let n = if i % 2 == 0 { 185 } else { 175 };
            cycle(&mut t, 0.6, n, true);
            assert!(t.limit >= 12, "fell to {} at cycle {i}", t.limit);
        }
    }

    #[test]
    fn refusals_and_timeouts_shrink_the_limit() {
        let mut t = Tracker::new();
        cycle(&mut t, 0.5, 20, true);
        let before = t.limit;
        for i in 0..100 {
            t.in_flight += 1;
            t.done(&answered(i < 5), Duration::from_millis(500));
        }
        t.adjust();
        assert_eq!(t.limit, before * 4 / 5);
        let before = t.limit;
        for i in 0..100 {
            t.in_flight += 1;
            let o = Outcome {
                timed_out: i < 10,
                ..answered(false)
            };
            t.done(&o, Duration::from_millis(500));
        }
        t.adjust();
        assert_eq!(t.limit, before * 4 / 5);
    }

    #[test]
    fn the_limit_stays_within_its_bounds() {
        let mut t = Tracker::new();
        for _ in 0..200 {
            saturable_cycle(&mut t, 0.5, 1e9);
        }
        assert_eq!(t.limit, HOST_MAX);
        for _ in 0..200 {
            for _ in 0..10 {
                t.in_flight += 1;
                t.done(&answered(true), Duration::from_millis(500));
            }
            t.adjust();
        }
        assert_eq!(t.limit, HOST_MIN, "backing off never goes to zero");
    }

    #[test]
    fn queued_and_running_jobs_share_the_global_concurrency_limit() {
        let (tx, mut rx) = mpsc::channel(2 * MAX_CONCURRENCY);
        let mut pool = Pool::default();
        let mut states = HashMap::new();
        let mut heap = BinaryHeap::new();
        let now = Instant::now();
        for host in 0..3 {
            let host_name: Arc<str> = Arc::from(format!("{host}.test"));
            let mut tracker = Tracker::new();
            tracker.limit = HOST_MAX;
            pool.trackers.insert(host_name.clone(), tracker);
            for i in 0..HOST_MAX {
                let hash = nth(host * HOST_MAX + i);
                states.insert(
                    hash,
                    State {
                        host: host_name.clone(),
                        ..fresh()
                    },
                );
                heap.push(Reverse(Deadline {
                    at: now,
                    info_hash: hash,
                    epoch: 0,
                }));
            }
        }
        pool.dispatch(now, &mut heap, &mut states, &tx);
        assert_eq!(pool.in_flight, MAX_CONCURRENCY);
        assert_eq!(rx.len(), MAX_CONCURRENCY);
        assert_eq!(
            pool.trackers
                .values()
                .map(|t| t.pending.len())
                .sum::<usize>(),
            HOST_MAX
        );

        let job = rx.try_recv().unwrap();
        let hash = hex_decode(&job.info_hash).unwrap();
        states.get_mut(&hash).unwrap().in_flight = false;
        pool.done(Some(&hash), &answered(false), Duration::from_millis(1));
        pool.dispatch(now, &mut heap, &mut states, &tx);
        assert_eq!(pool.in_flight, MAX_CONCURRENCY);
        assert_eq!(
            rx.len(),
            MAX_CONCURRENCY,
            "one completed job admits one replacement"
        );
    }

    /// ⭐ A torrent waits on its first tracker's slot, but one pass can speak
    /// to a backup as well. What the backup answered (429, a timeout, its
    /// latency) is the backup's: charged to the first tracker, a rate limit
    /// that is not the first's shrank the first's limit and left the backup's
    /// alone, and a pass that never reached the first still fed it a latency.
    #[test]
    fn what_a_backup_tracker_answers_is_charged_to_the_backup() {
        let (tx, mut rx) = mpsc::channel::<Job>(10_000);
        let mut states = HashMap::new();
        let mut heap = BinaryHeap::new();
        let now = Instant::now() + Duration::from_secs(10);
        let first: Arc<str> = Arc::from("first.example");
        let backup: Arc<str> = Arc::from("backup.example");
        // Eight torrents wait on `first`; one waits on `backup`, so the pool
        // holds state for both.
        let mut waiting_on_first = Vec::new();
        for i in 0..9 {
            let h = k(&format!("t{i}"));
            let host = if i < 8 { &first } else { &backup };
            if i < 8 {
                waiting_on_first.push(h);
            }
            states.insert(
                h,
                State {
                    host: host.clone(),
                    ..fresh()
                },
            );
            heap.push(Reverse(Deadline {
                at: now,
                info_hash: h,
                epoch: 0,
            }));
        }
        let mut pool = Pool::default();
        pool.dispatch(now, &mut heap, &mut states, &tx);
        while rx.try_recv().is_ok() {}
        let result = |host: &str, throttled: bool, timed_out: bool| HostResult {
            host: host.to_string(),
            took: Duration::from_millis(300),
            throttled,
            timed_out,
        };
        for (i, h) in waiting_on_first.iter().enumerate() {
            let hosts = if i < 4 {
                // first answered fine, the backup said 429.
                vec![
                    result("first.example", false, false),
                    result("backup.example", true, false),
                ]
            } else {
                // first was not reached; the backup timed out.
                vec![result("backup.example", false, true)]
            };
            pool.done(
                Some(h),
                &Outcome {
                    throttled: i < 4,
                    timed_out: i >= 4,
                    hosts,
                    ..answered(false)
                },
                Duration::from_millis(900),
            );
        }
        let (f, b) = (&pool.trackers[&first], &pool.trackers[&backup]);
        assert_eq!((f.n, f.throttled, f.timed_out), (4, 0, 0), "first");
        assert_eq!((b.n, b.throttled, b.timed_out), (8, 4, 4), "backup");
        assert_eq!(f.in_flight, 0, "every slot of first came back");
    }

    /// ⭐ Isolation: a saturated tracker fills its own queue and leaves the
    /// others their slots.
    #[test]
    fn a_full_tracker_does_not_hold_the_others() {
        let (tx, mut rx) = mpsc::channel::<Job>(10_000);
        let mut states = HashMap::new();
        let mut heap = BinaryHeap::new();
        let now = Instant::now() + Duration::from_secs(10);
        let slow: Arc<str> = Arc::from("slow.example");
        let fast: Arc<str> = Arc::from("fast.example");
        for i in 0..100 {
            let h = k(&format!("s{i}"));
            states.insert(
                h,
                State {
                    host: slow.clone(),
                    ..fresh()
                },
            );
            heap.push(Reverse(Deadline {
                at: now,
                info_hash: h,
                epoch: 0,
            }));
        }
        for i in 0..10 {
            let h = k(&format!("f{i}"));
            states.insert(
                h,
                State {
                    host: fast.clone(),
                    ..fresh()
                },
            );
            heap.push(Reverse(Deadline {
                at: now,
                info_hash: h,
                epoch: 0,
            }));
        }
        let mut pool = Pool::default();
        pool.dispatch(now, &mut heap, &mut states, &tx);
        let mut sent = Vec::new();
        while let Ok(j) = rx.try_recv() {
            sent.push(hex_decode(&j.info_hash).expect("a job is spelled in hex"));
        }
        assert_eq!(
            sent.iter().filter(|h| h[0] == b'f').count(),
            10,
            "every fast torrent went out"
        );
        assert_eq!(
            sent.iter().filter(|h| h[0] == b's').count(),
            HOST_START,
            "the slow tracker got its limit, no more"
        );
        assert_eq!(
            pool.trackers[&slow].pending.len(),
            100 - HOST_START,
            "the rest waits on the slow tracker's queue"
        );
        assert!(
            heap.is_empty(),
            "nothing due is left in the heap to spin on"
        );
        // A freed slot on the slow tracker takes the next in its queue.
        let first = *sent.iter().find(|h| h[0] == b's').unwrap();
        states.get_mut(&first).unwrap().in_flight = false;
        pool.done(
            Some(&first),
            &Outcome {
                info_hash: hex_encode(&first),
                ..answered(false)
            },
            Duration::from_millis(100),
        );
        pool.dispatch(now, &mut heap, &mut states, &tx);
        assert_eq!(
            rx.try_recv()
                .map(|j| hex_decode(&j.info_hash).ok().map(|h| h[0])),
            Ok(Some(b's'))
        );
    }

    /// Lateness counts only real deadlines: not the future, not a torrent a
    /// worker holds, not a deadline a bump made stale.
    #[test]
    fn lateness_is_measured_on_live_deadlines_only() {
        let now = Instant::now() + Duration::from_secs(1000);
        let mut states = HashMap::new();
        states.insert(k("late"), fresh());
        states.insert(
            k("soon"),
            State {
                interval_s: 60,
                ..fresh()
            },
        );
        states.insert(
            k("held"),
            State {
                in_flight: true,
                ..fresh()
            },
        );
        states.insert(
            k("bumped"),
            State {
                epoch: 1,
                ..fresh()
            },
        );
        let mut heap = BinaryHeap::new();
        let d = |h: &str, at: Instant, epoch: u64| {
            Reverse(Deadline {
                at,
                info_hash: k(h),
                epoch,
            })
        };
        heap.push(d("late", now - Duration::from_secs(100), 0));
        heap.push(d("soon", now + Duration::from_secs(10), 0));
        heap.push(d("held", now - Duration::from_secs(500), 0));
        heap.push(d("bumped", now - Duration::from_secs(700), 0));
        heap.push(d("bumped", now + Duration::from_secs(5), 1));
        heap.push(d("forgotten", now - Duration::from_secs(900), 0));
        let h = measure(&states, &heap, &Pool::default(), now);
        assert_eq!(h.late, 1);
        assert_eq!(h.lag_p50, Duration::from_secs(100));
        let want = 3.0 / 1800.0 + 1.0 / 60.0;
        assert!((h.needed_per_s - want).abs() < 1e-9, "{}", h.needed_per_s);
    }

    #[test]
    fn a_deadline_just_due_is_not_late() {
        let now = Instant::now() + Duration::from_secs(100);
        let mut states = HashMap::new();
        states.insert(k("a"), fresh());
        let mut heap = BinaryHeap::new();
        heap.push(Reverse(Deadline {
            at: now - Duration::from_secs(2),
            info_hash: k("a"),
            epoch: 0,
        }));
        assert_eq!(
            measure(&states, &heap, &Pool::default(), now).late,
            0,
            "dispatch takes a moment"
        );
    }

    /// A person's bump lifts `min interval`; an owed event's does not.
    #[test]
    fn a_person_s_bump_is_forced_and_an_internal_one_is_not() {
        let (mut states, mut heap) = (HashMap::new(), BinaryHeap::new());
        assert_eq!(
            bump_now(&mut states, &mut heap, k("ev"), false),
            BumpOutcome::Bumped
        );
        assert!(
            !states[&k("ev")].forced_next,
            "an owed event is not a forced re-announce"
        );
        assert_eq!(
            bump_now(&mut states, &mut heap, k("btn"), true),
            BumpOutcome::Bumped
        );
        assert!(states[&k("btn")].forced_next, "the button is");
    }

    /// Only a registration retry comes back in seconds; any other sub-minute
    /// request is raised to a minute (4.3 stretched it to the 30-minute
    /// default), no answer takes the default, and the retry has its own floor.
    #[test]
    fn only_a_registration_retry_may_wait_under_a_minute_and_short_waits_are_a_minute() {
        let o = |secs: u64, retry: bool| Outcome {
            next_in: Duration::from_secs(secs),
            registration_retry: retry,
            ..answered(false)
        };
        assert_eq!(wait_after(&o(7, true)), Duration::from_secs(7));
        assert_eq!(
            wait_after(&o(1, true)),
            REGISTRATION_RETRY_FLOOR,
            "never a spin"
        );
        assert_eq!(wait_after(&o(7, false)), MIN_INTERVAL);
        assert_eq!(wait_after(&o(0, false)), DEFAULT_INTERVAL);
        assert_eq!(wait_after(&o(900, false)), Duration::from_secs(900));
    }

    /// ⭐ The whole point of the button: skip the queue.
    #[test]
    fn a_bump_goes_to_the_head_of_the_queue() {
        let mut states = HashMap::new();
        let mut heap = BinaryHeap::new();
        states.insert(k("a"), fresh());
        states.insert(k("b"), fresh());
        let now = Instant::now();
        // "a" is not due for half an hour.
        heap.push(Reverse(Deadline {
            at: now + DEFAULT_INTERVAL,
            info_hash: k("a"),
            epoch: 0,
        }));
        heap.push(Reverse(Deadline {
            at: now + Duration::from_secs(60),
            info_hash: k("b"),
            epoch: 0,
        }));

        assert_eq!(
            bump_now(&mut states, &mut heap, k("a"), true),
            BumpOutcome::Bumped
        );

        let Reverse(head) = heap.peek().expect("a deadline");
        assert_eq!(
            head.info_hash,
            k("a"),
            "the bumped torrent must come out first"
        );
        assert!(
            head.at <= Instant::now(),
            "and it must be due now, not later"
        );
    }

    /// Without the epoch this test fails by announcing twice: the deadline the
    /// bump replaced is still in the heap and nothing marks it as superseded.
    #[test]
    fn a_deadline_made_before_a_bump_is_stale() {
        let mut states = HashMap::new();
        let mut heap = BinaryHeap::new();
        states.insert(k("a"), fresh());
        heap.push(Reverse(Deadline {
            at: Instant::now(),
            info_hash: k("a"),
            epoch: 0,
        }));

        assert_eq!(
            bump_now(&mut states, &mut heap, k("a"), true),
            BumpOutcome::Bumped
        );

        let epoch = states[&k("a")].epoch;
        assert_eq!(epoch, 1);
        let stale = heap.iter().filter(|Reverse(d)| d.epoch != epoch).count();
        let live = heap.iter().filter(|Reverse(d)| d.epoch == epoch).count();
        assert_eq!(
            (stale, live),
            (1, 1),
            "one superseded deadline, one current"
        );
    }

    /// The button must not become a hammer on a private tracker.
    #[test]
    fn a_second_bump_inside_the_cooldown_is_refused() {
        let mut states = HashMap::new();
        let mut heap = BinaryHeap::new();
        states.insert(k("a"), fresh());

        assert_eq!(
            bump_now(&mut states, &mut heap, k("a"), true),
            BumpOutcome::Bumped,
            "first press works"
        );
        assert!(
            matches!(
                bump_now(&mut states, &mut heap, k("a"), true),
                BumpOutcome::Cooldown { .. }
            ),
            "second press is refused"
        );
        assert_eq!(heap.len(), 1, "and schedules nothing extra");
    }

    /// ⭐ The refusal must be NAMED, not merely counted. 540 torrents were left
    /// on `invalid passkey` on 2026-09-12 because a bulk reannounce inside the
    /// cooldown answered ok for every one of them and did nothing.
    #[test]
    fn a_refused_bump_says_why_and_when_to_come_back() {
        let mut states = HashMap::new();
        let mut heap = BinaryHeap::new();
        states.insert(k("a"), fresh());

        assert_eq!(
            bump_now(&mut states, &mut heap, k("a"), true),
            BumpOutcome::Bumped
        );
        match bump_now(&mut states, &mut heap, k("a"), true) {
            BumpOutcome::Cooldown { retry_in } => {
                assert!(retry_in <= BUMP_COOLDOWN, "never longer than the cooldown");
                assert!(
                    !retry_in.is_zero(),
                    "and a caller can be told when to retry"
                );
            }
            other => panic!("expected a cooldown refusal, got {other:?}"),
        }

        // A torrent already with a worker is refused for its own reason: the
        // announce being asked for is the one in progress.
        states.insert(
            k("b"),
            State {
                in_flight: true,
                ..fresh()
            },
        );
        assert_eq!(
            bump_now(&mut states, &mut heap, k("b"), true),
            BumpOutcome::InFlight
        );
    }

    /// A torrent still waiting its turn to join must be announceable by hand:
    /// at 500 per cycle a 300k catalogue takes over an hour to be admitted, and
    /// "wait an hour" is not an answer to someone pressing reannounce.
    #[test]
    fn a_bump_admits_a_torrent_the_scheduler_has_never_seen() {
        let mut states = HashMap::new();
        let mut heap = BinaryHeap::new();

        assert_eq!(
            bump_now(&mut states, &mut heap, k("new"), true),
            BumpOutcome::Bumped
        );

        assert!(
            states.contains_key(&k("new")),
            "admitted outside MIN_NEW_PER_CYCLE"
        );
        assert!(
            states[&k("new")].first_announce,
            "and it announces as a first announce"
        );
        assert_eq!(heap.len(), 1);
    }

    /// What `admit_added` works on, with a catalogue of one tracker.
    struct Added {
        states: HashMap<InfoHash, State>,
        heap: BinaryHeap<Reverse<Deadline>>,
        hosts: HashMap<String, Arc<str>>,
        at_once: usize,
    }

    impl Added {
        fn new() -> Self {
            Self {
                states: HashMap::new(),
                heap: BinaryHeap::new(),
                hosts: HashMap::new(),
                at_once: NEW_AT_ONCE,
            }
        }

        fn add(&mut self, hash: InfoHash) {
            admit_added(
                &OneTracker,
                &mut self.states,
                &mut self.heap,
                &mut self.hosts,
                hash,
                &mut self.at_once,
            );
        }
    }

    struct OneTracker;
    impl Catalogue for OneTracker {
        fn hashes(&self) -> Vec<InfoHash> {
            Vec::new()
        }
        fn host_of(&self, _: &InfoHash) -> String {
            "tracker.example".into()
        }
    }

    /// It waits for its own tracker's slot, like any other announce.
    #[test]
    fn an_added_torrent_is_due_now_on_its_own_tracker() {
        let mut a = Added::new();
        a.add(k("new"));
        let Reverse(d) = a.heap.peek().expect("a deadline");
        assert!(d.at <= Instant::now());
        assert_eq!(&*a.states[&k("new")].host, "tracker.example");
        assert!(a.states[&k("new")].first_announce);
    }

    /// A bulk add, one by one or not, must not become a burst: past the limit
    /// the torrents are left to the catalogue, which spreads them.
    #[test]
    fn only_so_many_added_torrents_go_at_once() {
        let mut a = Added::new();
        for i in 0..500 {
            a.add(nth(i));
        }
        assert_eq!(a.heap.len(), NEW_AT_ONCE);
        assert_eq!(a.states.len(), NEW_AT_ONCE, "the rest is left to reconcile");
    }

    #[test]
    fn an_added_torrent_already_scheduled_is_brought_forward_once() {
        let mut a = Added::new();
        a.states.insert(k("a"), State::new(Arc::from("")));
        a.heap.push(Reverse(Deadline {
            at: Instant::now() + RECONCILE,
            info_hash: k("a"),
            epoch: 0,
        }));
        a.add(k("a"));
        let live: Vec<Instant> = a
            .heap
            .iter()
            .filter(|Reverse(d)| d.epoch == a.states[&k("a")].epoch)
            .map(|Reverse(d)| d.at)
            .collect();
        assert_eq!(live.len(), 1, "one live deadline, not two announces");
        assert!(live[0] <= Instant::now());
    }

    /// Removed and added again before a reconcile saw it leave: what is held
    /// under its hash belongs to the one that left.
    #[test]
    fn a_torrent_added_again_does_not_wait_for_the_old_ones_turn() {
        let mut a = Added::new();
        a.states.insert(k("a"), fresh());
        a.heap.push(Reverse(Deadline {
            at: Instant::now() + DEFAULT_INTERVAL,
            info_hash: k("a"),
            epoch: 0,
        }));
        a.add(k("a"));
        let Reverse(d) = a.heap.peek().unwrap();
        assert!(d.at <= Instant::now());
        assert_eq!(d.epoch, a.states[&k("a")].epoch);
        assert!(a.states[&k("a")].first_announce);
    }

    /// Asked for while an announce is out, it follows that one, and counts
    /// against the limit like any other.
    #[test]
    fn a_torrent_added_while_its_hash_is_announced_goes_next() {
        let mut a = Added::new();
        a.states.insert(
            k("a"),
            State {
                in_flight: true,
                ..fresh()
            },
        );
        a.add(k("a"));
        assert!(a.heap.is_empty(), "not two at a time");
        assert_eq!(a.states[&k("a")].missed, MISSED_EVENT);
        assert_eq!(a.at_once, NEW_AT_ONCE - 1);
    }

    /// Torrents found by reconcile, and the events they owe.
    #[derive(Default)]
    struct Held {
        hashes: std::sync::Mutex<Vec<InfoHash>>,
        owed: std::sync::Mutex<HashSet<InfoHash>>,
    }
    impl Catalogue for Held {
        fn hashes(&self) -> Vec<InfoHash> {
            self.hashes.lock().unwrap().clone()
        }
    }

    struct Running {
        held: Arc<Held>,
        added: mpsc::Sender<InfoHash>,
        bump: mpsc::Sender<BumpReq>,
        sent: Arc<std::sync::Mutex<Vec<(InfoHash, Instant)>>>,
        /// When an announce that carried an event left.
        events: Arc<std::sync::Mutex<Vec<Instant>>>,
        /// Every announce answers that its torrent is gone.
        leaving: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Running {
        /// The scheduler itself, just past its first reconcile, with a
        /// tracker that answers at once.
        async fn start() -> Self {
            Self::with_answers_after(Duration::ZERO).await
        }

        async fn with_answers_after(took: Duration) -> Self {
            let held = Arc::new(Held::default());
            let events: Arc<std::sync::Mutex<Vec<Instant>>> = Default::default();
            let (catalogue, carried) = (held.clone(), events.clone());
            let leaving: Arc<std::sync::atomic::AtomicBool> = Default::default();
            let gone = leaving.clone();
            let sent: Arc<std::sync::Mutex<Vec<(InfoHash, Instant)>>> = Default::default();
            let log = sent.clone();
            let announce = Arc::new(move |job: Job| {
                let (log, carried) = (log.clone(), carried.clone());
                let (catalogue, gone) = (catalogue.clone(), gone.clone());
                async move {
                    let hash = hex_decode(&job.info_hash).unwrap();
                    log.lock().unwrap().push((hash, Instant::now()));
                    // Taken as the announce leaves, as the runner does.
                    if catalogue.owed.lock().unwrap().remove(&hash) {
                        carried.lock().unwrap().push(Instant::now());
                    }
                    tokio::time::sleep(took).await;
                    Outcome {
                        info_hash: job.info_hash,
                        gone: gone.load(Ordering::Relaxed),
                        ..answered(false)
                    }
                }
            });
            let (bump, bump_rx) = mpsc::channel(64);
            let (added, added_rx) = mpsc::channel(64);
            tokio::spawn(run(
                held.clone(),
                announce,
                bump_rx,
                added_rx,
                Arc::new(tokio::sync::Notify::new()),
                Arc::new(Admission::default()),
            ));
            tokio::time::sleep(BOOT_DELAY + Duration::from_secs(1)).await;
            Self {
                held,
                added,
                bump,
                sent,
                events,
                leaving,
            }
        }

        async fn bump(&self, info_hash: InfoHash, forced: bool) -> BumpOutcome {
            let (reply, answer) = oneshot::channel();
            let req = BumpReq {
                info_hash,
                forced,
                reply: Some(reply),
            };
            assert!(self.bump.send(req).await.is_ok());
            answer.await.unwrap()
        }

        /// The download is over: `completed` is owed, and asked for.
        async fn complete(&self, info_hash: InfoHash) -> BumpOutcome {
            self.held.owed.lock().unwrap().insert(info_hash);
            self.bump(info_hash, false).await
        }

        fn add(&self, hash: InfoHash) {
            self.held.hashes.lock().unwrap().push(hash);
            let _ = self.added.try_send(hash);
        }

        fn sent_within(&self, from: Instant, window: Duration) -> usize {
            let sent = self.sent.lock().unwrap();
            sent.iter().filter(|(_, at)| *at <= from + window).count()
        }
    }

    /// ⭐ The wait a person sees between adding a torrent and its first peer.
    /// And its `completed`, two seconds later, is not held by the cooldown of
    /// a manual announce: two announces, no more, once the cycles have passed.
    #[tokio::test(start_paused = true)]
    async fn an_added_torrent_announces_at_once_and_its_completion_too() {
        let r = Running::start().await;
        let start = Instant::now();
        r.add(k("a"));
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(r.sent_within(start, Duration::from_millis(100)), 1);

        assert_eq!(r.complete(k("a")).await, BumpOutcome::Bumped);
        tokio::time::sleep(3 * RECONCILE).await;
        assert_eq!(r.sent.lock().unwrap().len(), 2);
    }

    /// ⭐ A client that re-announces a race by hand while it downloads must not
    /// cost it its `completed`: said now, not at the next interval.
    #[tokio::test(start_paused = true)]
    async fn a_completion_soon_after_a_manual_announce_goes_out_at_once() {
        let r = Running::start().await;
        r.add(k("a"));
        tokio::time::sleep(Duration::from_secs(7)).await;
        assert_eq!(r.bump(k("a"), true).await, BumpOutcome::Bumped);
        tokio::time::sleep(Duration::from_secs(3)).await;
        let done = Instant::now();
        r.complete(k("a")).await;
        tokio::time::sleep(3 * RECONCILE).await;
        let events = r.events.lock().unwrap().clone();
        assert_eq!(events.len(), 1, "one completed");
        assert!(events[0] - done < Duration::from_millis(100));
        assert_eq!(r.sent.lock().unwrap().len(), 3, "and nothing more");
        assert!(
            matches!(r.bump(k("a"), true).await, BumpOutcome::Cooldown { .. }),
            "the person's button still waits"
        );
    }

    /// Finished while the first announce was still out: that one left without
    /// the event, so another carries it as soon as it is back.
    #[tokio::test(start_paused = true)]
    async fn a_completion_during_an_announce_goes_out_when_it_returns() {
        let answer = Duration::from_secs(4);
        let r = Running::with_answers_after(answer).await;
        let start = Instant::now();
        r.add(k("a"));
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(r.complete(k("a")).await, BumpOutcome::InFlight);
        tokio::time::sleep(3 * RECONCILE).await;
        let events = r.events.lock().unwrap().clone();
        assert_eq!(events.len(), 1, "one completed");
        assert!(events[0] - start < answer + Duration::from_millis(100));
        assert_eq!(r.sent.lock().unwrap().len(), 2, "and nothing more");
    }

    /// Resumed while its `stopped` was out: the runner has done with the
    /// torrent, the engine has not. And one that is really gone is let go.
    #[tokio::test(start_paused = true)]
    async fn a_resume_during_the_last_announce_goes_out_when_it_returns() {
        let answer = Duration::from_secs(4);
        let r = Running::with_answers_after(answer).await;
        r.leaving.store(true, Ordering::Relaxed);
        let start = Instant::now();
        r.added.send(k("a")).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(r.bump(k("a"), false).await, BumpOutcome::InFlight);
        tokio::time::sleep(3 * RECONCILE).await;
        let sent = r.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 2, "once more, not in a loop");
        assert!(sent[1].1 - start < answer + Duration::from_millis(100));
    }

    /// Hundreds added in a row stay spread, and every one announces once.
    #[tokio::test(start_paused = true)]
    async fn a_bulk_add_stays_spread_and_each_torrent_announces_once() {
        let r = Running::start().await;
        let start = Instant::now();
        for i in 0..300 {
            r.add(nth(i));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(
            r.sent_within(start, Duration::from_secs(2)),
            NEW_AT_ONCE,
            "only the first ones go at once"
        );
        tokio::time::sleep(6 * RECONCILE).await;
        let sent = r.sent.lock().unwrap();
        let distinct: HashSet<InfoHash> = sent.iter().map(|(h, _)| *h).collect();
        assert_eq!((sent.len(), distinct.len()), (300, 300));
        // No second holds more than what goes at once and its even share.
        let mut per_second: HashMap<u64, usize> = HashMap::new();
        for (_, at) in sent.iter() {
            *per_second.entry((*at - start).as_secs()).or_default() += 1;
        }
        let busiest = per_second.values().max().unwrap();
        assert!(*busiest <= NEW_AT_ONCE + 30, "{busiest} in one second");
    }

    /// The limit is per cycle: the next one lets new torrents through again.
    #[tokio::test(start_paused = true)]
    async fn the_next_cycle_lets_added_torrents_through_again() {
        let r = Running::start().await;
        for i in 0..NEW_AT_ONCE {
            r.add(nth(i));
        }
        tokio::time::sleep(RECONCILE + Duration::from_secs(1)).await;
        let start = Instant::now();
        r.add(k("later"));
        tokio::time::sleep(Duration::from_millis(100)).await;
        let sent = r.sent.lock().unwrap();
        assert!(sent.iter().any(|(h, at)| *h == k("later") && *at >= start));
    }

    /// `n` torrents tracked, each due `due` from `now`.
    fn tracked(
        n: usize,
        now: Instant,
        due: Duration,
    ) -> (HashMap<InfoHash, State>, BinaryHeap<Reverse<Deadline>>) {
        let mut states = HashMap::new();
        let mut heap = BinaryHeap::new();
        for i in 0..n {
            states.insert(nth(i), fresh());
            heap.push(Reverse(Deadline {
                at: now + due,
                info_hash: nth(i),
                epoch: 0,
            }));
        }
        (states, heap)
    }

    /// No tracker holds a floor.
    struct Open;
    impl Catalogue for Open {
        fn hashes(&self) -> Vec<InfoHash> {
            Vec::new()
        }
    }

    /// ⭐ #116: a new port reaches the trackers inside the window, not at each
    /// torrent's next interval half an hour away -- and spread across it, not
    /// as one burst.
    #[test]
    fn a_port_change_brings_every_announce_into_the_window_spread_out() {
        let now = Instant::now();
        let n = 5_000;
        let (mut states, mut heap) = tracked(n, now, DEFAULT_INTERVAL);
        let window = reannounce_window(n);

        assert_eq!(reannounce_all(&Open, &mut states, &mut heap, now), n);

        assert_eq!(heap.len(), n, "one deadline per torrent, no more");
        let at: Vec<Duration> = heap.iter().map(|Reverse(d)| d.at - now).collect();
        assert!(at.iter().all(|d| *d < window), "all inside {window:?}");
        // Ten slices of the window, none empty and none holding most of it.
        let mut slices = [0usize; 10];
        for d in &at {
            slices[(d.as_secs_f64() / window.as_secs_f64() * 10.0) as usize] += 1;
        }
        assert!(
            slices.iter().all(|&s| s > n / 20 && s < n / 5),
            "spread across the window: {slices:?}"
        );
    }

    /// A torrent already due keeps its turn, and one whose deadline a
    /// bump superseded leaves the heap rather than announce twice.
    #[test]
    fn a_port_change_keeps_a_due_deadline_and_drops_stale_ones() {
        let now = Instant::now();
        let (mut states, mut heap) = tracked(2, now, Duration::ZERO);
        // nth(1) was bumped: its old deadline is stale, its new one is live.
        states.get_mut(&nth(1)).unwrap().epoch = 1;
        heap.push(Reverse(Deadline {
            at: now,
            info_hash: nth(1),
            epoch: 1,
        }));

        assert_eq!(reannounce_all(&Open, &mut states, &mut heap, now), 0);

        let mut left: Vec<(InfoHash, u64, Duration)> = heap
            .iter()
            .map(|Reverse(d)| (d.info_hash, d.epoch, d.at - now))
            .collect();
        left.sort();
        assert_eq!(
            left,
            vec![(nth(0), 0, Duration::ZERO), (nth(1), 1, Duration::ZERO),]
        );
    }

    /// A tracker's `min interval` still holds: brought forward, but not
    /// before every tracker that has the torrent takes an announce again.
    #[test]
    fn a_port_change_waits_for_each_tracker_s_min_interval() {
        struct Floored;
        impl Catalogue for Floored {
            fn hashes(&self) -> Vec<InfoHash> {
                Vec::new()
            }
            fn reopens_in(&self, info_hash: &InfoHash) -> Duration {
                if *info_hash == nth(0) {
                    Duration::from_secs(900)
                } else {
                    Duration::ZERO
                }
            }
        }
        let now = Instant::now();
        let (mut states, mut heap) = tracked(2, now, DEFAULT_INTERVAL);

        reannounce_all(&Floored, &mut states, &mut heap, now);

        let at = |h: InfoHash| {
            heap.iter()
                .find(|Reverse(d)| d.info_hash == h)
                .map(|Reverse(d)| d.at - now)
                .expect("a deadline")
        };
        assert!(at(nth(0)) >= Duration::from_secs(900), "the floor holds");
        assert!(at(nth(0)) < DEFAULT_INTERVAL, "and it still comes forward");
        assert!(at(nth(1)) < reannounce_window(2));
    }

    /// An announce in flight when the port moved told its trackers the old
    /// one: it comes back once they accept it again, not an interval on.
    #[test]
    fn an_announce_in_flight_at_a_port_change_goes_again_soon() {
        let now = Instant::now();
        let (mut states, mut heap) = tracked(1, now, DEFAULT_INTERVAL);
        states.insert(
            k("out"),
            State {
                in_flight: true,
                ..fresh()
            },
        );

        reannounce_all(&Open, &mut states, &mut heap, now);

        let state = states.get_mut(&k("out")).unwrap();
        assert_eq!(state.missed, MISSED_PORT);
        let floor = Duration::from_secs(300);
        assert_eq!(wait_for(state, &answered(false), || floor), floor);
        assert_eq!(state.missed, 0, "once");
        assert_eq!(
            wait_for(state, &answered(false), || floor),
            DEFAULT_INTERVAL
        );
        // Never under the shortest honest gap between two announces.
        state.missed |= MISSED_PORT;
        assert_eq!(
            wait_for(state, &answered(false), || Duration::ZERO),
            MIN_INTERVAL
        );
    }

    /// The window grows with the catalogue so a hoard is not re-announced in
    /// one burst, and is capped so it still beats the interval it replaces.
    #[test]
    fn the_reannounce_window_scales_with_the_catalogue_and_is_capped() {
        assert_eq!(reannounce_window(0), REANNOUNCE_MIN_WINDOW);
        assert_eq!(reannounce_window(5), REANNOUNCE_MIN_WINDOW);
        assert_eq!(reannounce_window(20_000), Duration::from_secs(200));
        let hoard = 250_000;
        let window = reannounce_window(hoard);
        assert_eq!(window, REANNOUNCE_MAX_WINDOW);
        assert!(window < DEFAULT_INTERVAL);
        // At most three times the steady rate the hoard already runs at.
        let steady = hoard as f64 / DEFAULT_INTERVAL.as_secs_f64();
        assert!(hoard as f64 / window.as_secs_f64() <= 3.0 * steady + 1e-9);
        assert_eq!(reannounce_window(usize::MAX), REANNOUNCE_MAX_WINDOW);
    }

    /// A tracker asking for a one-second interval is broken or hostile, and
    /// honouring it would be a flood we inflicted on ourselves.
    #[test]
    fn an_absurd_tracker_interval_falls_back_to_the_default() {
        let clamp = |d: Duration| {
            if d < MIN_INTERVAL {
                DEFAULT_INTERVAL
            } else {
                d
            }
        };
        assert_eq!(clamp(Duration::from_secs(1)), DEFAULT_INTERVAL);
        assert_eq!(clamp(Duration::from_secs(0)), DEFAULT_INTERVAL);
        assert_eq!(clamp(Duration::from_secs(1800)), Duration::from_secs(1800));
        // Exactly the floor is honoured: it is a floor, not a threshold.
        assert_eq!(clamp(MIN_INTERVAL), MIN_INTERVAL);
    }
}
