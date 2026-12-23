pub mod fastresume;
pub mod merkle;
pub mod meta;
pub mod metainfo;
pub mod piece_bytes;
pub mod piece_picker;
pub mod proof;
pub mod rate;
pub mod ratelimit;
pub mod statedb;
pub mod volume;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use dashmap::{DashMap, DashSet};
use tracing::{info, warn};

use crate::disk::DiskManager;
use futures::StreamExt;
use meta::{InfoHash, TorrentState, TorrentStatus};
#[cfg(test)]
use sha1::{Digest, Sha1};
use std::sync::OnceLock;
use tokio::sync::Semaphore;

/// Where one `remove_torrent` spent its time.
///
/// Deleting 1,813 torrents on 01/10/2026 took ~10 min, ~330 ms each, one after
/// the other. Every SQLite statement on the path measures under 1 ms and
/// unlinking a 12 GB file on ZFS ~6 ms, so ~320 ms per torrent is spent
/// WAITING somewhere in the process: the statedb connection, the map's shard
/// locks while the 1 Hz walk holds them, the fd cache. Each lock is split into
/// wait and hold, because "slow under the lock" and "slow to get the lock"
/// point at different culprits.
#[derive(Debug, Default, Clone, Copy)]
pub struct RemoveTimings {
    pub statedb_wait: std::time::Duration,
    pub statedb_hold: std::time::Duration,
    /// Clearing the saved mark and the legacy resume JSON unlink.
    pub resume_json: std::time::Duration,
    /// Getting the map entry: a shard READ lock, contended by the writers.
    pub map_wait: std::time::Duration,
    /// Holding it: flag, DHT untrack, collecting the file paths.
    pub map_hold: std::time::Duration,
    /// skey/incomplete/map removal: shard WRITE locks, which wait for every
    /// reader of the shard -- the 1 Hz `update_rates` walk among them.
    pub map_remove: std::time::Duration,
    pub publish: std::time::Duration,
    pub unlink: std::time::Duration,
    pub files: usize,
    /// Files left on disk because another torrent reads them.
    pub spared: usize,
    /// Files left on disk because this torrent never verified a piece of them
    /// (and they are not empty): it has no proof they are its own.
    pub unverified: usize,
    pub evict_wait: std::time::Duration,
    pub evict_hold: std::time::Duration,
    pub dirs: std::time::Duration,
    pub total: std::time::Duration,
}

/// Over this, a removal says where its time went. The measured healthy cost is
/// well under 10 ms; 50 is "something waited", not noise.
pub const SLOW_REMOVE: std::time::Duration = std::time::Duration::from_millis(50);

/// Milliseconds with a fractional part, for structured log fields.
pub fn ms(d: std::time::Duration) -> f64 {
    (d.as_micros() as f64) / 1000.0
}

impl RemoveTimings {
    /// Add another removal's stages to these: a delete of several copies is
    /// reported as one line.
    pub fn accumulate(&mut self, o: &RemoveTimings) {
        self.statedb_wait += o.statedb_wait;
        self.statedb_hold += o.statedb_hold;
        self.resume_json += o.resume_json;
        self.map_wait += o.map_wait;
        self.map_hold += o.map_hold;
        self.map_remove += o.map_remove;
        self.publish += o.publish;
        self.unlink += o.unlink;
        self.files += o.files;
        self.spared += o.spared;
        self.unverified += o.unverified;
        self.evict_wait += o.evict_wait;
        self.evict_hold += o.evict_hold;
        self.dirs += o.dirs;
        self.total += o.total;
    }

    /// One warn when slow, a debug line otherwise. For callers that do not
    /// fold these stages into a report of their own.
    pub fn report(&self, hash: &str) {
        if self.total >= SLOW_REMOVE {
            warn!(
                hash = %hash,
                total_ms = ms(self.total),
                statedb_wait_ms = ms(self.statedb_wait),
                statedb_hold_ms = ms(self.statedb_hold),
                resume_json_ms = ms(self.resume_json),
                map_wait_ms = ms(self.map_wait),
                map_hold_ms = ms(self.map_hold),
                map_remove_ms = ms(self.map_remove),
                publish_ms = ms(self.publish),
                unlink_ms = ms(self.unlink),
                files = self.files,
                evict_wait_ms = ms(self.evict_wait),
                evict_hold_ms = ms(self.evict_hold),
                dirs_ms = ms(self.dirs),
                "slow engine removal"
            );
        } else {
            tracing::debug!(hash = %hash, total_ms = ms(self.total), "engine removal");
        }
    }
}

/// Slots of `TorrentManager::cached_status_counts`: one per `TorrentStatus`
/// discriminant (0..=4), then the paused torrents, whatever their status.
pub const STATUS_SLOTS: usize = 6;
pub const STATUS_PAUSED: usize = 5;

/// A stored record the engine could not bring back at startup, or a store it
/// could not open: what would otherwise only be a WARN line in a log nobody
/// reads, while the torrent is simply absent from every list.
#[derive(Debug, Clone)]
pub struct StartupIssue {
    /// The torrent's info hash; empty when the issue is the store itself.
    pub info_hash: String,
    /// `resume_skipped`, `resume_refused`, `state_row_unreadable`,
    /// `resume_unreadable` or `state_db_unavailable`.
    pub kind: &'static str,
    pub detail: String,
}

/// The issues are listed up to this many per group (skipped rows, and every
/// other kind apart); the count is not capped.
pub const MAX_STARTUP_ISSUES: usize = 500;

/// How long a torrent stays "actively seeding" after its last upload.
pub const ACTIVE_HOLD: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Default)]
struct ActiveSet {
    last: std::collections::HashMap<InfoHash, std::time::Instant>,
}

/// How often `update_rates` walks the whole catalogue regardless.
const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// What one `update_rates` tick accumulates.
#[derive(Default)]
struct RateTick {
    total_ul: u64,
    total_dl: u64,
    active_peers: usize,
    with_peers: usize,
    uploading: usize,
    moved: (u64, u64),
    by_status: [usize; STATUS_SLOTS],
    uploaders: Vec<InfoHash>,
    /// Cold torrents to take out of the hot set once the walk is done.
    leaving: Vec<Arc<TorrentState>>,
    visited: usize,
}

/// How long a per-host tracker count is reused when nothing changed.
const TRACKER_HOSTS_TTL: std::time::Duration = std::time::Duration::from_secs(30);

struct TrackerHostsCache {
    at: std::time::Instant,
    generation: u64,
    counts: std::collections::HashMap<String, i64>,
}

/// When a torrent was added and completed in the client it comes from, as Unix
/// seconds. `None`: now, as for any new torrent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AddDates {
    pub added: Option<i64>,
    pub completed: Option<i64>,
}

// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
pub struct TorrentManager {
    torrents: DashMap<InfoHash, Arc<TorrentState>>,
    // Kept from construction; nothing reads it today.
    #[allow(dead_code)]
    data_dir: String,
    resume_dir: String,
    disk: Arc<DiskManager>,
    pub upload_rate: rate::RateTracker,
    pub download_rate: rate::RateTracker,
    pub cached_unseeded_peers: std::sync::atomic::AtomicUsize,
    /// Live swarm gauges for this engine, refreshed by `update_rates` every second.
    ///
    /// Cached rather than computed per request: the header polls them and a
    /// fresh walk of 300k torrents on every poll is the kind of O(N) the idle
    /// work was cut to avoid. `update_rates` already walks the map, so keeping
    /// these costs nothing beyond the adds.
    pub cached_active_peers: std::sync::atomic::AtomicUsize,
    pub cached_torrents_with_peers: std::sync::atomic::AtomicUsize,
    pub cached_torrents_uploading: std::sync::atomic::AtomicUsize,
    /// The torrents that uploaded within `ACTIVE_HOLD`, kept by `update_rates`
    /// (which already visits every torrent each second). "Actively seeding"
    /// reads this instead of the rate of the last second, which is zero for a
    /// torrent that serves in bursts: the filter, its chip and the rows
    /// disagreed with one another every other tick.
    active: std::sync::Mutex<ActiveSet>,
    /// Torrents added to this engine since the daemon started: what the Race
    /// strip calls Grabbed. Only a fresh add counts; startup restores its
    /// records through its own loader, and an adoption from another engine is
    /// a move, not a grab.
    added_session: std::sync::atomic::AtomicU64,
    /// What this manager's torrents tell it: the tracker generation (bumped
    /// when the set of hosts the catalogue names can have changed -- a torrent
    /// in or out here, or any torrent's tracker list written), the hot set and
    /// the dirty flag of `update_rates`. Every torrent holds a clone, see
    /// `meta::ManagerLink`.
    link: Arc<meta::ManagerLink>,
    /// When `update_rates` last walked the whole catalogue.
    last_sweep: std::sync::Mutex<Option<std::time::Instant>>,
    /// Torrents the last `update_rates` tick visited, for the tests.
    #[cfg(test)]
    visited_last_tick: std::sync::atomic::AtomicUsize,
    /// The last per-host count and when it was taken, for
    /// `tracker_host_counts`. The mutex is held to read or replace the entry,
    /// never across the walk.
    tracker_hosts: std::sync::Mutex<Option<TrackerHostsCache>>,
    /// Full catalogue walks done for `tracker_host_counts`, for the tests.
    #[cfg(test)]
    tracker_walks: std::sync::atomic::AtomicU64,
    /// Run by `insert_counted` just before the torrent enters the map: lets a
    /// test put a reader exactly in the window an insert opens.
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    before_map_insert: std::sync::Mutex<Option<Box<dyn FnOnce(&TorrentManager) + Send>>>,
    /// Run by the exit step of `update_rates` between a torrent's flag going
    /// down and its removal from the hot set, for the tests.
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    during_hot_exit: std::sync::Mutex<Option<Box<dyn FnOnce(&TorrentManager) + Send>>>,
    active_view: std::sync::RwLock<Arc<std::collections::HashSet<InfoHash>>>,
    /// Torrents per `TorrentStatus`, indexed by its discriminant, plus the
    /// paused ones at `STATUS_PAUSED`. Counted by the same walk, so /metrics
    /// and the anomaly report read a count instead of scanning a million
    /// torrents per request.
    pub cached_status_counts: [std::sync::atomic::AtomicUsize; STATUS_SLOTS],
    /// Resume records this engine has to restore at startup, and how many it
    /// has gone through. The startup screen reads them while the load runs.
    pub restore_total: std::sync::atomic::AtomicUsize,
    pub restore_done: std::sync::atomic::AtomicUsize,
    /// Cumulative bytes every torrent of this engine has moved, summed by the
    /// same `update_rates` walk. The header asked for these once a second per
    /// open tab, and each ask cloned the whole catalogue into a Vec to add two
    /// counters: at 500k torrents that was four full copies a second, fighting
    /// the peer tasks for the map's shard locks and freezing the header for
    /// the first quarter of an hour after a start. `totals_ready` stays false
    /// until the first walk, so an early reader is counted exactly instead of
    /// being handed a zero that would read as the whole library arriving.
    cached_total_uploaded: std::sync::atomic::AtomicU64,
    cached_total_downloaded: std::sync::atomic::AtomicU64,
    totals_ready: std::sync::atomic::AtomicBool,
    /// Bytes this engine has moved since this process started. Only ever
    /// grows; fed by `update_rates` and settled by `remove_torrent`, each byte
    /// exactly once (see `TorrentState::take_uncounted_with`).
    ///
    /// This is what "this session" and "today" are, and it is deliberately NOT
    /// derived from the totals above. Those are a sum of LIFETIME counters
    /// over the torrents currently loaded, so a delete takes the torrent's
    /// whole history out of them, and the old odometer had to guess how much
    /// of a fall was a delete. It compensated twice whenever a poll landed
    /// between the removal and the next 1 Hz cache refresh: on 01/10/2026,
    /// deleting 1,813 torrents through a selection job pushed the header's day
    /// and session figures up by roughly the lifetime bytes of the deleted
    /// torrents. A counter that only adds what moved has no fall to read.
    moved_uploaded: std::sync::atomic::AtomicU64,
    moved_downloaded: std::sync::atomic::AtomicU64,
    /// Save path -> how many torrents are saved there, kept as torrents come,
    /// go and move, so "which folders does this engine use" is a few dozen
    /// keys and never a walk of the catalogue.
    save_path_counts: std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, usize>>,
    /// Torrents that arrived (added, or pointed at another folder) since a
    /// reader last drained this, oldest first. See `note_arrival`.
    arrivals: std::sync::Mutex<ArrivalQueue>,
    arrivals_armed: std::sync::atomic::AtomicBool,
    /// The torrents put in this manager or pointed at another folder, newest
    /// last, for a reader that built something from the torrents' places and
    /// wants to know what changed since. Bounded: see `PlacedLog`.
    placed: std::sync::Mutex<PlacedLog>,
    // O(1) MSE inbound resolution: SHA1("req2"+info_hash) -> info_hash.
    // Avoids the O(N) SHA1 scan over all torrents per inbound handshake.
    skey_index: DashMap<[u8; 20], InfoHash>,
    /// Torrents that may still have something left to download.
    ///
    /// Work that only applies to an unfinished torrent -- the webseed scanner
    /// above all -- used to find its candidates by walking the whole
    /// catalogue. On a seedbox that is 293k entries scanned twice a second to
    /// select ~17, measured at ~19% of the process CPU on 2026-09-14.
    ///
    /// ⭐ Deliberately a SUPERSET of the true set, and that is what makes it
    /// safe. Only the three insertion sites have to be right; a missed removal
    /// costs one wasted predicate call on a list of tens, never a wrong
    /// answer, because `collect_incomplete` re-checks every entry and prunes
    /// the ones that no longer qualify. That is why no completion site needs
    /// to know this index exists -- `peer::download` has no handle on the
    /// manager anyway.
    incomplete: DashSet<InfoHash>,
    /// This engine's DHT node, once it has bootstrapped. Per manager rather
    /// than per process: two engines in one process each get their own node,
    /// and an engine with `enable_dht = false` simply never sets it.
    dht: std::sync::OnceLock<Arc<crate::dht::DhtSession>>,
    /// This engine's LSD socket, when it runs one (`lsd::start`). Per manager
    /// like the DHT: two engines in one process announce with their own port
    /// and cookie, and find each other.
    lsd: std::sync::OnceLock<Arc<crate::lsd::LsdSession>>,
    /// Claims, backoff and queue for this engine's webseed workers. Per
    /// manager for the same reason as the DHT: a hoard worker must not be able
    /// to claim a race torrent.
    webseed: crate::webseed::WebseedState,
    /// Magnet resolutions in flight for this engine.
    magnet: Arc<crate::magnet::MagnetJobs>,
    /// PEX and IPv6 for this engine. Handed to every torrent it owns.
    policy: Arc<crate::peer::extension::PeerPolicy>,
    /// Sources this engine is ignoring for naming info hashes it does not
    /// have (`max_unknown_infohash_per_ip`). Per engine like the limit.
    unknown_hashes: crate::peer::UnknownHashLimiter,
    /// The one summary line per window for those same handshakes.
    unknown_skeys: crate::peer::UnknownSkeyLog,
    /// IPs whose PROXY v2 headers this engine trusts. The firewall must
    /// guarantee only these can reach the PROXY v2 port; the header carries an
    /// attacker-chosen peer IP otherwise.
    trusted_proxy_sources: std::sync::OnceLock<Vec<std::net::IpAddr>>,
    /// `trusted_proxies`: when set, the only sources whose PROXY v2 headers
    /// are believed (an empty list: none). Unset keeps the built-in rule.
    trusted_proxies: std::sync::OnceLock<Vec<crate::peer::proxy_protocol::Cidr>>,
    /// Runtime listen-port rebind requests for this engine's listeners (TCP
    /// and uTP). The supervisor in `peer::listen` binds the new port first and
    /// only then lets go of the old one, so a refused port leaves the engine
    /// where it was; each request can carry a reply with the outcome.
    rebind_tx: std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<crate::peer::Rebind>>,
    /// The port trackers are told once a rebind moved the listener; 0 until
    /// then, meaning the configured one. Without it a rebind moved the accept
    /// socket while every announce kept handing out the old port, and peers
    /// dialled a port nothing listened on.
    live_port: std::sync::atomic::AtomicU16,
    /// The port the outside reaches the listener on, when a NAT in between
    /// translates it (NAT-PMP through a VPN tunnel: public 45133 -> our 16171).
    /// 0 = no translation: peers are told the port we listen on.
    external_port: std::sync::atomic::AtomicU16,
    /// Inbound peers from outside since start (`note_inbound_peer`).
    inbound_peers: std::sync::atomic::AtomicU64,
    /// No announce until a port is known: set while a forwarded port (gluetun)
    /// has not been read yet, so no tracker is ever handed a guess.
    port_pending: std::sync::atomic::AtomicBool,
    /// This engine's event stream.
    bus: crate::rpc::events::EventBus,
    /// Completions waiting to be persisted. A torrent that finishes is only
    /// durable once the store says so; anything that stopped the engine inside
    /// that window re-downloaded every byte on the next boot.
    completed_tx: tokio::sync::mpsc::UnboundedSender<InfoHash>,
    completed_rx: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<InfoHash>>>,
    /// Dial ceilings and gauges for this engine.
    limiter: Arc<crate::tracker::dial_limiter::DialLimiter>,
    /// Byte-rate caps for this engine, and the client pair above them.
    rates: Arc<ratelimit::EngineRates>,
    /// Pieces in flight across this engine's torrents and the block bytes
    /// they hold, kept by the pickers as they go.
    piece_mem: Arc<piece_picker::PieceMem>,
    /// Torrents whose `recheck_pending` mark moved and is not written yet,
    /// and whether a writer is draining them (`queue_mark_write`).
    mark_writes: std::sync::Mutex<(Vec<InfoHash>, bool)>,
    /// Asks the announcer to announce one torrent now, because it owes its
    /// trackers an event. Set by the announcer, which lives in the binary and
    /// cannot be named from here; unset, events wait for the next scheduled
    /// announce, which is how every test and a trackerless engine run.
    announce_hook: std::sync::OnceLock<Arc<dyn Fn(InfoHash) + Send + Sync>>,
    /// Told of each torrent added ready to announce (`announce_added`). Set by
    /// the announcer.
    added_hook: std::sync::OnceLock<Arc<dyn Fn(InfoHash) + Send + Sync>>,
    /// Told when the announced port moves after trackers were given one (a
    /// NAT-PMP renewal, gluetun's rotation, a rebind from the API): every
    /// tracker still hands peers the old port until each torrent's next
    /// announce, which for a seed is half an hour away. Set by the announcer.
    port_change_hook: std::sync::OnceLock<Arc<dyn Fn() + Send + Sync>>,
    /// Told when a torrent finishes DOWNLOADING -- the moment its trackers are
    /// owed `completed`, and no other. Set by the binary, whose workflows run
    /// on it; unset, a completion is persisted and announced and that is all.
    completion_hook: std::sync::OnceLock<Arc<dyn Fn(InfoHash) + Send + Sync>>,
    /// Durable per-torrent state. `None` only if SQLite could not be opened at
    /// all, in which case everything falls back to the legacy JSON directory
    /// so a broken database degrades into the old behaviour instead of losing
    /// state outright.
    state_db: Option<Arc<statedb::StateDb>>,
    /// Where the .torrent of a given info-hash REALLY comes from.
    ///
    /// The store keeps the metainfo as a blob keyed by info-hash; the file in
    /// uploads/ is a second copy of the same bytes, and the one the resume
    /// record points at by PATH. Two copies of one thing, and the authoritative
    /// one was the file -- which is how a library ends up restoring a torrent
    /// nobody asked for (see `record_matches_file`).
    ///
    /// A closure rather than a Store: this module has no business knowing what
    /// a session or a SQLite handle is. It asks for bytes by hash.
    blob_source: std::sync::RwLock<Option<Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>>>,
    /// Records refused at load because the file they point at holds another
    /// torrent.
    ///
    /// Published because the store reconcile deletes rows whose torrent is not
    /// in the engine, and for these the row is the LAST copy of the metainfo:
    /// reading "not loaded" as "delete it" turns a torrent that could still be
    /// repaired into one that cannot.
    refused_records: std::sync::Mutex<std::collections::HashSet<String>>,
    /// What startup could not restore (see `StartupIssue`): (how many, the
    /// first few). Read by the anomaly route.
    startup_issues: std::sync::Mutex<(usize, Vec<StartupIssue>)>,
    /// Test seam: runs inside `remove_torrent_sparing`, between the row's
    /// deletion and the torrent's leaving the map, where a sweep can land.
    #[cfg(test)]
    remove_window_hook: std::sync::Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Keep mirroring every record into the legacy `resume/` JSON directory.
    /// Off by default: the mirror costs one file write per torrent per sweep,
    /// which is the entire cost the state database exists to remove. Set
    /// TYPHON_RESUME_JSON=1 to keep both in step while validating.
    mirror_json: bool,
}

impl TorrentManager {
    /// Attach this engine's DHT node. Called once, after bootstrap.
    pub fn set_dht(&self, session: Arc<crate::dht::DhtSession>) {
        let _ = self.dht.set(session);
    }

    /// This engine's event stream.
    pub fn bus(&self) -> &crate::rpc::events::EventBus {
        &self.bus
    }

    /// Install the announcer's "announce this one now" entry point. Once.
    pub fn set_announce_hook(&self, hook: Arc<dyn Fn(InfoHash) + Send + Sync>) {
        let _ = self.announce_hook.set(hook);
    }

    /// This torrent owes its trackers an event (`completed`, `stopped`, a
    /// fresh `started`): ask for it to go out now rather than at the next
    /// scheduled announce, which for a seed can be half an hour away. A no-op
    /// without an announcer.
    pub fn announce_soon(&self, info_hash: &InfoHash) {
        if let Some(hook) = self.announce_hook.get() {
            hook(*info_hash);
        }
    }

    /// Install the announcer's "this one was just added" entry point. Once.
    pub fn set_added_hook(&self, hook: Arc<dyn Fn(InfoHash) + Send + Sync>) {
        let _ = self.added_hook.set(hook);
    }

    /// This torrent was just added and nothing holds it back: its first
    /// announce may go out now rather than with the catalogue. The caller says
    /// so once the add is over -- a check asked right after it would otherwise
    /// start under an announce that called us a leecher of data we hold.
    pub fn announce_added(&self, info_hash: &InfoHash) {
        if let Some(hook) = self.added_hook.get() {
            hook(*info_hash);
        }
    }

    /// Wake every session whose peer the IP filter now blocks, so it ends now
    /// rather than at its next message -- which for an idle seed-to-seed
    /// connection is minutes away. Through each peer's own `Notify`: waking
    /// through one shared one would make 67k sessions contend on it for
    /// every message they handle. Returns how many were woken.
    pub fn wake_filtered_peers(&self) -> usize {
        let mut n = 0;
        for t in self.all() {
            t.peers.for_each(|p| {
                if crate::ipfilter::blocked(p.addr.ip()) {
                    p.punch_wake.notify_one();
                    n += 1;
                }
            });
        }
        n
    }

    /// Install the "a download just finished" listener. Once.
    pub fn set_completion_hook(&self, hook: Arc<dyn Fn(InfoHash) + Send + Sync>) {
        let _ = self.completion_hook.set(hook);
    }

    /// A download finished: write it down, tell the trackers, tell whoever
    /// listens.
    ///
    /// ⚠️ Only the download path gets here (`notify_completed`, when the last
    /// piece verifies, or the last wanted one, or when the files still missing
    /// are skipped). A recheck that finds the data whole, or an add with
    /// the data already on disk, never does: the torrent was complete before,
    /// nothing was downloaded, and neither a tracker nor a workflow is owed a
    /// completion for it.
    pub fn on_completed(&self, ih: &InfoHash) {
        // The data before the record that says it is whole: this torrent's
        // files only.
        let report = self.disk.sync_torrent(ih);
        let lost = !report.failed.is_empty();
        self.retract_unsynced(report);
        self.persist_completed(ih);
        // Not a completion: the data is not all on the disk. The trackers
        // and the workflows hear of it when it is.
        if lost {
            return;
        }
        // `completed` is how a tracker records the snatch: say it now, not at
        // the next scheduled announce half an hour away.
        self.announce_soon(ih);
        if let Some(hook) = self.completion_hook.get() {
            hook(*ih);
        }
    }

    /// Taken once, by the task that persists this engine's completions.
    pub fn take_completion_receiver(
        &self,
    ) -> Option<tokio::sync::mpsc::UnboundedReceiver<InfoHash>> {
        self.completed_rx.lock().unwrap().take()
    }

    /// IPs whose PROXY v2 headers this engine trusts.
    pub fn trusted_proxy_sources(&self) -> &[std::net::IpAddr] {
        self.trusted_proxy_sources
            .get()
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    pub fn set_trusted_proxy_sources(&self, ips: Vec<std::net::IpAddr>) {
        let _ = self.trusted_proxy_sources.set(ips);
    }

    /// The `trusted_proxies` allowlist, or None when the option is absent.
    pub fn trusted_proxies(&self) -> Option<&[crate::peer::proxy_protocol::Cidr]> {
        self.trusted_proxies.get().map(|v| v.as_slice())
    }

    pub fn set_trusted_proxies(&self, list: Vec<crate::peer::proxy_protocol::Cidr>) {
        let _ = self.trusted_proxies.set(list);
    }

    /// Register this engine's listener rebind channel. Called once, by
    /// `peer::listen` when the supervisor comes up.
    pub fn set_rebind_tx(&self, tx: tokio::sync::mpsc::UnboundedSender<crate::peer::Rebind>) {
        let _ = self.rebind_tx.set(tx);
    }

    /// Ask this engine's listeners to move to `port`, without waiting for
    /// the outcome. False when the supervisor is not up yet. The announced
    /// port follows only once the new port is bound (`set_live_port`): a port
    /// that could not be bound is never handed to a tracker.
    pub fn request_listen_rebind(&self, port: u16) -> bool {
        match self.rebind_tx.get() {
            Some(tx) => tx.send(crate::peer::Rebind { port, reply: None }).is_ok(),
            None => false,
        }
    }

    /// Move this engine's listeners to `port` and say whether they got there.
    /// On an error the engine still listens on the port it had.
    pub async fn rebind_listener(&self, port: u16) -> Result<u16, String> {
        let Some(tx) = self.rebind_tx.get() else {
            return Err("the listener is not up: the engine is not on the network".into());
        };
        let (reply, rx) = tokio::sync::oneshot::channel();
        tx.send(crate::peer::Rebind {
            port,
            reply: Some(reply),
        })
        .map_err(|_| "the listener has stopped".to_string())?;
        rx.await
            .map_err(|_| "the listener has stopped".to_string())?
    }

    /// Called by the listener once a new port is bound.
    pub fn set_live_port(&self, port: u16) {
        let was = self
            .live_port
            .swap(port, std::sync::atomic::Ordering::Relaxed);
        // Behind a translating NAT the listen port is not what trackers are
        // told, so moving it changes nothing they hold.
        if self
            .external_port
            .load(std::sync::atomic::Ordering::Relaxed)
            == 0
        {
            self.announced_port_moved(was, port);
        }
    }

    /// Install the announcer's "the announced port moved" entry point. Once.
    pub fn set_port_change_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        let _ = self.port_change_hook.set(hook);
    }

    /// The announced port went from `was` to `now`. Only a move away from a
    /// port trackers were actually given is news: 0 is the listener's first
    /// bind (nothing was announced on it yet), and while the port is pending
    /// nothing was announced at all -- the release does that.
    fn announced_port_moved(&self, was: u16, now: u16) {
        if was == 0 || was == now || self.port_pending() {
            return;
        }
        if let Some(hook) = self.port_change_hook.get() {
            hook();
        }
    }

    /// One more peer from outside opened a connection to this engine.
    pub fn note_inbound_peer(&self) {
        self.inbound_peers
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Peers from outside (not our own addresses) that connected to this
    /// engine since it started: the one proof of reachability nobody can fake.
    pub fn inbound_peers(&self) -> u64 {
        self.inbound_peers
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The port the listener holds: the one a rebind moved it to, or the
    /// configured one when nothing has. What a LAN peer (LSD), the home
    /// router's mapping and a port-conflict check need.
    pub fn listen_port_now(&self, configured: u16) -> u16 {
        match self.live_port.load(std::sync::atomic::Ordering::Relaxed) {
            0 => configured,
            p => p,
        }
    }

    /// The port to announce: the one the outside reaches us on. Behind a
    /// translating NAT that is NOT the port we listen on, and announcing the
    /// listen port there hands every peer a port nobody forwards.
    pub fn announced_port(&self, configured: u16) -> u16 {
        match self
            .external_port
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            0 => self.listen_port_now(configured),
            p => p,
        }
    }

    /// Set (or clear, with 0) the port a translating NAT gives the outside.
    pub fn set_external_port(&self, port: u16) {
        let was = self
            .external_port
            .swap(port, std::sync::atomic::Ordering::Relaxed);
        let live = self.live_port.load(std::sync::atomic::Ordering::Relaxed);
        let announced = |external: u16| if external == 0 { live } else { external };
        self.announced_port_moved(announced(was), announced(port));
    }

    /// Hold (or release) every announce until the listen port is known.
    pub fn set_port_pending(&self, pending: bool) {
        self.port_pending
            .store(pending, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn port_pending(&self) -> bool {
        self.port_pending.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// This engine's dial ceilings.
    pub fn limiter(&self) -> &Arc<crate::tracker::dial_limiter::DialLimiter> {
        &self.limiter
    }

    /// This engine's byte-rate caps.
    pub fn rates(&self) -> &Arc<ratelimit::EngineRates> {
        &self.rates
    }

    /// Pieces in flight on this engine and the bytes they hold.
    pub fn piece_mem(&self) -> &Arc<piece_picker::PieceMem> {
        &self.piece_mem
    }

    /// This engine's PEX / IPv6 policy.
    pub fn policy(&self) -> &Arc<crate::peer::extension::PeerPolicy> {
        &self.policy
    }

    /// This engine's table of sources sending unknown info hashes.
    pub(crate) fn unknown_hashes(&self) -> &crate::peer::UnknownHashLimiter {
        &self.unknown_hashes
    }

    /// Where the encrypted handshakes for unknown torrents are summed up.
    pub(crate) fn unknown_skeys(&self) -> &crate::peer::UnknownSkeyLog {
        &self.unknown_skeys
    }

    /// This engine's magnet resolutions.
    pub fn magnet(&self) -> &Arc<crate::magnet::MagnetJobs> {
        &self.magnet
    }

    /// This engine's webseed working set.
    pub fn webseed(&self) -> &crate::webseed::WebseedState {
        &self.webseed
    }

    /// Attach this engine's LSD session. Called once, after it joined.
    pub fn set_lsd(&self, session: Arc<crate::lsd::LsdSession>) {
        let _ = self.lsd.set(session);
    }

    /// This engine's LSD session; None when LSD is off or could not start.
    pub fn lsd(&self) -> Option<&Arc<crate::lsd::LsdSession>> {
        self.lsd.get()
    }

    /// This engine's DHT node, if it has one.
    pub fn dht(&self) -> Option<&Arc<crate::dht::DhtSession>> {
        self.dht.get()
    }

    /// Track a torrent in this engine's DHT. A no-op when the engine runs
    /// without one, which is the normal state for a hoard.
    pub fn track_in_dht(&self, torrent: Arc<TorrentState>) {
        if let Some(dht) = self.dht.get() {
            dht.track_torrent(torrent);
        }
    }

    fn untrack_in_dht(&self, info_hash: &InfoHash) {
        self.link.dht_swarm.remove(info_hash);
        if let Some(dht) = self.dht.get() {
            dht.untrack_torrent(info_hash);
        }
    }

    pub fn new(data_dir: String, resume_dir: String, disk: Arc<DiskManager>) -> Self {
        std::fs::create_dir_all(&resume_dir).ok();
        let (completed_tx, completed_rx) = tokio::sync::mpsc::unbounded_channel();
        // One policy per engine, shared by its torrents and its magnet jobs.
        let policy: Arc<crate::peer::extension::PeerPolicy> = Default::default();
        let mirror_json = std::env::var("TYPHON_RESUME_JSON")
            .map(|v| v == "1")
            .unwrap_or(false);
        let mut db_issue: Option<StartupIssue> = None;
        let state_db = if std::env::var("TYPHON_STATE_DB")
            .map(|v| v == "0")
            .unwrap_or(false)
        {
            info!("[statedb] disabled by TYPHON_STATE_DB=0, using legacy resume JSON only");
            None
        } else {
            // The database sits beside the resume directory, inside the
            // engine's own config folder: one engine, one file, which is what
            // makes relocating an engine a folder copy.
            let path = std::path::Path::new(&resume_dir)
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."))
                .join("state.db");
            match statedb::StateDb::open(&path) {
                Ok(db) => {
                    info!("[statedb] opened {}", path.display());
                    Some(Arc::new(db))
                }
                Err(e) => {
                    warn!(
                        "[statedb] could not open {}: {} -- falling back to resume JSON",
                        path.display(),
                        e
                    );
                    db_issue = Some(StartupIssue {
                        info_hash: String::new(),
                        kind: "state_db_unavailable",
                        detail: format!(
                            "could not open {}: {}; running on the resume JSON files, which may be \
                             stale or empty",
                            path.display(),
                            e
                        ),
                    });
                    None
                }
            }
        };
        Self {
            torrents: DashMap::new(),
            data_dir,
            resume_dir,
            disk,
            blob_source: std::sync::RwLock::new(None),
            refused_records: std::sync::Mutex::new(std::collections::HashSet::new()),
            startup_issues: std::sync::Mutex::new(match db_issue {
                Some(i) => (1, vec![i]),
                None => (0, Vec::new()),
            }),
            upload_rate: rate::RateTracker::new(),
            download_rate: rate::RateTracker::new(),
            cached_unseeded_peers: std::sync::atomic::AtomicUsize::new(0),
            cached_active_peers: std::sync::atomic::AtomicUsize::new(0),
            cached_torrents_with_peers: std::sync::atomic::AtomicUsize::new(0),
            cached_torrents_uploading: std::sync::atomic::AtomicUsize::new(0),
            active: Default::default(),
            added_session: std::sync::atomic::AtomicU64::new(0),
            link: Arc::new(meta::ManagerLink::default()),
            last_sweep: std::sync::Mutex::new(None),
            #[cfg(test)]
            visited_last_tick: std::sync::atomic::AtomicUsize::new(0),
            tracker_hosts: std::sync::Mutex::new(None),
            #[cfg(test)]
            tracker_walks: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            before_map_insert: std::sync::Mutex::new(None),
            #[cfg(test)]
            during_hot_exit: std::sync::Mutex::new(None),
            active_view: Default::default(),
            cached_status_counts: Default::default(),
            restore_total: std::sync::atomic::AtomicUsize::new(0),
            restore_done: std::sync::atomic::AtomicUsize::new(0),
            cached_total_uploaded: std::sync::atomic::AtomicU64::new(0),
            cached_total_downloaded: std::sync::atomic::AtomicU64::new(0),
            totals_ready: std::sync::atomic::AtomicBool::new(false),
            moved_uploaded: std::sync::atomic::AtomicU64::new(0),
            moved_downloaded: std::sync::atomic::AtomicU64::new(0),
            save_path_counts: std::sync::Mutex::new(std::collections::HashMap::new()),
            arrivals: std::sync::Mutex::new(ArrivalQueue::new(Self::ARRIVALS_CAP)),
            arrivals_armed: std::sync::atomic::AtomicBool::new(false),
            placed: std::sync::Mutex::new(PlacedLog::default()),
            skey_index: DashMap::new(),
            incomplete: DashSet::new(),
            dht: std::sync::OnceLock::new(),
            lsd: std::sync::OnceLock::new(),
            webseed: Default::default(),
            magnet: Arc::new(crate::magnet::MagnetJobs::with_policy(policy.clone())),
            policy,
            unknown_hashes: Default::default(),
            unknown_skeys: Default::default(),
            trusted_proxy_sources: std::sync::OnceLock::new(),
            trusted_proxies: std::sync::OnceLock::new(),
            rebind_tx: std::sync::OnceLock::new(),
            live_port: std::sync::atomic::AtomicU16::new(0),
            external_port: std::sync::atomic::AtomicU16::new(0),
            inbound_peers: std::sync::atomic::AtomicU64::new(0),
            port_pending: std::sync::atomic::AtomicBool::new(false),
            bus: Default::default(),
            completed_tx,
            completed_rx: std::sync::Mutex::new(Some(completed_rx)),
            limiter: Default::default(),
            rates: Default::default(),
            piece_mem: Default::default(),
            mark_writes: Default::default(),
            announce_hook: std::sync::OnceLock::new(),
            added_hook: std::sync::OnceLock::new(),
            port_change_hook: std::sync::OnceLock::new(),
            completion_hook: std::sync::OnceLock::new(),
            state_db,
            #[cfg(test)]
            remove_window_hook: std::sync::Mutex::new(None),
            mirror_json,
        }
    }

    /// Persist one record now, saying whether it is now where the next start will
    /// read it. A caller that answers a user's action must not acknowledge a
    /// change the store did not keep: the JSON fallback below is not read
    /// while the table has rows, so it does not count as kept.
    fn try_persist(&self, ih: &InfoHash, rd: &fastresume::ResumeData) -> Result<(), String> {
        match &self.state_db {
            Some(db) => {
                if let Err(e) = db.put(rd) {
                    // Do not lose the record over a transient database error:
                    // fall back to the JSON file for this one write, which the
                    // next start still knows how to read.
                    warn!(
                        "[statedb] put {} failed: {} -- writing JSON instead",
                        &rd.info_hash[..8.min(rd.info_hash.len())],
                        e
                    );
                    fastresume::save(&self.resume_dir, ih, rd);
                    return Err(format!("the state store did not keep the change: {e}"));
                }
                // Record what is now on disk so the next sweep can tell this
                // torrent apart from one that has since moved. Absent during
                // add_torrent, where the state is not in the map yet -- the
                // first sweep then writes it once and starts tracking.
                if let Some(t) = self.get(ih) {
                    Self::mark_saved(&t, &fingerprint_of(&t));
                }
                if self.mirror_json {
                    fastresume::save(&self.resume_dir, ih, rd);
                }
                Ok(())
            }
            None => fastresume::try_save(&self.resume_dir, ih, rd).map_err(|e| {
                warn!("[resume] {}", e);
                e
            }),
        }
    }

    /// `try_persist` for a torrent the engine holds: the record is BUILT
    /// under the database lock, from memory as it is then, so an edit's
    /// write and a sweep's write of the same torrent are ordered by that
    /// lock and the later one always carries the later memory. Every
    /// immediate edit goes through here (a record built by the caller,
    /// before the lock, is what lost to a sweep's older copy).
    ///
    /// A torrent flagged removed is not written: its row is deleted (or about
    /// to be) and an edit must not bring it back. The flag is read inside the
    /// builder, under the database lock `forget_state` also waits for, so an
    /// edit either wrote before the delete (which then removes it) or sees the
    /// flag. The edit is told `torrent is being removed`, so its caller puts
    /// memory back as for any other refused write.
    fn try_persist_live(&self, ih: &InfoHash) -> Result<(), String> {
        const GONE: &str = "torrent is being removed";
        let t = self.get(ih).ok_or("torrent not found")?;
        // The record is built from the live bitfield, which claims pieces
        // whose bytes may still sit in the page cache. Their files reach the
        // disk first, as in a sweep or a completion, and a file that will not
        // sync stops vouching for its pieces before the record is built. Not
        // under the database lock: an fsync can take a while. A torrent with
        // nothing written since its last sync costs one map lookup.
        if !t.is_removed.load(Ordering::Relaxed) {
            let report = self.disk.sync_torrent(ih);
            self.retract_unsynced(report);
        }
        match &self.state_db {
            Some(db) => {
                let mirror = self.mirror_json;
                let Some((rd, res)) = db.put_with(
                    || {
                        if t.is_removed.load(Ordering::Relaxed) {
                            return None;
                        }
                        let fp = fingerprint_of(&t);
                        Some((Self::build_resume_data(&t), fp))
                    },
                    |rd, fp| {
                        Self::mark_saved(&t, fp);
                        if mirror {
                            fastresume::save(&self.resume_dir, ih, rd);
                        }
                    },
                ) else {
                    return Err(GONE.into());
                };
                res.map_err(|e| {
                    warn!(
                        "[statedb] put {} failed: {} -- writing JSON instead",
                        &rd.info_hash[..8.min(rd.info_hash.len())],
                        e
                    );
                    fastresume::save(&self.resume_dir, ih, &rd);
                    format!("the state store did not keep the change: {e}")
                })
            }
            None => {
                // No lock to order against here: this narrows the window to
                // the gap between the check and the file write.
                if t.is_removed.load(Ordering::Relaxed) {
                    return Err(GONE.into());
                }
                fastresume::try_save(&self.resume_dir, ih, &Self::build_resume_data(&t)).map_err(
                    |e| {
                        warn!("[resume] {}", e);
                        e
                    },
                )
            }
        }
    }

    pub fn get(&self, info_hash: &InfoHash) -> Option<Arc<TorrentState>> {
        self.torrents.get(info_hash).map(|r| r.value().clone())
    }

    pub fn has(&self, info_hash: &InfoHash) -> bool {
        self.torrents.contains_key(info_hash)
    }

    pub fn count(&self) -> usize {
        self.torrents.len()
    }

    /// The disk manager every torrent here writes through. Needed by the
    /// subsystems that complete a piece without owning a peer connection.
    pub fn disk(&self) -> &Arc<DiskManager> {
        &self.disk
    }

    /// First torrent matching `pred`, walked in place. Deliberately not
    /// `all().into_iter().find()`: that clones an Arc for every torrent in
    /// the catalogue before looking at the first one.
    pub fn find_torrent<F>(&self, pred: F) -> Option<Arc<TorrentState>>
    where
        F: Fn(&Arc<TorrentState>) -> bool,
    {
        self.torrents
            .iter()
            .find(|r| pred(r.value()))
            .map(|r| r.value().clone())
    }

    /// Up to `max` torrents matching `pred`, gathered in ONE walk.
    ///
    /// The point is the amortisation: a caller that needs a stream of work
    /// items must not re-walk the whole catalogue per item. Only the info
    /// hashes come back, so nothing is kept alive by the result.
    pub fn collect_torrents<F>(&self, max: usize, pred: F) -> Vec<InfoHash>
    where
        F: Fn(&Arc<TorrentState>) -> bool,
    {
        let mut out = Vec::with_capacity(max.min(1024));
        for r in self.torrents.iter() {
            if out.len() >= max {
                break;
            }
            if pred(r.value()) {
                out.push(*r.key());
            }
        }
        out
    }

    /// Candidates among the torrents that still have something to download.
    ///
    /// The O(incomplete) counterpart to `collect_torrents`: it walks the
    /// `incomplete` index instead of the catalogue, so a 293k-torrent seedbox
    /// pays for the handful that are actually downloading.
    ///
    /// It also prunes as it goes -- an entry whose torrent has finished or
    /// disappeared is dropped here. That is the whole reason the index can be
    /// a superset: no completion site has to remember to clean up, and the
    /// cost of one stale entry is one predicate call, paid once.
    ///
    /// ⚠️ Removals are collected and applied AFTER the iterator is done.
    /// Mutating a DashSet while iterating it deadlocks on the shard lock.
    pub fn collect_incomplete<F>(&self, max: usize, pred: F) -> Vec<InfoHash>
    where
        F: Fn(&Arc<TorrentState>) -> bool,
    {
        let mut out = Vec::new();
        let mut stale: Vec<InfoHash> = Vec::new();
        for entry in self.incomplete.iter() {
            let ih = *entry.key();
            let Some(t) = self.torrents.get(&ih) else {
                stale.push(ih);
                continue;
            };
            // `picker` is None once a torrent seeds, so "no picker" means
            // finished, not "unknown". One whose skipped files are all it
            // lacks is finished too.
            if t.lacks_nothing_wanted() {
                stale.push(ih);
                continue;
            }
            if out.len() < max && pred(t.value()) {
                out.push(ih);
            }
        }
        for ih in stale {
            self.incomplete.remove(&ih);
        }
        out
    }

    /// Number of torrents currently held in the incomplete index.
    /// Exposed so the figure can be watched rather than assumed.
    pub fn incomplete_len(&self) -> usize {
        self.incomplete.len()
    }

    fn counts(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<std::path::PathBuf, usize>> {
        self.save_path_counts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    fn count_save_path(&self, path: &std::path::Path) {
        let mut m = self.counts();
        if let Some(n) = m.get_mut(path) {
            *n += 1;
        } else {
            m.insert(path.to_path_buf(), 1);
        }
    }

    fn uncount_save_path(&self, path: &std::path::Path) {
        let mut m = self.counts();
        if let Some(n) = m.get_mut(path) {
            if *n <= 1 {
                m.remove(path);
            } else {
                *n -= 1;
            }
        }
    }

    /// Put a torrent in the map and in the save path counts; a torrent it
    /// replaces leaves the counts.
    fn insert_counted(&self, ih: InfoHash, state: Arc<TorrentState>) {
        self.note_placed(ih);
        self.note_arrival(ih);
        state.live_trackers.attach(&self.link);
        let path = state.save_path.read().clone();
        self.count_save_path(&path);
        #[cfg(test)]
        if let Some(f) = self
            .before_map_insert
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            f(self);
        }
        if let Some(old) = self.torrents.insert(ih, state) {
            let was = old.save_path.read().clone();
            self.uncount_save_path(&was);
        }
        // After the insert, never before: a tracker count or a sweep running
        // in between would walk the map without this torrent and store that
        // answer as current, wrong until the next periodic recount.
        self.link.tracker_gen.fetch_add(1, Ordering::Release);
        self.link.dirty.store(true, Ordering::Release);
    }

    /// Most arrivals kept between two drains. Past it the oldest are dropped:
    /// whoever drains also walks the whole catalogue slowly, and finds what
    /// the queue lost.
    const ARRIVALS_CAP: usize = 4096;

    /// Start remembering the torrents that arrive from now on. Off until a
    /// reader asks for it: the restore at start inserts a million torrents
    /// through the same door, and a queue of them would be the whole catalogue
    /// asking to be looked at first.
    pub fn arm_arrivals(&self) {
        self.arrivals_armed.store(true, Ordering::Release);
    }

    fn note_placed(&self, ih: InfoHash) {
        self.placed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(ih);
    }

    /// How many placements there have been: a mark for `placed_since`.
    pub fn placements(&self) -> u64 {
        self.placed.lock().unwrap_or_else(|p| p.into_inner()).seq
    }

    /// The torrents put or moved since `mark` (a value `placements` returned),
    /// oldest first, a torrent more than once if it came more than once. None
    /// when the log no longer reaches back to `mark`: the caller then has to
    /// look at every torrent.
    pub fn placed_since(&self, mark: u64) -> Option<Vec<InfoHash>> {
        let g = self.placed.lock().unwrap_or_else(|p| p.into_inner());
        if mark < g.dropped {
            return None;
        }
        let skip = (mark - g.dropped) as usize;
        Some(g.ring.iter().skip(skip).copied().collect())
    }

    fn note_arrival(&self, ih: InfoHash) {
        if !self.arrivals_armed.load(Ordering::Acquire) {
            return;
        }
        self.arrivals
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(ih);
    }

    /// Up to `max` of the torrents added or moved since the last call, oldest
    /// first, forgotten once handed over. For the link scanner, which measures
    /// them ahead of its slow walk.
    pub fn take_arrivals(&self, max: usize) -> Vec<InfoHash> {
        self.arrivals
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take(max)
    }

    /// Whether the queue dropped an arrival since the last call: the reader
    /// then knows it has not been told of every torrent that came, and goes
    /// looking for the ones that were lost.
    pub fn take_arrivals_overflow(&self) -> bool {
        self.arrivals
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take_overflow()
    }

    /// Insert a torrent the caller built, with no resume record, store row or
    /// event: for a benchmark that needs a catalogue of a size nothing could
    /// add one torrent at a time.
    #[doc(hidden)]
    pub fn insert_prebuilt(&self, state: Arc<TorrentState>) {
        self.insert_counted(state.meta.info_hash, state);
    }

    /// The folders at least one torrent is saved in. A few dozen at a million
    /// torrents; read under a lock, no walk.
    pub fn save_paths(&self) -> Vec<std::path::PathBuf> {
        self.counts().keys().cloned().collect()
    }

    /// Up to `n` of the folders at least one torrent is saved in, in no
    /// particular order: a sample, without copying the whole table.
    pub fn some_save_paths(&self, n: usize) -> Vec<std::path::PathBuf> {
        self.counts().keys().take(n).cloned().collect()
    }

    /// The engine's own state folder: where its `state.db` and its resume
    /// folder are.
    pub fn state_dir(&self) -> std::path::PathBuf {
        state_dir_of(&self.resume_dir)
    }

    pub fn all(&self) -> Vec<Arc<TorrentState>> {
        self.torrents.iter().map(|r| r.value().clone()).collect()
    }

    /// How many torrents this engine holds, counted in place. `all().len()`
    /// cloned every entry into a fresh Vec to read one number.
    pub fn len(&self) -> usize {
        self.torrents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.torrents.is_empty()
    }

    /// Visit every torrent in place, with no Vec of Arcs. `f` runs under the map's
    /// shard read lock: keep it to loads, and never touch the disk in it.
    pub fn for_each(&self, mut f: impl FnMut(&TorrentState)) {
        self.torrents.iter().for_each(|r| f(r.value()));
    }

    /// How many torrents match `pred`, counted in place rather than over a copy.
    pub fn count_matching(&self, pred: impl Fn(&TorrentState) -> bool) -> usize {
        self.torrents.iter().filter(|r| pred(r.value())).count()
    }

    /// How many torrents satisfy `pred`, walking the map in place.
    pub fn count_where(&self, pred: impl Fn(&TorrentState) -> bool) -> usize {
        self.torrents.iter().filter(|e| pred(e.value())).count()
    }

    /// Cumulative (uploaded, downloaded) bytes over this engine's torrents, as
    /// of the last `update_rates` tick (every second). Before the first tick the
    /// map is walked once, in place, so the first reader gets the true figure.
    pub fn totals(&self) -> (u64, u64) {
        if self.totals_ready.load(Ordering::Acquire) {
            return (
                self.cached_total_uploaded.load(Ordering::Relaxed),
                self.cached_total_downloaded.load(Ordering::Relaxed),
            );
        }
        let (mut up, mut down) = (0u64, 0u64);
        for entry in self.torrents.iter() {
            up += entry.value().total_uploaded.load(Ordering::Relaxed);
            down += entry.value().total_downloaded.load(Ordering::Relaxed);
        }
        (up, down)
    }

    /// (uploaded, downloaded) bytes this engine has moved since this process
    /// started, as of the last `update_rates` tick plus every removal since.
    /// Download is verified piece bytes, like `total_downloaded`.
    pub fn moved(&self) -> (u64, u64) {
        (
            self.moved_uploaded.load(Ordering::Relaxed),
            self.moved_downloaded.load(Ordering::Relaxed),
        )
    }

    fn credit_moved(&self, (up, down): (u64, u64)) {
        if up > 0 {
            self.moved_uploaded.fetch_add(up, Ordering::Relaxed);
        }
        if down > 0 {
            self.moved_downloaded.fetch_add(down, Ordering::Relaxed);
        }
    }

    /// How many torrents in this catalogue name each tracker host.
    ///
    /// The Trackers tab used to learn its hosts only from announce results, so
    /// a tracker nobody had announced to yet -- a torrent added stopped, which
    /// is exactly when the operator wants to fix the passkey BEFORE the first
    /// announce -- had no row to edit. This is the list as a fact about the
    /// catalogue rather than a history of what already happened.
    ///
    /// Walking the catalogue for it on every request cost ~10% of the CPU at a
    /// million torrents, so the answer is kept for `TRACKER_HOSTS_TTL`. It is
    /// dropped at once when it can be wrong: a torrent added or removed, or
    /// any torrent's tracker list written (`ManagerLink::tracker_gen`). That is what keeps
    /// the stopped-torrent row appearing immediately. Two callers that both
    /// find the cache cold each walk; the answers are the same and neither
    /// waits for the other.
    pub fn tracker_host_counts(&self) -> std::collections::HashMap<String, i64> {
        // Read before the walk: a change landing during it leaves the stored
        // generation behind, so the next call walks again.
        let generation = self.link.tracker_gen.load(Ordering::Acquire);
        if let Some(c) = self
            .tracker_hosts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            if c.generation == generation && c.at.elapsed() < TRACKER_HOSTS_TTL {
                return c.counts.clone();
            }
        }
        let counts = self.walk_tracker_hosts();
        *self.tracker_hosts.lock().unwrap_or_else(|e| e.into_inner()) = Some(TrackerHostsCache {
            at: std::time::Instant::now(),
            generation,
            counts: counts.clone(),
        });
        counts
    }

    /// Iterated in place instead of through `all()`: the answer is a few dozen
    /// hosts, and cloning 300k Arcs to count them is the kind of cost that only
    /// shows up once the catalogue is large.
    fn walk_tracker_hosts(&self) -> std::collections::HashMap<String, i64> {
        #[cfg(test)]
        self.tracker_walks.fetch_add(1, Ordering::Relaxed);
        let mut out: std::collections::HashMap<String, i64> = Default::default();
        // Per torrent, not per URL: the same host across two tiers is one
        // torrent, and counting it twice would make the column disagree with
        // the torrent list for no visible reason.
        let mut seen: Vec<String> = Vec::new();
        for r in self.torrents.iter() {
            seen.clear();
            for url in r.value().live_trackers.read().iter().flatten() {
                let host = crate::rpc::dispatch::tracker_host_of(url);
                if host.is_empty() || seen.iter().any(|h| h == &host) {
                    continue;
                }
                seen.push(host);
            }
            for host in seen.drain(..) {
                *out.entry(host).or_insert(0) += 1;
            }
        }
        out
    }

    /// O(1) MSE SKEY resolution for an inbound handshake.
    pub fn lookup_skey(&self, req2_hash: &[u8; 20]) -> Option<InfoHash> {
        self.skey_index.get(req2_hash).map(|r| *r.value())
    }

    /// Add a torrent from a `.torrent` on disk.
    ///
    /// Ingress only: a caller handing us a file it just received. Everything
    /// already inside Hydranos has its bytes in the store and uses
    /// `add_torrent_bytes` -- three call sites used to read a blob out of the
    /// store, write it to a file, and have it parsed back off disk.
    pub fn add_torrent(
        &self,
        torrent_path: &str,
        save_path: &str,
        stopped: bool,
        seed_mode: bool,
    ) -> Result<(InfoHash, String), String> {
        let bytes =
            std::fs::read(torrent_path).map_err(|e| format!("read {}: {}", torrent_path, e))?;
        self.add_torrent_bytes(&bytes, save_path, stopped, seed_mode)
    }

    /// Add a torrent from metainfo already in hand.
    ///
    /// ⚠️ The caller must have written the blob to the store FIRST. The engine
    /// reads its piece hashes from there, so a torrent added before its row
    /// exists cannot verify anything -- and an add triggers a recheck.
    pub fn add_torrent_bytes(
        &self,
        bytes: &[u8],
        save_path: &str,
        stopped: bool,
        seed_mode: bool,
    ) -> Result<(InfoHash, String), String> {
        self.add_torrent_bytes_renamed(bytes, save_path, stopped, seed_mode, &Default::default())
    }

    /// `add_torrent_bytes` for data that sits under other file names than the
    /// .torrent's (a copy of a torrent whose files were renamed): `renames` are
    /// the source's (`TorrentMeta::renamed_files`), applied before anything
    /// looks at the disk.
    pub fn add_torrent_bytes_renamed(
        &self,
        bytes: &[u8],
        save_path: &str,
        stopped: bool,
        seed_mode: bool,
        renames: &std::collections::BTreeMap<usize, String>,
    ) -> Result<(InfoHash, String), String> {
        self.add_torrent_inner(
            bytes,
            save_path,
            stopped,
            seed_mode,
            renames,
            false,
            false,
            AddDates::default(),
            None,
        )
    }

    /// `add_torrent_bytes` for a torrent that is BORN seed-only: the flag is
    /// on the state and in the persisted record before the torrent is
    /// registered anywhere, so no peer turn can ever see it without the flag,
    /// even when it is added started. `held` as in `add_torrent_bytes_held`.
    ///
    /// ⚠ `seed_mode` is ignored when `seed_only` is set: a seed-only torrent
    /// trusted complete without a check would serve blocks that do not match
    /// the hashes, so it is always verified and holds only proven pieces.
    pub fn add_torrent_bytes_seed_only(
        &self,
        bytes: &[u8],
        save_path: &str,
        stopped: bool,
        seed_mode: bool,
        held: bool,
    ) -> Result<(InfoHash, String), String> {
        self.add_torrent_inner(
            bytes,
            save_path,
            stopped,
            seed_mode,
            &Default::default(),
            held,
            true,
            AddDates::default(),
            None,
        )
    }

    /// `add_torrent_bytes` for a torrent that comes from another client, with
    /// the dates it had there and the file priorities it starts under (empty:
    /// all normal). Skipped files are on the state and in the record before the
    /// torrent is registered, so one is never asked for, even when the torrent
    /// is added started. `held` and `seed_only` as in `add_torrent_bytes_held`
    /// and `add_torrent_bytes_seed_only`.
    ///
    /// ⚠ Not trusted complete while files are skipped: `seed_mode` says every
    /// piece is on disk.
    // Every argument is a distinct input of the one add path; a parameter struct would only move the list.
    #[allow(clippy::too_many_arguments)]
    pub fn add_torrent_bytes_imported(
        &self,
        bytes: &[u8],
        save_path: &str,
        stopped: bool,
        seed_mode: bool,
        held: bool,
        seed_only: bool,
        dates: AddDates,
        file_prio: &[u8],
    ) -> Result<(InfoHash, String), String> {
        let order = (!file_prio.is_empty()).then(|| piece_picker::DownloadOrder {
            file_prio: file_prio.to_vec(),
            ..Default::default()
        });
        let skips = order.as_ref().is_some_and(|o| o.skips_files());
        self.add_torrent_inner(
            bytes,
            save_path,
            stopped,
            seed_mode && !skips,
            &Default::default(),
            held,
            seed_only,
            dates,
            order,
        )
    }

    /// `add_torrent_bytes` for a torrent a job is about to prove: it is held
    /// from the moment it exists, so no reader ever sees it as simply stopped.
    /// The caller takes the hold over with `TorrentState::adopt_proof_hold`,
    /// and must do so (or the torrent stays held).
    pub fn add_torrent_bytes_held(
        &self,
        bytes: &[u8],
        save_path: &str,
        stopped: bool,
        seed_mode: bool,
    ) -> Result<(InfoHash, String), String> {
        self.add_torrent_inner(
            bytes,
            save_path,
            stopped,
            seed_mode,
            &Default::default(),
            true,
            false,
            AddDates::default(),
            None,
        )
    }

    // Every argument is a distinct input of the one add path; a parameter struct would only move the list.
    #[allow(clippy::too_many_arguments)]
    fn add_torrent_inner(
        &self,
        bytes: &[u8],
        save_path: &str,
        stopped: bool,
        seed_mode: bool,
        renames: &std::collections::BTreeMap<usize, String>,
        held: bool,
        seed_only: bool,
        dates: AddDates,
        order: Option<piece_picker::DownloadOrder>,
    ) -> Result<(InfoHash, String), String> {
        // Seed-only never trusts the caller's word for the data: it is checked.
        let seed_mode = seed_mode && !seed_only;
        let meta = metainfo::parse_torrent_bytes(bytes)?;
        metainfo::check_new_torrent(&meta)?;
        metainfo::check_new_info_keys(bytes)?;
        meta.restore_renamed_files(renames);
        let ih = meta.info_hash;
        let name = meta.name.clone();

        if self.torrents.contains_key(&ih) {
            return Err("torrent already added".into());
        }

        // A completion date is only true of data trusted complete here: a
        // torrent that still has to be checked gets its own when it is.
        let state = TorrentState::new_with_times(
            meta,
            save_path.into(),
            seed_mode,
            dates.added,
            dates.completed.filter(|_| seed_mode),
            !seed_mode,
        );
        // Before `adopt` and the insert below: from the first moment anything
        // can see this torrent, it is barred from downloading.
        state.seed_only.store(seed_only, Ordering::SeqCst);
        // So are the files it is not to fetch.
        if let Some(order) = order {
            state.set_download_order(order);
        }
        if held {
            state.start_held();
        }
        self.adopt(&state);

        if stopped {
            state
                .status
                .store(TorrentStatus::Stopped as u8, Ordering::Relaxed);
            state.is_paused.store(true, Ordering::Relaxed);
        } else if !seed_mode {
            // Default-start fresh DL torrents in Downloading so the public
            // API doesn't surface "stopped" between add_torrent and the
            // first start_torrent call. Previously status stayed at 0.
            state
                .status
                .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        }

        // skip_checking vouches for the bytes, not for the path. A save_path
        // one folder off (2026-10-15, a book on a private tracker: a subfolder
        // too many) used to come up "seeding 100%", no error, and announce to
        // the tracker a torrent that could serve nothing. One stat per file says whether the
        // data the caller vouched for is there at all; the hashes stay trusted.
        if seed_mode {
            if let Some(why) = seed_mode_data_absent(&state) {
                state.mark_error(&why);
            }
        }

        // A torrent added from here on presents its own peer id from its very
        // first announce, drawn now so its first record carries it. One that
        // was a magnet keeps the id its metadata was looked for under.
        if let Some(tail) = self.magnet.take_resolved_tail(&ih) {
            state.restore_own_peer_id(&String::from_utf8_lossy(&tail));
        }
        state.draw_own_peer_id();
        // Save resume data
        let rd = fastresume::ResumeData {
            info_hash: hex_encode(&ih),
            save_path: save_path.to_string(),
            seed_mode,
            paused: stopped,
            total_uploaded: 0,
            total_downloaded: 0,
            added_time: state.added_time,
            completed_time: state.completed_time.load(Ordering::Relaxed),
            bitfield: String::new(),
            trackers: state.live_trackers.read().clone(),
            seed_secs: 0,
            up_limit: 0,
            down_limit: 0,
            download_order: state.stored_download_order(),
            file_renames: state.meta.renamed_files(),
            data_lost: String::new(),
            seed_only,
            data_vol: 0,
            // Set by the recheck the caller queues next, if it does.
            recheck_pending: false,
            peer_id_tail: state.own_peer_id_tail(),
            proofs: String::new(),
        };
        // The record first, then the torrent: a store that refuses it refuses
        // the add, with nothing inserted and the error going back to the
        // caller. Only an add pays this: startup reads its records from the
        // store through its own loader and never comes through here.
        self.persist_before_insert(&ih, &rd)?;

        let state_arc = Arc::new(state);
        let total_size = state_arc.meta.total_size;
        let num_pieces = state_arc.meta.num_pieces();
        let private = state_arc.meta.private;
        self.skey_index
            .insert(crate::crypto::mse::sha1_combine(b"req2", &ih), ih);
        // A fresh non-seed_mode torrent has something to fetch until proven
        // otherwise; `collect_incomplete` prunes it once it completes.
        if !state_arc.seed_mode {
            self.incomplete.insert(ih);
        }
        self.insert_counted(ih, state_arc.clone());
        self.added_session.fetch_add(1, Ordering::Relaxed);
        // Track in DHT (no-op for private torrents, see dht::track_torrent).
        self.track_in_dht(state_arc);
        // Push event to subscribers (Go hydra cache). Silent if no subscribers.
        self.bus.publish(crate::rpc::events::Event::TorrentAdded {
            info_hash: hex_encode(&ih),
            name: name.clone(),
            save_path: save_path.to_string(),
            total_size,
            num_pieces,
            private,
            seed_mode,
        });
        Ok((ih, name))
    }

    pub fn remove_torrent(&self, info_hash: &InfoHash, keep_data: bool) -> Result<(), String> {
        let (result, timings) = self.remove_torrent_timed(info_hash, keep_data);
        timings.report(&hex_encode(info_hash));
        result
    }

    /// `remove_torrent`, handing back where the time went instead of logging
    /// it, so a caller with stages of its own (the API's delete) can publish
    /// ONE line per torrent covering both.
    pub fn remove_torrent_timed(
        &self,
        info_hash: &InfoHash,
        keep_data: bool,
    ) -> (Result<(), String>, RemoveTimings) {
        self.remove_torrent_sparing(info_hash, keep_data, &std::collections::HashSet::new())
    }

    /// `remove_torrent_timed`, leaving on disk every file named in `spare`.
    ///
    /// This engine only knows its own torrents. Whether another one -- in
    /// another engine as well -- reads the same file is the caller's to work
    /// out; deleting it anyway left that torrent "seeding" an empty folder.
    pub fn remove_torrent_sparing(
        &self,
        info_hash: &InfoHash,
        keep_data: bool,
        spare: &std::collections::HashSet<std::path::PathBuf>,
    ) -> (Result<(), String>, RemoveTimings) {
        use std::time::Instant;
        let started = Instant::now();
        let mut tm = RemoveTimings::default();
        // First of all: from here on no sweep writes this torrent's row. A
        // sweep builds its records under the database lock and skips a torrent
        // flagged removed, so the row deleted next cannot be put back by one
        // that still finds the torrent in the map. (A sweep that built the
        // row before this flag is deleted just after, as it waits for the
        // same lock.)
        if let Some(t) = self.torrents.get(info_hash) {
            t.is_removed.store(true, Ordering::Relaxed);
        }
        (tm.statedb_wait, tm.statedb_hold, tm.resume_json) = self.forget_state(info_hash);
        #[cfg(test)]
        if let Some(f) = self.remove_window_hook.lock().unwrap().as_ref() {
            f();
        }
        // Flag the TorrentState as removed BEFORE dropping the DashMap entry
        // so in-flight peer tasks (which hold Arc<TorrentState>) can observe
        // the flag on their next loop iteration and exit cleanly. Otherwise
        // they keep servicing peers and write_piece recreates deleted files.
        //
        // When keep_data=false, capture the per-file paths now so we can
        // delete them after dropping the entry. We delete file-by-file (not
        // a recursive blast on the parent dir) so a torrent that happens to
        // share its parent directory with unrelated files cannot collateral-
        // damage them: only files this torrent owns are touched.
        let asked = Instant::now();
        let entry = self.torrents.get(info_hash);
        let got = Instant::now();
        tm.map_wait = got - asked;
        // Files left in place still lose their cached descriptors: the data
        // is about to be moved or handed to another engine, and a descriptor
        // kept on the old path pins the old inode once the move unlinks it.
        let mut kept: Vec<std::path::PathBuf> = Vec::new();
        let mut unverified: Vec<std::path::PathBuf> = Vec::new();
        // The files of `to_delete` the .torrent lists with no length.
        let mut listed_empty: std::collections::HashSet<std::path::PathBuf> =
            std::collections::HashSet::new();
        let to_delete: Option<(Vec<std::path::PathBuf>, LeftFolders)> = if let Some(t) = entry {
            t.is_removed.store(true, Ordering::Relaxed);
            // Its pieces in flight go now, not when the last session
            // holding the TorrentState notices the flag and ends.
            if let Some(p) = t.picker.get() {
                p.lock().unwrap().clear_pending();
            }
            // is_removed is only observed when the get_peers stream next
            // yields, which may be never — cancel the task outright.
            self.untrack_in_dht(info_hash);
            let files = data_files(&t);
            if keep_data {
                kept = files;
                None
            } else {
                // Only a file that carries a piece this torrent verified (or an
                // empty one) is its own to delete: a name in the metainfo is
                // not proof that the file was ever written by this torrent.
                let verified = verified_files(&t);
                let mut owned = Vec::with_capacity(files.len());
                for (i, (f, own)) in files.into_iter().zip(verified).enumerate() {
                    if own {
                        if t.meta.files[i].length == 0 {
                            listed_empty.insert(f.clone());
                        }
                        owned.push(f);
                    } else {
                        unverified.push(f);
                    }
                }
                Some((owned, LeftFolders::of(&t)))
            }
        } else {
            None
        };
        tm.unverified = unverified.len();
        tm.map_hold = got.elapsed();
        let stage = Instant::now();
        self.skey_index
            .remove(&crate::crypto::mse::sha1_combine(b"req2", info_hash));
        self.incomplete.remove(info_hash);
        let removed = self.torrents.remove(info_hash);
        self.link.tracker_gen.fetch_add(1, Ordering::Release);
        self.link.dirty.store(true, Ordering::Release);
        // Out of the hot set with it: the tick would find the hash unknown and
        // drop it anyway, but a set that only the next tick cleans is a set
        // that grows between two ticks of a mass delete.
        self.link.hot.remove(info_hash);
        if let Some((_, t)) = &removed {
            let was = t.save_path.read().clone();
            self.uncount_save_path(&was);
            t.forget_absent_park();
        }
        tm.map_remove = stage.elapsed();
        let result = match removed {
            Some((_, t)) => {
                // Whatever this torrent moved since the last tick is settled
                // here, or it would leave the session with it. A tick walking
                // the map right now may be holding this same state: the
                // counted mark makes whichever of the two gets there second
                // find nothing left to count.
                self.credit_moved(t.take_uncounted());
                Ok(())
            }
            None => Err("torrent not found".to_string()),
        };
        if result.is_ok() {
            let stage = Instant::now();
            self.bus.publish(crate::rpc::events::Event::TorrentRemoved {
                info_hash: hex_encode(info_hash),
            });
            tm.publish = stage.elapsed();
            if let Some((mut files, folders)) = to_delete {
                let before = files.len();
                files.retain(|f| !spare.contains(f));
                tm.spared = before - files.len();
                // Listed as empty, and not empty on the disk: not this
                // torrent's. Looked at here, not above: the disk is not asked
                // anything while the map is held.
                files.retain(|f| {
                    let foreign = listed_empty.contains(f) && holds_bytes(f);
                    if foreign {
                        unverified.push(f.clone());
                    }
                    !foreign
                });
                tm.unverified = unverified.len();
                let stage = Instant::now();
                for f in &files {
                    if let Err(e) = std::fs::remove_file(f) {
                        if e.kind() != std::io::ErrorKind::NotFound {
                            warn!(
                                "remove_torrent: failed to delete file {}: {}",
                                f.display(),
                                e
                            );
                        }
                    }
                }
                tm.unlink = stage.elapsed();
                tm.files = files.len();
                // Drop cached fds for the just-unlinked files so the kernel
                // frees their blocks now (else /race leaks: the fd cache pins
                // deleted inodes until LRU eviction, which ~never happens).
                (tm.evict_wait, tm.evict_hold) = crate::disk::evict_fds_timed(&files);
                let stage = Instant::now();
                folders.remove_empty();
                tm.dirs = stage.elapsed();
            }
            if !unverified.is_empty() {
                info!(
                    hash = %hex_encode(info_hash),
                    kept = unverified.len(),
                    "files kept: this torrent never verified a piece of them"
                );
                crate::disk::evict_fds(&unverified);
            }
            if !kept.is_empty() {
                (tm.evict_wait, tm.evict_hold) = crate::disk::evict_fds_timed(&kept);
            }
        }
        tm.total = started.elapsed();
        (result, tm)
    }

    pub fn start_torrent(self: &Arc<Self>, info_hash: &InfoHash) -> Result<(), String> {
        let r = self.start_torrent_inner(info_hash);
        // After the status moved, so a tick racing it cannot clear the flag
        // and then count the old state.
        if let Some(t) = self.torrents.get(info_hash) {
            t.note_status_changed();
        }
        r
    }

    fn start_torrent_inner(self: &Arc<Self>, info_hash: &InfoHash) -> Result<(), String> {
        let t = self.get(info_hash).ok_or("torrent not found")?;
        let was_paused = t.is_paused.swap(false, Ordering::Relaxed);
        if was_paused {
            // A resume opens a new announce session: the trackers dropped us
            // at the stop, so each one is owed `started`, with counters from
            // zero. A departure not yet delivered is moot -- we are not
            // leaving any more.
            //
            // Unless the announcer never took it: the trackers still hold the
            // session this stop interrupted, which goes on. Starting a new one
            // would drop the bytes moved since the last announce and a
            // `completed` still owed, and say `started` to a tracker that has
            // not heard `stopped`. The announcer takes the event with one
            // swap, this clears the bit with one fetch_and: one of the two
            // sees it, never both.
            let withdrawn = t.pending_announce_event.fetch_and(
                !crate::torrent::meta::ANNOUNCE_EVENT_STOPPED,
                Ordering::Relaxed,
            ) & crate::torrent::meta::ANNOUNCE_EVENT_STOPPED
                != 0;
            if withdrawn && t.has_announce_session() {
                // What is still owed (`completed`) stays raised for the
                // announcer, and it only asks for a pass when something is.
                if t.pending_announce_event.load(Ordering::Relaxed) != 0 {
                    self.announce_soon(info_hash);
                }
            } else {
                t.begin_announce_session();
                self.announce_soon(info_hash);
            }
        }
        // Opens the seeding interval if this start makes it a seed. Folding
        // before the status is read would close an interval that has not
        // begun, which is harmless; after, it opens the right one.
        // Resuming re-arms the DHT stream that stop_torrent cancelled.
        self.track_in_dht(t.clone());
        // A recheck in progress owns the status. Don't let a start (e.g. from the
        // download slot manager filling a slot, or a resume) clobber Checking
        // with Downloading: that flips is_downloading() on and the torrent
        // re-downloads pieces the recheck is about to mark present (the "re-add
        // of already-complete data pulls 100-200 MB" bug). run_recheck sets the
        // final Seeding/Downloading itself when it finishes.
        if t.status.load(Ordering::Relaxed) == TorrentStatus::Checking as u8 {
            t.fold_seed_time(crate::torrent::meta::now_secs());
            return Ok(());
        }
        // A check asked and not over owns the verdict, whatever the status
        // says. A torrent held stopped when its check was asked (an add
        // waiting for the proof of files it shares, `pathclaim`) kept
        // `Stopped` under the queued check, and this start, finding it
        // neither `Checking` nor complete, made it a download: it fetched
        // everything while the check waited for its disk, over pieces that
        // were on disk and the proof had already vouched for. The pause is
        // lifted above; what the torrent becomes is the verdict's to say
        // (`run_check` reads the flag), and a stop in the meantime calls the
        // check off (`cancel_check`) and stays stopped.
        let held = {
            // Decided under the lock a verdict is published under, so it is
            // wholly before the verdict (held here, `Checking` while the
            // check still waits) or wholly after (the status is final, and
            // the start goes on: the torrent is a seed or a download by its
            // verified bitfield, not left `Stopped` with the pause lifted).
            // `rechecking` is let go a moment after the verdict, so it alone
            // cannot say. A check called off since (`rechecking` let go under
            // this lock) must not be left showing a check.
            let _publish = t.check_publish();
            let held = t.rechecking.load(Ordering::SeqCst)
                && !t.check_verdict_in.load(Ordering::SeqCst)
                && !t.files_absent.load(Ordering::Relaxed);
            if held && t.waiting_for_check() {
                t.status
                    .store(TorrentStatus::Checking as u8, Ordering::Relaxed);
            }
            held
        };
        if held {
            t.fold_seed_time(crate::torrent::meta::now_secs());
            return Ok(());
        }
        // Parked because its files were absent (an unmounted disk): a start
        // looks again, and goes on as a plain start if they are all back. At
        // most `volume::PROBE_TIMEOUT` on a disk that does not answer.
        //
        // A lift that outlives the probe ends on the probe's thread, so what
        // `after_lift` owes is not left to this one: the download goes in the
        // queue's index first (a superset, pruned once whole, so a lift that
        // does not happen costs nothing), and the announce goes from there.
        if t.files_absent.load(Ordering::Relaxed) {
            if !t.is_whole() {
                self.incomplete.insert(*info_hash);
            }
            let hook = self.announce_hook.get().cloned();
            let probe_t = t.clone();
            let key = t.save_path.read().clone();
            // A check the park held back runs once it is lifted, from the
            // runtime (the lift may end on the probe's own thread).
            let mgr = Arc::downgrade(self);
            let rt = tokio::runtime::Handle::try_current().ok();
            let _ = volume::probe(key, move || {
                let lifted = probe_t.lift_absent_park();
                if lifted && !probe_t.is_paused.load(Ordering::Relaxed) {
                    if let Some(hook) = hook {
                        hook(probe_t.meta.info_hash);
                    }
                }
                if lifted && probe_t.recheck_owed.load(Ordering::SeqCst) {
                    if let (Some(mgr), Some(rt)) = (mgr.upgrade(), rt) {
                        let _in = rt.enter();
                        mgr.run_owed_checks(&[probe_t.meta.info_hash]);
                    }
                }
                lifted
            });
        }
        // Pieces found missing (`mark_data_lost`) park the torrent until a
        // recheck, whatever status a stop left it in since: a start would make
        // it a download and fetch them again, which only a recheck may decide.
        if t.data_lost.load(Ordering::Relaxed) {
            let _ = t
                .status
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                    (cur != TorrentStatus::Checking as u8).then_some(TorrentStatus::Error as u8)
                });
            return Ok(());
        }
        // Data found missing (`mark_error`) is not undone by a resume: a start
        // would put it back to Seeding and announce it whole. A recheck is
        // what clears it, once the files are where they should be.
        if t.status.load(Ordering::Relaxed) == TorrentStatus::Error as u8
            && t.serving_suspended.load(Ordering::Relaxed)
        {
            return Ok(());
        }
        let target = if t.is_whole() {
            TorrentStatus::Seeding
        } else {
            TorrentStatus::Downloading
        };
        // In one step with the two checks above: a recheck setting Checking
        // between a plain read and a plain write was overwritten, which is
        // the very clobber those checks are there to prevent.
        let suspended = t.serving_suspended.load(Ordering::Relaxed);
        let _ = t
            .status
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                let busy = cur == TorrentStatus::Checking as u8
                    || (cur == TorrentStatus::Error as u8 && suspended);
                (!busy).then_some(target as u8)
            });
        // The status is settled: open the interval if this is now a seed.
        t.fold_seed_time(crate::torrent::meta::now_secs());
        Ok(())
    }

    /// Run the checks a park for absent files held back (`park_if_offline`),
    /// now that their disk is back: those still owed and not under way.
    pub fn run_owed_checks(self: &Arc<Self>, owed: &[InfoHash]) {
        for ih in owed {
            let Some(t) = self.get(ih) else { continue };
            if !t.recheck_owed.load(Ordering::SeqCst) || t.files_absent.load(Ordering::Relaxed) {
                continue;
            }
            if let Err(e) = self.recheck(ih) {
                warn!(
                    "[volume] check of {} left owed: {}",
                    &hex_encode(ih)[..8],
                    e
                );
            }
        }
    }

    /// A park for absent files was just lifted: a download goes back in the
    /// queue, and the trackers hear from it again soon.
    fn after_lift(&self, t: &TorrentState) {
        let ih = t.meta.info_hash;
        if t.status.load(Ordering::Relaxed) == TorrentStatus::Downloading as u8 {
            self.incomplete.insert(ih);
        }
        if !t.is_paused.load(Ordering::Relaxed) {
            self.announce_soon(&ih);
        }
    }

    /// Judge every disk at once instead of every torrent alone, and lift the
    /// parks of the disks that came back.
    ///
    /// Torrents are grouped by the filesystem recorded at their last good
    /// verdict (`data_vol`). Each group costs one probe of one of its paths,
    /// under `volume::PROBE_TIMEOUT`, whatever the number of torrents in it:
    ///
    /// - the path is now on another filesystem, or the disk does not answer:
    ///   the disk is not mounted. At `startup`, every torrent of the group
    ///   that holds pieces is parked as absent with no look at its files,
    ///   before the first announce, and one line is logged for the disk;
    /// - the path is on its filesystem: the parks of the group are lifted,
    ///   each after one `stat` per file says every file is back in full.
    ///
    /// A park whose torrent has no filesystem recorded (saved by an older
    /// build, or on Windows) is grouped by save path, probed by its first
    /// torrent's files, and lifted the same way.
    ///
    /// Outside `startup` only parked torrents are looked at, and nothing at
    /// all is done while none is parked (`meta::ABSENT_PARKED`): a library
    /// whose disks are mounted pays one atomic load per pass. Touches the
    /// disk: never on the async runtime.
    pub fn check_volumes(&self, startup: bool) -> VolumeCheck {
        use std::collections::HashMap;
        let mut out = VolumeCheck::default();
        if !startup && meta::ABSENT_PARKED.load(Ordering::Relaxed) == 0 {
            return out;
        }
        #[derive(PartialEq, Eq, Hash)]
        enum Key {
            Vol(u64),
            Folder(std::path::PathBuf),
        }
        let mut groups: HashMap<Key, Vec<Arc<TorrentState>>> = HashMap::new();
        for r in self.torrents.iter() {
            let t = r.value();
            if t.status.load(Ordering::Relaxed) == TorrentStatus::Checking as u8 {
                continue;
            }
            let absent = t.files_absent.load(Ordering::Relaxed);
            let vol = t.data_vol.load(Ordering::Relaxed);
            let key = if vol != 0 && (absent || startup) {
                Key::Vol(vol)
            } else if absent {
                Key::Folder(t.save_path.read().clone())
            } else {
                continue;
            };
            groups.entry(key).or_default().push(t.clone());
        }
        for (key, members) in groups {
            let first = &members[0];
            let save = first.save_path.read().clone();
            // Up to three torrents of the group stand for it. Its disk is
            // there when the first file of one of them is (whatever the
            // filesystem id says: an NFS remount gets a new one), or when the
            // path of one of them is on the recorded filesystem (files
            // deleted from a disk that is mounted: the lift judges them).
            let samples: Vec<std::path::PathBuf> =
                members.iter().take(3).map(|t| first_file_path(t)).collect();
            let want = match key {
                Key::Vol(v) => Some(v),
                Key::Folder(_) => None,
            };
            let probe_key = samples[0].clone();
            let here = volume::probe(probe_key, move || {
                samples.iter().any(|p| p.exists())
                    || want.is_some_and(|v| samples.iter().any(|p| volume::volume_id(p) == Some(v)))
            })
            .unwrap_or(false);
            if here {
                let mut lifted = 0;
                for t in members
                    .iter()
                    .filter(|t| t.files_absent.load(Ordering::Relaxed))
                {
                    if t.lift_absent_park() {
                        self.after_lift(t);
                        lifted += 1;
                        if t.recheck_owed.load(Ordering::SeqCst) {
                            out.owed.push(t.meta.info_hash);
                        }
                    }
                }
                if lifted > 0 {
                    info!(
                        "[volume] the disk of {} is back: {} torrent(s) no longer parked",
                        save.display(),
                        lifted
                    );
                }
                out.lifted += lifted;
                continue;
            }
            if !startup {
                continue;
            }
            let mut parked = 0;
            for t in &members {
                let holds = t
                    .picker
                    .get()
                    .is_none_or(|p| p.lock().unwrap().num_have() > 0);
                if !holds || t.files_absent.load(Ordering::Relaxed) {
                    continue;
                }
                t.park_absent(&format!(
                    "the disk holding {} is not mounted (or does not answer). The torrent comes \
                     back by itself once it is, or recheck this torrent",
                    save.display()
                ));
                parked += 1;
            }
            if parked > 0 {
                warn!(
                    "[volume] the disk of {} is not mounted (or does not answer): {} torrent(s) \
                     parked, their pieces kept",
                    save.display(),
                    parked
                );
            }
            out.parked += parked;
        }
        out
    }

    /// Put back a stop decided before this process started.
    ///
    /// ⚠️ Not `stop_torrent`, whose BEP 3 departure is right for a stop someone
    /// makes NOW and wrong here: the trackers were told when the torrent was
    /// stopped, or never heard of it at all -- a tracker that refuses our
    /// client, for one. Sending `stopped` again on every boot put this client
    /// in front of such a tracker once per torrent per restart.
    ///
    /// The departure is still owed if this process has already announced the
    /// torrent (the stagger start can get there first): that announce said
    /// "started", and the tracker has to hear the opposite.
    pub fn restore_stopped(&self, info_hash: &InfoHash) -> Result<(), String> {
        let t = self.get(info_hash).ok_or("torrent not found")?;
        let announced = t.last_announce_at.load(Ordering::Relaxed) > 0;
        self.stop_torrent(info_hash)?;
        if !announced {
            t.pending_announce_event.fetch_and(
                !crate::torrent::meta::ANNOUNCE_EVENT_STOPPED,
                Ordering::Relaxed,
            );
        }
        Ok(())
    }

    pub fn stop_torrent(&self, info_hash: &InfoHash) -> Result<(), String> {
        let r = self.stop_torrent_inner(info_hash);
        if let Some(t) = self.torrents.get(info_hash) {
            t.note_status_changed();
        }
        r
    }

    fn stop_torrent_inner(&self, info_hash: &InfoHash) -> Result<(), String> {
        let t = self.get(info_hash).ok_or("torrent not found")?;
        {
            // Not in the middle of a recheck's verdict: it either reads the
            // pause flag set below, or has finished writing its status.
            let _publish = t.check_publish();
            // Closed BEFORE the pause flag goes up, so the interval that just
            // ended is credited. After it, fold_seed_time would see a paused
            // torrent and drop the open interval on the floor.
            t.fold_seed_time(crate::torrent::meta::now_secs());
            t.is_paused.store(true, Ordering::Relaxed);
            t.status
                .store(TorrentStatus::Stopped as u8, Ordering::Relaxed);
        }
        // BEP 3: tell the trackers we are leaving. Without it a stop is silent
        // and every tracker keeps us in the swarm until the entry goes stale,
        // handing our address to leechers we will not answer.
        // `fetch_or`: a `completed` still owed must survive the stop -- the
        // snatch happened, and the tracker hears both.
        t.pending_announce_event.fetch_or(
            crate::torrent::meta::ANNOUNCE_EVENT_STOPPED,
            Ordering::Relaxed,
        );
        // A stopped torrent must not keep a get_peers recursion alive: the
        // stream loop only checks is_removed, which a stop does not set.
        self.untrack_in_dht(info_hash);
        self.announce_soon(info_hash);
        Ok(())
    }

    /// The stop an operator asks for (UI, API, qBittorrent shim): a check of
    /// the torrent is called off (`cancel_check`), then it stops. Automatic
    /// stops (queues, share limits, rules) call `stop_torrent` alone.
    pub fn stop_torrent_by_user(self: &Arc<Self>, info_hash: &InfoHash) -> Result<(), String> {
        self.cancel_check(info_hash);
        self.stop_torrent(info_hash)
    }

    /// Call off a recheck or a proof of this torrent, queued or under way.
    ///
    /// For a stop the USER asks for. A torrent stopped while it waited for
    /// its disk stayed under Checking, offered Start, and was checked later
    /// anyway: the stop did nothing visible. Now the check leaves at once if
    /// it is still waiting, or at its next piece if it is reading, publishes
    /// no verdict (what the torrent held before stays), and a proof starts
    /// nothing. The torrent reads as what the stop made it. Not called by the
    /// queue managers' own stops, nor by the share-limit worker's or a rule's,
    /// which must not undo a check the user asked.
    ///
    /// A check that has read everything and is writing its verdict finishes
    /// it first (`check_publish`): the stop then finds a finished check, and
    /// `stop_torrent` after it sets the state over that verdict.
    ///
    /// The check called off is no longer owed: its `recheck_pending` mark is
    /// cleared and written, so the next start does not run again by itself a
    /// check the user stopped. Written after the lock is let go and off the
    /// runtime (`queue_mark_write`): a stop never waits on the database.
    pub fn cancel_check(self: &Arc<Self>, info_hash: &InfoHash) {
        let Some(t) = self.get(info_hash) else {
            return;
        };
        let owed = {
            let _publish = t.check_publish();
            t.check_gen.fetch_add(1, Ordering::SeqCst);
            // The counter goes first, as at the end of a check.
            t.end_recheck_progress();
            t.rechecking.store(false, Ordering::SeqCst);
            t.recheck_owed.swap(false, Ordering::Relaxed)
        };
        if owed {
            self.queue_mark_write(*info_hash);
        }
    }

    /// Write the record of `ih` because its `recheck_pending` mark moved.
    ///
    /// Not on the calling task: a bulk verify of a large catalogue asks one
    /// check per torrent, back to back, and a synchronous upsert for each
    /// held the runtime that long. The hashes are queued, and one blocking
    /// writer drains the queue a batch at a time, each record built from
    /// memory under the database lock as a sweep does, so a write queued
    /// before a later edit cannot overwrite it. With no runtime (a start
    /// before one exists, some tests) the write is made here.
    fn queue_mark_write(self: &Arc<Self>, ih: InfoHash) {
        if tokio::runtime::Handle::try_current().is_err() {
            let _ = self.try_persist_live(&ih);
            return;
        }
        {
            let mut q = self.mark_writes.lock().unwrap();
            q.0.push(ih);
            if q.1 {
                return;
            }
            q.1 = true;
        }
        let mgr = self.clone();
        tokio::task::spawn_blocking(move || mgr.drain_mark_writes());
    }

    /// The writer of `queue_mark_write`: batches until the queue is empty.
    fn drain_mark_writes(&self) {
        loop {
            let batch = {
                let mut q = self.mark_writes.lock().unwrap();
                if q.0.is_empty() {
                    q.1 = false;
                    return;
                }
                std::mem::take(&mut q.0)
            };
            self.write_now(batch);
        }
    }

    /// Write these torrents' records now, from memory as it is, skipping the
    /// ones gone or already saved as they are.
    fn write_now(&self, mut hashes: Vec<InfoHash>) {
        hashes.sort_unstable();
        hashes.dedup();
        let Some(db) = &self.state_db else {
            for ih in &hashes {
                let _ = self.try_persist_live(ih);
            }
            return;
        };
        let mirror = self.mirror_json;
        let res = db.put_batch_with(
            &hashes,
            |ih| self.build_if_unsaved(ih),
            |ih, rd, (t, fp)| {
                Self::mark_saved(t, fp);
                if mirror {
                    fastresume::save(&self.resume_dir, ih, rd);
                }
            },
        );
        if let Err((at, e)) = res {
            warn!(
                "[statedb] recheck mark commit failed: {} -- writing {} JSON records instead",
                e,
                hashes.len() - at
            );
            self.save_json_fallback(&hashes[at..]);
        }
    }

    /// Suspend/resume disk serving for one torrent without pausing it: the
    /// torrent keeps its peer connections and keeps announcing (seedtime
    /// preserved), but serves no Piece Requests so it does zero disk I/O.
    /// Used by the per-disk seed-slot manager for HDD anti-thrash.
    pub fn set_serving_suspended(
        &self,
        info_hash: &InfoHash,
        suspended: bool,
    ) -> Result<(), String> {
        let t = self.get(info_hash).ok_or("torrent not found")?;
        t.serving_suspended.store(suspended, Ordering::Relaxed);
        Ok(())
    }

    /// Read every durable record, from whichever backend holds them.
    ///
    /// An installation upgrading into the state database has a full `resume/`
    /// directory and an empty table; that case imports the directory once and
    /// carries on from the table. The JSON files are left on disk, so dropping
    /// back to an older build is just running it. Once the table has rows it
    /// is the only thing consulted -- a half-stale directory must never be
    /// allowed to resurrect torrents that were deleted since.
    fn load_state_records(&self) -> Vec<fastresume::ResumeData> {
        let db = match &self.state_db {
            Some(db) => db,
            None => {
                let (records, unreadable) = fastresume::load_all_reporting(&self.resume_dir);
                self.refuse_unreadable_files(&unreadable);
                return records;
            }
        };
        // Only a table KNOWN to be empty is a first start. One that cannot
        // be counted is a database in trouble, and importing a stale
        // directory over it is the resurrection the paragraph above forbids.
        match db.try_count() {
            Ok(0) => {
                let (imported, unreadable) = db.import_legacy(&self.resume_dir);
                self.refuse_unreadable_files(&unreadable);
                if imported > 0 {
                    info!(
                        "[statedb] first start on SQLite state: {} records carried over",
                        imported
                    );
                }
            }
            Ok(_) => {}
            Err(e) => warn!(
                "[statedb] cannot count the records ({}); not importing resume/",
                e
            ),
        }
        let (records, unreadable) = db.load_all_reporting();
        // A row that cannot be read is refused, not forgotten: refused records
        // keep their row in the store, which holds the metainfo to repair from.
        if !unreadable.is_empty() {
            if let Ok(mut refused) = self.refused_records.lock() {
                refused.extend(unreadable.iter().map(|h| h.to_lowercase()));
            }
            for h in &unreadable {
                self.note_startup_issue(
                    h,
                    "state_row_unreadable",
                    "the stored row could not be read (damaged, or its bitfield no longer matches \
                     its checksum); it is kept in the store and the torrent is not loaded"
                        .into(),
                );
            }
        }
        records
    }

    /// Resume files that could not be read are refused, as damaged state rows
    /// are: listed among the startup issues, and kept out of any reconcile
    /// that would take their absence for a removal.
    fn refuse_unreadable_files(&self, unreadable: &[String]) {
        if unreadable.is_empty() {
            return;
        }
        if let Ok(mut refused) = self.refused_records.lock() {
            refused.extend(unreadable.iter().cloned());
        }
        for h in unreadable {
            self.note_startup_issue(
                h,
                "resume_unreadable",
                "the resume file could not be read (damaged or truncated); the torrent is not loaded \
                 and the file is left where it is"
                    .into(),
            );
        }
    }

    /// Point the manager at the store's metainfo blobs. Set once at startup,
    /// before any resume runs.
    // A one-off shape; naming it would add an alias that nothing else uses.
    #[allow(clippy::type_complexity)]
    pub fn set_blob_source(&self, source: Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>) {
        if let Ok(mut slot) = self.blob_source.write() {
            *slot = Some(source);
        }
    }

    /// Has a store been wired as the metainfo source? Without one, every piece
    /// downloaded is refused for want of its hash.
    pub fn has_blob_source(&self) -> bool {
        self.blob_source
            .read()
            .map(|s| s.is_some())
            .unwrap_or(false)
    }

    /// The metainfo of one resume record. The store, and nothing else.
    ///
    /// Keyed by the record's own info-hash, so what comes back IS the right
    /// torrent by construction -- the key IS the identity, and there is nothing
    /// to disagree with.
    ///
    /// There is deliberately no fallback to a file. uploads/ held a second copy
    /// of these same bytes and every runtime path read THAT one, so a torrent
    /// whose file had gone missing kept asking peers for pieces it could never
    /// verify -- 19 475 refused pieces in half an hour, measured in production
    /// on 2026-09-13. A second source that can disagree with the first is not a
    /// safety net, it is the bug. An install upgrading from before the store
    /// gets its blobs imported once at boot; see `import_missing_blobs`.
    fn metainfo_for(&self, rd: &fastresume::ResumeData) -> Result<meta::TorrentMeta, String> {
        if rd.info_hash.is_empty() {
            return Err("resume record has no info-hash".into());
        }
        let source = self
            .blob_source
            .read()
            .ok()
            .and_then(|s| s.clone())
            .ok_or("no store to read the metainfo from")?;
        let bytes = source(&rd.info_hash).ok_or("no metainfo in the store")?;
        metainfo::parse_torrent_bytes(&bytes)
    }

    /// Hand a freshly built torrent everything its engine owns, including where
    /// its metainfo comes from.
    ///
    /// One place, so a new construction site cannot forget the blob source and
    /// produce a torrent that silently cannot verify a single piece.
    fn adopt(&self, state: &meta::TorrentState) {
        let _ = state.policy.set(self.policy.clone());
        let _ = state.limiter.set(self.limiter.clone());
        let _ = state.rates.set(self.rates.clone());
        let _ = state.completed_tx.set(self.completed_tx.clone());
        let _ = state.piece_mem.set(self.piece_mem.clone());
        if let Some(p) = state.picker.get() {
            p.lock().unwrap().attach_mem(self.piece_mem.clone());
        }
        if let Some(src) = self.blob_source.read().ok().and_then(|s| s.clone()) {
            let _ = state.blob_source.set(src);
        }
    }

    /// Import into the store every metainfo that exists only as a file.
    ///
    /// The one and only place a `.torrent` under uploads/ is still read, and it
    /// runs once, before resume, on an install coming from a version where the
    /// file was the authority. After it, the store holds every torrent this
    /// engine knows about and nothing reads uploads/ ever again.
    ///
    /// Driven by the RESUME RECORDS, never by scanning the directory: uploads/
    /// also holds hundreds of thousands of files belonging to no torrent (the
    /// 2026-09-11 double-storage mess left 430 831 of them in production), and
    /// importing those would resurrect junk nobody asked for.
    ///
    /// A file is imported only if it IS the torrent the record is keyed by --
    /// same check as `record_matches_file`, for the same reason: before the V4
    /// the file was named after whatever the uploading client called it, so one
    /// path could hold a completely different torrent.
    ///
    /// Returns (imported, unrecoverable).
    // A one-off shape; naming it would add an alias that nothing else uses.
    #[allow(clippy::type_complexity)]
    pub fn import_missing_blobs(
        &self,
        uploads_dir: &std::path::Path,
        sink: &dyn Fn(&str, &[u8]) -> Result<(), String>,
    ) -> (usize, usize) {
        let (Some(db), Some(source)) = (
            self.state_db.as_ref(),
            self.blob_source.read().ok().and_then(|s| s.clone()),
        ) else {
            return (0, 0);
        };
        let (mut imported, mut lost) = (0usize, 0usize);
        for rd in db.load_all() {
            if rd.info_hash.is_empty() || source(&rd.info_hash).is_some() {
                continue;
            }
            let path = uploads_dir.join(format!("{}.torrent", rd.info_hash));
            let Ok(bytes) = std::fs::read(&path) else {
                lost += 1;
                continue;
            };
            match metainfo::parse_torrent_bytes(&bytes) {
                Ok(m) if hex_encode(&m.info_hash) == rd.info_hash => {
                    match sink(&rd.info_hash, &bytes) {
                        Ok(()) => imported += 1,
                        Err(e) => {
                            warn!("[migrate] {}: {}", &rd.info_hash[..8], e);
                            lost += 1;
                        }
                    }
                }
                _ => lost += 1,
            }
        }
        (imported, lost)
    }

    fn note_startup_issue(&self, info_hash: &str, kind: &'static str, detail: String) {
        if let Ok(mut g) = self.startup_issues.lock() {
            g.0 += 1;
            // `resume_skipped` is the bulk kind (a state row whose metainfo is
            // absent: thousands after removals that left their row). It may
            // use the list only up to the cap; every other kind -- a refused
            // or unreadable record, a database in trouble -- is a torrent
            // that exists and does not load, and keeps its own room.
            let listed = if kind == "resume_skipped" {
                g.1.iter().filter(|i| i.kind == "resume_skipped").count()
            } else {
                g.1.iter().filter(|i| i.kind != "resume_skipped").count()
            };
            if listed < MAX_STARTUP_ISSUES {
                g.1.push(StartupIssue {
                    info_hash: info_hash.to_string(),
                    kind,
                    detail,
                });
            }
        }
    }

    /// What startup could not restore: (how many, the first
    /// `MAX_STARTUP_ISSUES`). Empty on a healthy library.
    pub fn startup_issues(&self) -> (usize, Vec<StartupIssue>) {
        self.startup_issues
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// The records this engine refused at startup. Empty on a healthy library.
    pub fn refused_records(&self) -> std::collections::HashSet<String> {
        self.refused_records
            .lock()
            .map(|r| r.clone())
            .unwrap_or_default()
    }

    pub fn load_resume_data(self: &Arc<Self>) -> usize {
        // Timed in two parts on purpose. Reading the resume records is a few
        // dozen MB of small JSON; re-parsing every .torrent that each record
        // points at is orders of magnitude more bytes, because that is where
        // the piece hashes live. Without the split, a slow startup gets blamed
        // on whichever half is easier to imagine.
        let t_start = std::time::Instant::now();
        let resumes = self.load_state_records();
        let records = resumes.len();
        self.restore_total.store(records, Ordering::Relaxed);
        self.restore_done.store(0, Ordering::Relaxed);
        let t_records = t_start.elapsed();
        let mut loaded = 0;
        // Torrents whose saved bitfield could not be used: the disk is asked.
        let mut to_recheck: Vec<InfoHash> = Vec::new();
        let mut mismatched = 0usize;
        let mut parse_time = std::time::Duration::ZERO;
        let mut parse_bytes: u64 = 0;
        // What had no readable metainfo, asked once more after all the others:
        // a store in trouble for a moment must not cost a torrent.
        let mut unread: Vec<fastresume::ResumeData> = Vec::new();
        let mut resumes = resumes.into_iter();
        let mut second_pass = false;
        loop {
            let Some(rd) = resumes.next() else {
                if second_pass || unread.is_empty() {
                    break;
                }
                second_pass = true;
                resumes = std::mem::take(&mut unread).into_iter();
                continue;
            };
            // Counted as gone through, whether it loads or is skipped: the
            // startup screen shows how far the pass is, not how many loaded.
            if !second_pass {
                self.restore_done.fetch_add(1, Ordering::Relaxed);
            }
            let t_parse = std::time::Instant::now();
            let parsed = self.metainfo_for(&rd);
            parse_time += t_parse.elapsed();
            parse_bytes += self
                .blob_source
                .read()
                .ok()
                .and_then(|s| s.clone())
                .and_then(|src| src(&rd.info_hash))
                .map(|b| b.len() as u64)
                .unwrap_or(0);
            let meta = match parsed {
                Ok(m) => m,
                Err(_) if !second_pass => {
                    unread.push(rd);
                    continue;
                }
                Err(e) => {
                    // Not loaded is not removed: the store reconcile drops the
                    // rows of torrents the engine does not hold, and the row
                    // may be the last copy of this metainfo.
                    if let Ok(mut refused) = self.refused_records.lock() {
                        refused.insert(rd.info_hash.to_lowercase());
                    }
                    warn!(
                        "[resume] skip {}: {}",
                        &rd.info_hash[..8.min(rd.info_hash.len())],
                        e
                    );
                    self.note_startup_issue(
                        &rd.info_hash,
                        "resume_skipped",
                        format!("not loaded: {e}"),
                    );
                    continue;
                }
            };
            let ih = meta.info_hash;

            // The record's key and the file it points at must be the SAME
            // torrent. Nothing used to check, and the file won: a record keyed
            // A whose path parsed to B restored B, under a hash no database had
            // ever heard of.
            //
            // That is not hypothetical. Until the V4 the uploaded .torrent was
            // stored under the FILE NAME the client sent, so a batch ingester
            // posting every torrent as `t.torrent` overwrote the same file
            // 2789 times; every record pointing there now parses to whichever
            // torrent wrote last. Measured on the production library: 995
            // shared paths across 5648 records.
            //
            // Restoring B here is worse than restoring nothing. B is absent
            // from both databases, so it cannot be deleted (every write route
            // resolves through the store first), cannot be shown (the detail
            // panel 404s while the list shows the row), and comes back at the
            // next start -- while it announces and seeds a payload that may
            // have been erased. A torrent nobody can reach is worse than a
            // torrent that is gone.
            //
            // An empty key is a record from before the field existed: nothing
            // to disagree with, so it is trusted as before.
            // Now that the metainfo comes from the store keyed by this very
            // hash, the two can only disagree if the store itself filed a blob
            // under the wrong key. Kept as the integrity check it has become:
            // cheap, and the one thing that would catch a corrupted row.
            if !record_matches_file(&rd.info_hash, &ih) {
                warn!(
                    "[resume] skip {}: the stored metainfo is {} instead -- the store key and the blob disagree",
                    &rd.info_hash[..8.min(rd.info_hash.len())],
                    &hex_encode(&ih)[..8],
                );
                mismatched += 1;
                self.note_startup_issue(
                    &rd.info_hash,
                    "resume_refused",
                    format!(
                        "not loaded: the stored metainfo is {} instead -- the store key and the blob disagree",
                        hex_encode(&ih)
                    ),
                );
                if let Ok(mut refused) = self.refused_records.lock() {
                    refused.insert(rd.info_hash.to_lowercase());
                }
                continue;
            }

            if self.torrents.contains_key(&ih) {
                continue;
            }
            // Use new_with_times so added_time / completed_time persist across
            // reboots. Plain new() falls back to SystemTime::now(), which wipes
            // the fastresume history on every restart.
            let saved_trackers = rd.trackers.clone();
            // Files renamed since the .torrent was added: the data sits under
            // those names, and everything below reads the paths from `meta`.
            meta.restore_renamed_files(&rd.file_renames);
            // Decode the bitfield here, before the meta is moved: a torrent that
            // is already complete gets no picker at all, instead of allocating
            // one, importing into it, being promoted to Seeding, and carrying it
            // for the life of the process.
            let resume_bits = hex_decode_bytes(&rd.bitfield);
            // A bitfield that is there and cannot be used -- not hex, or set
            // aside by the store because its checksum no longer matched --
            // is not "nothing downloaded". The torrent loads, and the disk
            // says what it holds (queued below). A seed_mode record never had
            // a bitfield to rely on.
            let bitfield_unusable =
                !rd.bitfield.is_empty() && resume_bits.is_empty() && !rd.seed_mode;
            if bitfield_unusable {
                self.note_startup_issue(
                    &rd.info_hash,
                    "bitfield_discarded",
                    "the saved bitfield could not be used (not valid, or it no longer matched its \
                     checksum); the torrent is loaded and rechecked against the disk"
                        .into(),
                );
                to_recheck.push(ih);
            } else if rd.recheck_pending {
                // A check asked before the restart that never gave its
                // verdict: the bitfield is what was known BEFORE it (for an
                // add over data already on disk, nothing), so it is run now.
                // Only these records: the mark is cleared by the verdict, so
                // a start does not check the catalogue.
                to_recheck.push(ih);
            }
            let already_complete = bitfield_is_complete(&resume_bits, meta.num_pieces());
            let state = TorrentState::new_with_times(
                meta,
                rd.save_path.into(),
                rd.seed_mode,
                Some(rd.added_time),
                Some(rd.completed_time),
                !rd.seed_mode && !already_complete,
            );
            self.adopt(&state);
            // The resume record wins over the .torrent: an edited list lives
            // here, and the file on disk may be the original one. Empty means
            // the torrent predates tracker editing, so the parsed list stands.
            if !saved_trackers.is_empty() {
                *state.live_trackers.write() = saved_trackers;
            }
            // Restored BEFORE the status is derived below: the fold that the
            // first sweep performs must find the carried-over total, not zero.
            state.seed_secs.store(rd.seed_secs, Ordering::Relaxed);
            // Memory says what the record says until the check runs (queued
            // below): a start with no runtime to run it must not let the
            // first sweep write the mark away.
            state
                .recheck_owed
                .store(rd.recheck_pending, Ordering::Relaxed);
            // Its own peer id, the same as before the restart. A record from
            // before per-torrent ids has none: nothing is drawn here (no
            // million rows dirtied at once); `peer_id_or` draws it at the
            // torrent's first announce (the restart's `started`) or handshake.
            state.restore_own_peer_id(&rd.peer_id_tail);
            state.proofs.restore(&state.meta, &rd.proofs);
            // Its own rate caps, if it had any. Nothing is allocated for the
            // (nearly all) torrents that have none.
            state.set_rate_limits(Some(rd.up_limit), Some(rd.down_limit));
            // Its download order, same terms: the default allocates nothing.
            if let Some(o) = &rd.download_order {
                state.set_download_order(o.clone());
            }
            // Before any status is derived or a peer is met: a seed-only
            // torrent must never get as far as asking for a piece.
            state.seed_only.store(rd.seed_only, Ordering::Relaxed);
            // History, not this session's traffic: the counted mark moves too.
            state.restore_lifetime(rd.total_uploaded, rd.total_downloaded);
            // The lifetime totals are ours; what a tracker is told starts
            // from zero with the session this boot opens.
            state.begin_announce_session();
            // Restore verified-pieces bitfield FIRST so we don't re-DL 6+ GB
            // on every restart AND so an already-complete torrent is
            // recognised as a seed below. Pre-bitfield resume files have an
            // empty string here (serde default) — old behaviour preserved.
            if !resume_bits.is_empty() {
                if let Some(picker) = state.picker.get() {
                    picker.lock().unwrap().import_bitfield(&resume_bits);
                }
            }
            // Derive initial status from completion (same rule as
            // start_torrent) instead of hardcoding Downloading. Hardcoding
            // made every already-complete torrent load as Downloading then get
            // promoted Downloading->Seeding by a later runtime pass — a full
            // re-processing of the whole hoard on every restart (costly at tens
            // of thousands of torrents) plus a brief non-seeding window.
            if rd.paused {
                state.is_paused.store(true, Ordering::Relaxed);
                state
                    .status
                    .store(TorrentStatus::Stopped as u8, Ordering::Relaxed);
            } else if rd.seed_mode
                || state.picker.get().is_none()
                || state.picker.get().unwrap().lock().unwrap().is_complete()
            {
                state
                    .status
                    .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
                state.release_have_tx();
            } else {
                state
                    .status
                    .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
            }
            // Parked for lost data by the run before: it stays parked, and is
            // neither offered as a seed nor queued as a download below.
            state.data_vol.store(rd.data_vol, Ordering::Relaxed);
            state.restore_data_lost(&rd.data_lost);
            self.skey_index
                .insert(crate::crypto::mse::sha1_combine(b"req2", &ih), ih);
            // The status was just decided above from the resume record, so
            // trust it rather than re-deriving the answer.
            if state.status.load(Ordering::Relaxed) == TorrentStatus::Downloading as u8 {
                self.incomplete.insert(ih);
            }
            let state = Arc::new(state);
            // Seed the sweep's baseline from what was just read back, so the
            // first sweep after a start writes only what has moved since --
            // otherwise every start would rewrite the whole table once.
            Self::mark_saved(&state, &fingerprint_of(&state));
            self.insert_counted(ih, state);
            loaded += 1;
        }
        info!(
            "[resume] startup: {} records read in {:.2}s, {} .torrent re-parsed in {:.2}s ({:.1} MiB), {} loaded, total {:.2}s",
            records,
            t_records.as_secs_f64(),
            records,
            parse_time.as_secs_f64(),
            parse_bytes as f64 / 1048576.0,
            loaded,
            t_start.elapsed().as_secs_f64(),
        );
        // Said separately and only when it happens: a silent count inside the
        // line above is a number nobody reads. Each of these is a record whose
        // .torrent was overwritten by another torrent -- the file is the wrong
        // one, and no restart will fix it without repairing the record.
        if mismatched > 0 {
            warn!(
                "[resume] {} records point at a .torrent that is a DIFFERENT torrent and were skipped; \
                 their entries need repairing from the store",
                mismatched,
            );
        }
        // The disk is the authority for these. Only where a runtime is there
        // to run the check; the recheck itself is paced by its own semaphore.
        if !to_recheck.is_empty() {
            if tokio::runtime::Handle::try_current().is_ok() {
                for ih in &to_recheck {
                    if let Err(e) = self.recheck(ih) {
                        warn!(
                            "[resume] recheck of {} not started: {}",
                            &hex_encode(ih)[..8],
                            e
                        );
                    }
                }
                info!(
                    "[resume] {} torrents with an unusable bitfield or a check left pending are being rechecked",
                    to_recheck.len()
                );
            } else {
                warn!(
                    "[resume] {} torrents have an unusable bitfield or a check left pending, and no runtime to recheck them",
                    to_recheck.len()
                );
            }
        }
        loaded
    }

    /// Update rate counters -- called every second.
    ///
    /// Most ticks look only at the HOT torrents: those with a peer connected,
    /// or whose rates have not yet fallen to zero. Walking a million torrents
    /// every second to find the few thousand that move was ~20% of the CPU.
    /// A torrent enters the set where traffic can start (`TorrentState::
    /// mark_hot`: a peer registering, a web-seed piece landing, a block
    /// served) and leaves it, here, once it has no peer, no byte moved this
    /// tick and both rates are zero -- the old cold-skip condition.
    ///
    /// Every `SWEEP_EVERY`, and on the tick after a torrent came or went or a
    /// state changed (`ManagerLink::dirty`), the whole catalogue is walked as
    /// before. The sweep is what keeps the per-state counts and the lifetime
    /// totals exact, and it is the safety net: it puts back in the set any
    /// torrent that has a peer, a rate or fresh bytes and is not there.
    pub fn update_rates(&self) {
        self.update_rates_at(std::time::Instant::now());
    }

    /// `update_rates` with the clock a test can drive.
    pub(crate) fn update_rates_at(&self, now: std::time::Instant) {
        let dirty = self.link.dirty.swap(false, Ordering::AcqRel);
        let sweep = {
            let mut last = self.last_sweep.lock().unwrap_or_else(|e| e.into_inner());
            let due = dirty || last.is_none_or(|t| now.saturating_duration_since(t) >= SWEEP_EVERY);
            if due {
                *last = Some(now);
            }
            due
        };
        let mut tick = RateTick::default();
        if sweep {
            for entry in self.torrents.iter() {
                self.rate_step(entry.value(), &mut tick, true);
            }
        } else {
            // Snapshot first: the exits below change the set.
            let hot: Vec<InfoHash> = self.link.hot.iter().map(|h| *h).collect();
            for ih in hot {
                match self.torrents.get(&ih) {
                    Some(e) => self.rate_step(e.value(), &mut tick, false),
                    None => {
                        self.link.hot.remove(&ih);
                    }
                }
            }
        }
        // Leaving is decided after the walk and in this order: flag down, out
        // of the set, THEN a last look at the peer count and the flag. A peer
        // registering meanwhile counted itself before it looked at the flag:
        // either this look sees it, or its `mark_hot` raised the flag (and the
        // torrent goes back in here, whether or not the removal undid its
        // insert), or it will raise it after this look and insert itself.
        for t in tick.leaving.drain(..) {
            t.in_hot.store(false, Ordering::SeqCst);
            #[cfg(test)]
            if let Some(f) = self
                .during_hot_exit
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                f(self);
            }
            self.link.hot.remove(&t.info_hash);
            // A source that raised the flag after it went down has put the
            // torrent back, and the removal just undid that: a raised flag says
            // so, even when the peer behind it is already gone. Left as it is,
            // the flag would stay up over a torrent outside the set, and the
            // next peer, trusting it, would never put it back.
            if t.peers_connected.load(Ordering::SeqCst) > 0 || t.in_hot.load(Ordering::SeqCst) {
                t.in_hot.store(true, Ordering::SeqCst);
                self.link.hot.insert(t.info_hash);
            }
        }
        #[cfg(test)]
        self.visited_last_tick
            .store(tick.visited, Ordering::Relaxed);
        self.credit_moved(tick.moved);
        // Fed from what this engine moved, not the lifetime sum: a torrent
        // adopted with 4 GB of history would otherwise read as 4 GB of
        // throughput in the next tick. The lifetime totals stay cached below.
        let (moved_ul, moved_dl) = self.moved();
        self.upload_rate.update(moved_ul);
        self.download_rate.update(moved_dl);
        if sweep {
            self.cached_total_uploaded
                .store(tick.total_ul, Ordering::Relaxed);
            self.cached_total_downloaded
                .store(tick.total_dl, Ordering::Relaxed);
            self.totals_ready.store(true, Ordering::Release);
            for (slot, n) in self.cached_status_counts.iter().zip(tick.by_status) {
                slot.store(n, Ordering::Relaxed);
            }
        } else {
            // The lifetime totals grew by exactly what the hot torrents
            // moved; a torrent that came or went made the tick a sweep.
            self.cached_total_uploaded
                .fetch_add(tick.moved.0, Ordering::Relaxed);
            self.cached_total_downloaded
                .fetch_add(tick.moved.1, Ordering::Relaxed);
        }
        self.cached_active_peers
            .store(tick.active_peers, Ordering::Relaxed);
        self.cached_torrents_with_peers
            .store(tick.with_peers, Ordering::Relaxed);
        self.cached_torrents_uploading
            .store(tick.uploading, Ordering::Relaxed);
        self.refresh_active(&tick.uploaders, std::time::Instant::now());
    }

    /// One torrent's share of an `update_rates` tick. `sweep`: the walk is
    /// over the whole catalogue, so the totals and per-state counts are
    /// summed here too.
    fn rate_step(&self, t: &Arc<TorrentState>, tick: &mut RateTick, sweep: bool) {
        tick.visited += 1;
        let ul = t.total_uploaded.load(Ordering::Relaxed);
        let dl = t.total_downloaded.load(Ordering::Relaxed);
        if sweep {
            let s = t.status.load(Ordering::Relaxed) as usize;
            tick.by_status[s.min(STATUS_PAUSED - 1)] += 1;
            if t.is_paused.load(Ordering::Relaxed) {
                tick.by_status[STATUS_PAUSED] += 1;
            }
            tick.total_ul += ul;
            tick.total_dl += dl;
        }
        // Before the cold-skip: a torrent whose peers all left during the
        // last second still moved bytes in it. Two loads and a compare when
        // nothing moved.
        let (mu, md) = t.take_uncounted_with(ul, dl);
        tick.moved.0 += mu;
        tick.moved.1 += md;
        // Gauges are summed before the cold-skip below: a torrent that is
        // uploading is never cold, so the skip cannot hide either figure, and
        // every torrent with a peer is in the set, so the walk over it alone
        // is exact.
        let peers = t.peers_connected.load(Ordering::Relaxed);
        tick.active_peers += peers;
        if peers > 0 {
            tick.with_peers += 1;
        }
        let up_rate = t.upload_rate.get();
        if up_rate > 0 {
            tick.uploading += 1;
            tick.uploaders.push(t.info_hash);
        }
        // Cold: no peers, rates already 0, and nothing moved this tick (a
        // web-seed torrent has no peer and a rate of 0 until its first
        // tick). Skip the EMA update so per-tick cost tracks the hot set,
        // not total N. One-tick under-report on wake is harmless.
        if peers == 0 && up_rate == 0 && t.download_rate.get() == 0 && mu == 0 && md == 0 {
            // On the set's walk every cold torrent leaves (a stale entry has
            // its flag down already); on a sweep only those that are in it.
            if !sweep || t.in_hot.load(Ordering::SeqCst) {
                tick.leaving.push(t.clone());
            }
            return;
        }
        t.upload_rate.update(ul);
        t.download_rate.update(dl);
        // A sweep is where a torrent the entry points missed is caught. By
        // membership, not by the flag: a source with no peer can raise the
        // flag between an exit's flag-down and its removal from the set, and
        // `mark_hot` trusts a raised flag.
        if sweep && !self.link.hot.contains(&t.info_hash) {
            t.in_hot.store(true, Ordering::SeqCst);
            self.link.hot.insert(t.info_hash);
        }
    }

    /// Fold this tick's uploaders into the active set and say what changed.
    /// Public so a test can drive the clock; `update_rates` is the one caller.
    pub fn refresh_active(&self, uploaders: &[InfoHash], now: std::time::Instant) {
        let (added, removed, count, snapshot) = {
            let mut a = self.active.lock().unwrap();
            let mut added = Vec::new();
            for ih in uploaders {
                if a.last.insert(*ih, now).is_none() {
                    added.push(*ih);
                }
            }
            let mut removed = Vec::new();
            a.last.retain(|ih, at| {
                let keep = now.duration_since(*at) < ACTIVE_HOLD;
                if !keep {
                    removed.push(*ih);
                }
                keep
            });
            let snapshot = if added.is_empty() && removed.is_empty() {
                None
            } else {
                Some(Arc::new(
                    a.last
                        .keys()
                        .copied()
                        .collect::<std::collections::HashSet<_>>(),
                ))
            };
            (added, removed, a.last.len(), snapshot)
        };
        if let Some(s) = snapshot {
            *self.active_view.write().unwrap() = s;
            self.bus.publish(crate::rpc::events::Event::ActiveChanged {
                added: added.iter().map(hex_encode).collect(),
                removed: removed.iter().map(hex_encode).collect(),
                count,
            });
        }
    }

    /// Torrents added since the daemon started.
    pub fn added_this_session(&self) -> u64 {
        self.added_session.load(Ordering::Relaxed)
    }

    /// Who uploaded within `ACTIVE_HOLD`: one `Arc` clone, no walk.
    pub fn active_set(&self) -> Arc<std::collections::HashSet<InfoHash>> {
        self.active_view.read().unwrap().clone()
    }

    /// Torrents per state as of the last `update_rates` walk: stopped,
    /// checking, downloading, seeding, error (data missing), then paused.
    pub fn status_counts(&self) -> [usize; STATUS_SLOTS] {
        let mut out = [0usize; STATUS_SLOTS];
        for (o, slot) in out.iter_mut().zip(&self.cached_status_counts) {
            *o = slot.load(Ordering::Relaxed);
        }
        out
    }

    /// (gone through, to go through) of the startup restore.
    pub fn restore_progress(&self) -> (usize, usize) {
        (
            self.restore_done.load(Ordering::Relaxed),
            self.restore_total.load(Ordering::Relaxed),
        )
    }

    // NOTE: per-peer rate tracking removed — on-demand compute done in
    // get_peers RPC handler directly from PeerStats atomics.

    /// Background: count unseeded peers across all torrents. Call every 30s.
    pub fn update_unseeded_count(&self) {
        let mut total = 0usize;
        for entry in self.torrents.iter() {
            entry.value().peers.for_each(|p| {
                if !p.is_seed.load(Ordering::Relaxed) {
                    total += 1;
                }
            });
        }
        self.cached_unseeded_peers.store(total, Ordering::Relaxed);
    }

    /// Persist current state for every torrent that changed since the last
    /// sweep, in one transaction.
    ///
    /// The old version wrote every torrent every time. At 200k torrents on a
    /// five-minute tick that is ~666 file rewrites per second forever, almost
    /// all of them byte-identical to what was already on disk, each one
    /// dirtying a filesystem block that the next snapshot then pins. Comparing
    /// a six-field fingerprint first reduces the sweep to the torrents that
    /// actually moved -- the hot set, not the total.
    /// Write every torrent, whatever the fingerprint says.
    ///
    /// For the shutdown flush. The fingerprint holds seed time in HOURS, so a
    /// torrent that gained four minutes of seeding is not "dirty" and its
    /// counter is not written -- measured on the bench: 440 seconds in memory,
    /// 202 on disk after a restart. A node restarted every hour would never
    /// accumulate anything, and the loss is invisible because the value still
    /// looks plausible.
    ///
    /// Clearing the fingerprints is what forces the write: the sweep below
    /// then finds nothing to compare against and writes the lot. Costly, and
    /// correct exactly once, at shutdown.
    pub fn flush_all_resume(&self) {
        for entry in self.torrents.iter() {
            Self::forget_saved(entry.value());
        }
        self.save_all_resume();
    }

    pub fn save_all_resume(&self) {
        // The pieces written since the last sweep reach the disk before the
        // bitfields that claim them.
        let report = self.disk.sync_written();
        self.retract_unsynced(report);
        let db = match &self.state_db {
            Some(db) => db.clone(),
            None => {
                // Legacy path, unchanged.
                let now = crate::torrent::meta::now_secs();
                for entry in self.torrents.iter() {
                    let t = entry.value();
                    // A torrent being removed has had its file deleted, or
                    // is about to: writing it would bring it back.
                    if t.is_removed.load(Ordering::Relaxed) {
                        continue;
                    }
                    t.fold_seed_time(now);
                    let rd = Self::build_resume_data(t);
                    fastresume::save(&self.resume_dir, &t.info_hash, &rd);
                }
                return;
            }
        };

        let started = std::time::Instant::now();
        let total = self.torrents.len();
        let dirty = self.collect_dirty();
        if dirty.is_empty() {
            return;
        }
        self.commit_dirty(&db, dirty, total, started);
    }

    /// First half of a sweep: which torrents look changed since their last
    /// save. Hashes only. The records are NOT built here: a record built now
    /// and committed later can be older than an edit that landed in between,
    /// and would overwrite it (see `commit_dirty`).
    pub(crate) fn collect_dirty(&self) -> Vec<InfoHash> {
        let now = crate::torrent::meta::now_secs();
        let mut dirty = Vec::new();
        for entry in self.torrents.iter() {
            let t = entry.value();
            // Before the fingerprint: the fingerprint reads the counter.
            t.fold_seed_time(now);
            if Self::is_saved(t, &fingerprint_of(t)) {
                continue;
            }
            dirty.push(t.info_hash);
        }
        dirty
    }

    /// Whether `fp` is what the store last got for `t`.
    fn is_saved(t: &TorrentState, fp: &statedb::Fingerprint) -> bool {
        t.saved_fingerprint.load(Ordering::Relaxed) == fp.digest()
    }

    /// Note that the store now holds `fp` for `t`. The sweep builds its
    /// records and calls this under the database lock, so the two atomics
    /// are written in commit order. A reader that catches them between the
    /// two stores sees a piece count one save behind: the quick pass then
    /// writes a download once more or once less, and the full sweep, which
    /// reads the digest, settles it.
    fn mark_saved(t: &TorrentState, fp: &statedb::Fingerprint) {
        t.saved_num_have.store(fp.num_have, Ordering::Relaxed);
        t.saved_fingerprint.store(fp.digest(), Ordering::Relaxed);
    }

    /// Forget what was written for `t`: the next sweep writes it whatever
    /// its fingerprint says.
    fn forget_saved(t: &TorrentState) {
        t.saved_fingerprint.store(0, Ordering::Relaxed);
    }

    /// Second half of a sweep: write the collected torrents, each record
    /// built from live memory at the moment its slice holds the database
    /// lock -- the lock every immediate edit also writes under, so whoever
    /// commits last has read memory last and a sweep can never put an older
    /// copy over an edit. A torrent removed meanwhile is skipped (its row
    /// is not resurrected), and one an edit already saved in its current
    /// state is not written twice.
    pub(crate) fn commit_dirty(
        &self,
        db: &statedb::StateDb,
        dirty: Vec<InfoHash>,
        total: usize,
        started: std::time::Instant,
    ) {
        let mirror = self.mirror_json;
        let res = db.put_batch_with(
            &dirty,
            |ih| self.build_if_unsaved(ih),
            |ih, rd, (t, fp)| {
                Self::mark_saved(t, fp);
                if mirror {
                    fastresume::save(&self.resume_dir, ih, rd);
                }
            },
        );
        match res {
            Ok(n) => {
                info!(
                    "[statedb] sweep: {} of {} torrents changed, committed in {:.3}s",
                    n,
                    total,
                    started.elapsed().as_secs_f64()
                );
            }
            Err((at, e)) => {
                // Never drop a sweep silently: fall back to the JSON files for
                // the rest of this round rather than leave the changes
                // unpersisted.
                warn!(
                    "[statedb] sweep commit failed: {} -- writing {} JSON records instead",
                    e,
                    dirty.len() - at
                );
                self.save_json_fallback(&dirty[at..]);
            }
        }
    }

    /// The record of `ih` as memory holds it now, with the torrent and its
    /// fingerprint, unless the torrent is gone or its last save already says
    /// the same. For the sweeps, called under the database lock.
    fn build_if_unsaved(
        &self,
        ih: &InfoHash,
    ) -> Option<(
        fastresume::ResumeData,
        (Arc<TorrentState>, statedb::Fingerprint),
    )> {
        let t = self.get(ih)?;
        if t.is_removed.load(Ordering::Relaxed) {
            return None;
        }
        t.fold_seed_time(crate::torrent::meta::now_secs());
        // Fingerprint first: a counter that moves between the two reads
        // leaves the fingerprint behind the record, so the next sweep
        // writes once more -- never the reverse.
        let fp = fingerprint_of(&t);
        if Self::is_saved(&t, &fp) {
            return None;
        }
        let rd = Self::build_resume_data(&t);
        Some((rd, (t, fp)))
    }

    fn save_json_fallback(&self, hashes: &[InfoHash]) {
        for ih in hashes {
            if let Some(t) = self
                .get(ih)
                .filter(|t| !t.is_removed.load(Ordering::Relaxed))
            {
                fastresume::save(&self.resume_dir, ih, &Self::build_resume_data(&t));
            }
        }
    }

    /// The quick resume pass: the downloads that wrote pieces since their
    /// last sync AND whose piece count moved since their last save, nothing
    /// else. It starts from the disk's set of torrents written to, so a pass
    /// costs the torrents that moved: not the catalogue, not even the
    /// downloading ones. Same order as the full sweep: the files of these
    /// torrents reach the disk, those that would not sync give their pieces
    /// back, and only then are the records written, in one transaction.
    /// Returns the rows written. Seeding torrents, and downloads that did not
    /// move, are left to the full sweep (a torrent written to but not yet
    /// counted stays in the set and is picked up by the next pass).
    pub fn save_downloading_resume(&self) -> usize {
        let Some(db) = self.state_db.clone() else {
            return 0;
        };
        let started = std::time::Instant::now();
        let moved: Vec<InfoHash> = self
            .disk
            .written_torrents()
            .into_iter()
            .filter(|ih| {
                let Some(t) = self.torrents.get(ih) else {
                    return false;
                };
                let Some(p) = t.picker.get() else {
                    return false;
                };
                let p = p.lock().unwrap();
                !p.is_complete()
                    && (t.saved_fingerprint.load(Ordering::Relaxed) == 0
                        || t.saved_num_have.load(Ordering::Relaxed) != p.num_have())
            })
            .collect();
        if moved.is_empty() {
            return 0;
        }
        let mut report = crate::disk::SyncReport::default();
        for ih in &moved {
            let one = self.disk.sync_torrent(ih);
            report.synced += one.synced;
            report.failed.extend(one.failed);
        }
        let synced = report.synced;
        self.retract_unsynced(report);

        let mirror = self.mirror_json;
        let res = db.put_batch_with(
            &moved,
            |ih| self.build_if_unsaved(ih),
            |ih, rd, (t, fp)| {
                Self::mark_saved(t, fp);
                if mirror {
                    fastresume::save(&self.resume_dir, ih, rd);
                }
            },
        );
        match res {
            Ok(n) => {
                tracing::debug!(
                    "[statedb] quick pass: {} downloads moved, {} files synced, committed in {:.3}s",
                    n,
                    synced,
                    started.elapsed().as_secs_f64()
                );
                n
            }
            Err((at, e)) => {
                warn!(
                    "[statedb] quick pass commit failed: {} -- writing {} JSON records instead",
                    e,
                    moved.len() - at
                );
                self.save_json_fallback(&moved[at..]);
                0
            }
        }
    }

    /// Build a fastresume snapshot from the live TorrentState. Shared
    /// between save_all_resume (periodic) and set_save_path (immediate
    /// flush after a category move).
    /// Write one torrent's record to the store right now.
    /// Stop counting as held the pieces written to files that would not sync,
    /// and say so in the torrent's error. Runs BEFORE the state that vouches
    /// for those pieces is saved.
    fn retract_unsynced(&self, report: crate::disk::SyncReport) {
        let mut by_torrent: std::collections::BTreeMap<InfoHash, Vec<crate::disk::SyncFailure>> =
            Default::default();
        for f in report.failed {
            by_torrent.entry(f.info_hash).or_default().push(f);
        }
        for (ih, failures) in by_torrent {
            let mut pieces: Vec<u32> = failures
                .iter()
                .flat_map(|f| f.pieces.iter().copied())
                .collect();
            pieces.sort_unstable();
            pieces.dedup();
            let files = failures
                .iter()
                .take(3)
                .map(|f| format!("{} ({})", f.path.display(), f.error))
                .collect::<Vec<_>>()
                .join(", ");
            let msg = format!(
                "disk sync failed for {files}: {} piece(s) written since the last good sync are \
                 no longer counted as held. Check the disk, then recheck this torrent",
                pieces.len()
            );
            self.retract_pieces(&ih, &pieces, &msg);
        }
    }

    /// `TorrentState::retract_pieces`, and the bookkeeping only the engine
    /// holds: the torrent is incomplete again, and what the sweep last saved
    /// vouched for these pieces.
    pub(crate) fn retract_pieces(&self, ih: &InfoHash, pieces: &[u32], msg: &str) {
        let Some(t) = self.get(ih) else { return };
        t.retract_pieces(pieces, msg);
        self.incomplete.insert(*ih);
        Self::forget_saved(&t);
    }

    pub fn persist_completed(&self, ih: &InfoHash) {
        let _ = self.try_persist_live(ih);
    }

    fn build_resume_data(t: &TorrentState) -> fastresume::ResumeData {
        let bitfield = match t.picker.get() {
            Some(p) => hex_encode_bytes(&p.lock().unwrap().export_bitfield()),
            // A seed_mode torrent is trusted complete on load without reading
            // any bitfield, so an empty one is the intended encoding.
            None if t.seed_mode => String::new(),
            // No picker and not seed_mode means the torrent was loaded complete
            // -- that is the invariant behind skipping the allocation
            // (alloc_picker = !seed_mode && !already_complete).
            //
            // Writing an empty bitfield here ERASED that fact:
            // bitfield_is_complete("") is false, so the next boot rebuilt the
            // torrent at 0%, allocated an all-missing picker and re-downloaded
            // data already sitting on disk. When nothing was marked saved at
            // boot, the first sweep marked every torrent dirty and did this
            // to the whole catalogue. Emit the full bitfield the picker would have.
            None => hex_encode_bytes(&full_bitfield(t.meta.num_pieces())),
        };
        fastresume::ResumeData {
            info_hash: hex_encode(&t.info_hash),
            save_path: t.save_path.read().to_string_lossy().to_string(),
            seed_mode: trusted_whole(t),
            paused: t.is_paused.load(Ordering::Relaxed),
            total_uploaded: t.total_uploaded.load(Ordering::Relaxed),
            total_downloaded: t.total_downloaded.load(Ordering::Relaxed),
            added_time: t.added_time,
            completed_time: t.completed_time.load(Ordering::Relaxed),
            bitfield,
            trackers: t.live_trackers.read().clone(),
            seed_secs: t.seed_time_now(crate::torrent::meta::now_secs()),
            up_limit: t.rate_limits().0,
            down_limit: t.rate_limits().1,
            download_order: t.stored_download_order(),
            file_renames: t.meta.renamed_files(),
            data_lost: t.data_lost_msg(),
            seed_only: t.is_seed_only(),
            data_vol: t.data_vol.load(Ordering::Relaxed),
            recheck_pending: t.recheck_owed.load(Ordering::Relaxed),
            peer_id_tail: t.own_peer_id_tail(),
            proofs: t.proofs.save(&t.meta),
        }
    }

    /// Set one torrent's own rate caps (bytes/s; `None` keeps a direction, 0
    /// lifts it) and persist them at once, like `set_trackers`: a cap that
    /// waited for the sweep would be lost by a crash in between, and an
    /// operator who set it has no way to see that it was.
    pub fn set_torrent_rate_limits(
        &self,
        info_hash: &InfoHash,
        up: Option<u64>,
        down: Option<u64>,
    ) -> Result<(u64, u64), String> {
        let t = self.get(info_hash).ok_or("torrent not found")?;
        let before = t.rate_limits();
        t.set_rate_limits(up, down);
        let after = t.rate_limits();
        if after != before {
            if let Err(e) = self.try_persist_live(info_hash) {
                // Not kept: the cap in force must be the one the next start
                // will read, and the caller must not be told it took.
                t.set_rate_limits(Some(before.0), Some(before.1));
                return Err(e);
            }
        }
        Ok(after)
    }

    /// Change one torrent's download order (file priorities, sequential,
    /// first/last piece) and persist it at once, as `set_torrent_rate_limits`
    /// does. Returns the order now in force.
    ///
    /// The order decides which pieces come first, never which pieces come:
    /// every file is still downloaded, whatever is set here.
    pub fn update_download_order(
        &self,
        info_hash: &InfoHash,
        edit: impl FnOnce(&mut piece_picker::DownloadOrder),
    ) -> Result<piece_picker::DownloadOrder, String> {
        let t = self.get(info_hash).ok_or("torrent not found")?;
        let before = t.download_order();
        let mut order = before.clone();
        edit(&mut order);
        let wanted = t.wants_pieces();
        if t.set_download_order(order) {
            if let Err(e) = self.try_persist_live(info_hash) {
                // Not kept: the engine must not go on following an order the
                // next start will not know, nor tell the caller it took.
                t.set_download_order(before);
                return Err(e);
            }
            self.selection_changed(&t, wanted);
        }
        Ok(t.download_order())
    }

    /// The download order changed on a torrent that lacked wanted pieces, or
    /// did not (`wanted`): act on it if that is no longer so.
    fn selection_changed(&self, t: &Arc<TorrentState>, wanted: bool) {
        let wants = t.wants_pieces();
        if wanted && t.is_partial_seed() {
            // Skipping what was missing finishes the torrent.
            t.note_selection_done();
        } else if wants && !wanted {
            // A file is wanted after all: back among the downloads.
            t.fold_seed_time(crate::torrent::meta::now_secs());
            t.note_status_changed();
            self.incomplete.insert(t.info_hash);
            self.track_in_dht(t.clone());
        }
        if wants != wanted {
            // The peers connected are told of our interest now, not at their
            // next message.
            t.peers.for_each(|p| p.punch_wake.notify_one());
        }
    }

    /// Bar a torrent from downloading (or lift the bar) and persist it at
    /// once, as `update_download_order` does. Returns the flag now in force.
    ///
    /// Allowed on a stopped torrent that never ran, which is the point: an
    /// imported torrent can be marked before its first start. Clearing it on
    /// a running torrent lets it fetch again at the next peer turn.
    pub fn set_seed_only(&self, info_hash: &InfoHash, on: bool) -> Result<bool, String> {
        let t = self.get(info_hash).ok_or("torrent not found")?;
        let before = t.seed_only.swap(on, Ordering::SeqCst);
        if before != on {
            if let Err(e) = self.try_persist_live(info_hash) {
                // Not kept: the flag in force must be the one the next start
                // reads, and the caller must not be told it took.
                t.seed_only.store(before, Ordering::SeqCst);
                return Err(e);
            }
        }
        Ok(t.is_seed_only())
    }

    /// `try_persist` for a torrent the engine does not hold yet: the record
    /// is written BEFORE the torrent is inserted anywhere, and when the store
    /// refuses it the JSON fallback it left behind goes too, so a refused
    /// torrent leaves nothing for a later start to find.
    fn persist_before_insert(
        &self,
        ih: &InfoHash,
        rd: &fastresume::ResumeData,
    ) -> Result<(), String> {
        self.try_persist(ih, rd)
            .inspect_err(|_| fastresume::remove(&self.resume_dir, ih))
    }

    /// Point one file of a STOPPED torrent at another path below the save
    /// path and persist it at once, like `set_trackers`. Nothing is moved:
    /// this is for data already sitting under the new name, which a recheck
    /// then finds. `from` and `to` are `/`-separated and start at the save
    /// path, folder included (`Release.A/f.mkv`), so a file may go to another
    /// folder; a multi-file torrent's files keep one (at least two components).
    ///
    /// Refused while the torrent runs (its files may be open and its pieces
    /// are being written under the old name) or is being checked; when a file
    /// is on disk at `from` (renaming would leave it behind -- moving data
    /// is not done); when `to` is another file's path, or one sits inside the
    /// other as folder and file.
    pub fn rename_file(
        &self,
        info_hash: &InfoHash,
        from: &str,
        to: &str,
    ) -> Result<(), RenameError> {
        let Some((t, index, to_path)) = self.plan_rename(info_hash, from, to)? else {
            return Ok(());
        };
        let before = t.meta.disk_rel(index);
        t.meta.set_disk_rel(index, to_path);
        // The file is somewhere else now: a placement like a move, and what was
        // found about the files at their old names says nothing of the new ones.
        self.note_placed(*info_hash);
        t.forget_write_verdicts();
        t.forget_cached_reads();
        // A descriptor kept under the old name is the renamed file's: the next
        // torrent of that name would write its pieces into it. One kept under
        // the new name is whatever was there before this file took it.
        {
            let root = t.save_path.read().clone();
            crate::disk::evict_fds(&[root.join(&before), t.meta.disk_path(&root, index)]);
        }
        // Pieces that touch the file were counted as held under its old name:
        // a start without a recheck must not serve whatever the new name holds.
        let f = &t.meta.files[index];
        if f.length > 0 {
            let plen = t.meta.piece_length.max(1) as u64;
            let pieces: Vec<u32> =
                ((f.offset / plen) as u32..=((f.offset + f.length - 1) / plen) as u32).collect();
            t.retract_pieces(
                &pieces,
                "a file was renamed: recheck the torrent before it runs",
            );
        }
        if let Err(e) = self.try_persist_live(info_hash) {
            // Not kept: the next start would point the file back at its old
            // name, so the caller is not told it took. The retracted pieces
            // stay retracted: a recheck finds them again.
            t.meta.set_disk_rel(index, before);
            self.note_placed(*info_hash);
            t.forget_write_verdicts();
            t.forget_cached_reads();
            return Err(RenameError::Conflict(e));
        }
        Ok(())
    }

    /// What `rename_file` would answer, changing nothing: for a caller that
    /// renames on several copies and wants none changed if one would refuse.
    pub fn can_rename_file(
        &self,
        info_hash: &InfoHash,
        from: &str,
        to: &str,
    ) -> Result<(), RenameError> {
        self.plan_rename(info_hash, from, to).map(|_| ())
    }

    /// The checks of a rename, and what it would do: `None` when `from` and
    /// `to` are the same path.
    #[allow(clippy::type_complexity)]
    fn plan_rename(
        &self,
        info_hash: &InfoHash,
        from: &str,
        to: &str,
    ) -> Result<Option<(Arc<TorrentState>, usize, std::path::PathBuf)>, RenameError> {
        let t = self.get(info_hash).ok_or(RenameError::NotFound)?;
        let to_path = clean_relative(to).ok_or_else(|| {
            RenameError::Invalid(format!("{to:?} is not a relative path of plain names (no empty, '.', '..' or '\\' segment)"))
        })?;
        let from_path = clean_relative(from).ok_or_else(|| {
            RenameError::Invalid(format!("{from:?} is not a relative path of plain names"))
        })?;
        let n = t.meta.files.len();
        let Some(index) = (0..n).find(|&i| t.meta.disk_rel(i) == from_path) else {
            return Err(RenameError::Invalid(format!(
                "{from:?} is not a file of this torrent"
            )));
        };
        if t.meta.multi_file && to_path.components().count() < 2 {
            return Err(RenameError::Invalid(format!(
                "{to:?}: the files of a multi-file torrent stay in a folder (give folder/file)"
            )));
        }
        if !t.is_paused.load(Ordering::Relaxed) {
            return Err(RenameError::Conflict(
                "the torrent is running: stop it before renaming its files".into(),
            ));
        }
        if t.rechecking.load(Ordering::Relaxed)
            || t.held_for_proof()
            || t.status.load(Ordering::Relaxed) == TorrentStatus::Checking as u8
        {
            return Err(RenameError::Conflict(
                "the torrent is being checked: wait for the check to end".into(),
            ));
        }
        if to_path == from_path {
            return Ok(None);
        }
        // Compared without the case: two paths that differ only by it are one
        // file on a case-insensitive volume.
        let fold =
            |p: &std::path::Path| std::path::PathBuf::from(p.to_string_lossy().to_lowercase());
        let to_fold = fold(&to_path);
        for j in (0..n).filter(|&j| j != index) {
            let other = fold(&t.meta.disk_rel(j));
            if other == to_fold {
                return Err(RenameError::Conflict(format!(
                    "{to:?} is already the path of another file of this torrent (case aside)"
                )));
            }
            if other.starts_with(&to_fold) || to_fold.starts_with(&other) {
                return Err(RenameError::Conflict(format!(
                    "{to:?} and {:?} would be a folder and a file at once",
                    t.meta.disk_rel(j).to_string_lossy()
                )));
            }
        }
        let on_disk = t.meta.disk_path(&t.save_path.read().clone(), index);
        if on_disk.symlink_metadata().is_ok() {
            return Err(RenameError::Conflict(format!(
                "a file exists on disk at {}: renaming does not move data, only points the torrent at files already under the new name",
                on_disk.display()
            )));
        }
        Ok(Some((t, index, to_path)))
    }

    /// Swap the in-memory save_path for a running torrent and flush
    /// fastresume so the change survives a crash before the next
    /// periodic save. Caller (hydra-go) must have stopped the torrent
    /// and moved the files on disk *before* invoking this.
    /// Replace the tracker list and flush the resume record immediately, so
    /// the change survives a crash before the next periodic save. Mirrors
    /// set_save_path: mutate, then persist, in one call the caller cannot
    /// forget half of.
    pub fn set_trackers(
        &self,
        info_hash: &InfoHash,
        tiers: Vec<Vec<String>>,
    ) -> Result<(), String> {
        let t = self.get(info_hash).ok_or("torrent not found")?;
        let before = std::mem::replace(&mut *t.live_trackers.write(), tiers);
        if let Err(e) = self.try_persist_live(info_hash) {
            // Not kept: announce to the list the next start will read, and
            // do not tell the caller the edit took.
            *t.live_trackers.write() = before;
            return Err(e);
        }
        // A tracker the edit dropped still holds the session it heard
        // `started` for, and the list the announcer walks no longer names it:
        // it is owed `stopped` all the same. Handed to the announcer, which
        // says it once, on its next pass for this torrent.
        let kept: std::collections::HashSet<u64> = t
            .live_trackers
            .read()
            .iter()
            .flatten()
            .map(|u| crate::torrent::meta::tracker_key(u))
            .collect();
        let mut leaving = Vec::new();
        {
            use crate::tracker::http::Family;
            let mut book = t.announce_book.lock().unwrap_or_else(|e| e.into_inner());
            for url in before.iter().flatten() {
                if kept.contains(&crate::torrent::meta::tracker_key(url)) {
                    continue;
                }
                // Each family that heard `started` is a session of its own.
                for family in [Family::V4, Family::V6] {
                    let key = crate::torrent::meta::tracker_family_key(url, family);
                    let Some(slot) = book.iter_mut().find(|s| s.key == key) else {
                        continue;
                    };
                    if slot.started && !slot.disabled {
                        let id = slot.tracker_id.as_deref().map(String::from);
                        leaving.push((url.clone(), family, id));
                    }
                    // The session is no longer ours to keep: a URL put back
                    // later opens a new one.
                    *slot = crate::torrent::meta::TrackerSlot {
                        key,
                        ..Default::default()
                    };
                }
            }
        }
        let mut filed = false;
        for (url, family, id) in leaving {
            filed |= t.file_leaving(url, family, id);
        }
        if filed {
            self.announce_soon(info_hash);
        }
        Ok(())
    }

    pub fn set_save_path(&self, info_hash: &InfoHash, new_path: &str) -> Result<(), String> {
        let t = self.get(info_hash).ok_or("torrent not found")?;
        let old = data_files(&t);
        let was = self.swap_save_path(&t, new_path.into());
        // The old paths are no longer this torrent's: keeping their cached
        // descriptors would pin the files a move is about to unlink.
        crate::disk::evict_fds(&old);
        if let Err(e) = self.try_persist_live(info_hash) {
            // Not kept: the next start would look for the torrent where it
            // was. The path in memory goes back to the one the record holds,
            // and the caller, who moves files only after an Ok, is told no.
            self.swap_save_path(&t, was);
            return Err(e);
        }
        Ok(())
    }

    /// Point a torrent at `new` and keep the per-folder counts right, under
    /// the counts lock so a reader never sees the torrent in neither folder.
    /// Returns the path it had.
    fn swap_save_path(&self, t: &TorrentState, new: std::path::PathBuf) -> std::path::PathBuf {
        let mut m = self.counts();
        let was = std::mem::replace(&mut *t.save_path.write(), new.clone());
        // What was found about the files at the old place says nothing of the
        // new one (and a move that is undone is a move too).
        t.forget_write_verdicts();
        t.forget_cached_reads();
        t.proofs.moved();
        if was != new {
            // Nor does the filesystem they were on: the next good verdict
            // records the new one.
            t.data_vol.store(0, Ordering::Relaxed);
        }
        if was != new {
            self.note_placed(t.meta.info_hash);
            self.note_arrival(t.meta.info_hash);
        }
        if let Some(n) = m.get_mut(&was) {
            if *n <= 1 {
                m.remove(&was);
            } else {
                *n -= 1;
            }
        }
        *m.entry(new).or_insert(0) += 1;
        was
    }

    /// Drop every trace of a torrent's durable state.
    ///
    /// Both backends are cleared unconditionally, including the legacy JSON
    /// file even when the mirror is off: production accumulated thousands of
    /// orphaned resume files precisely because a removal path forgot one of
    /// the places state lived. Deleting from a place that has nothing is free.
    ///
    /// Returns (statedb wait, statedb hold, the rest) for `RemoveTimings`.
    fn forget_state(
        &self,
        info_hash: &InfoHash,
    ) -> (
        std::time::Duration,
        std::time::Duration,
        std::time::Duration,
    ) {
        let (mut wait, mut hold) = Default::default();
        if let Some(db) = &self.state_db {
            let (r, w, h) = db.remove_timed(&hex_encode(info_hash));
            (wait, hold) = (w, h);
            if let Err(e) = r {
                warn!(
                    "[statedb] remove {} failed: {}",
                    &hex_encode(info_hash)[..8],
                    e
                );
            }
        }
        let rest = std::time::Instant::now();
        // Still in the map here: the removal flags it, then forgets its
        // state, and only then lets it go.
        if let Some(t) = self.torrents.get(info_hash) {
            Self::forget_saved(&t);
        }
        fastresume::remove(&self.resume_dir, info_hash);
        (wait, hold, rest.elapsed())
    }

    /// Export one torrent's durable state, for handing it to another engine.
    /// Returns None if the torrent is not held here.
    ///
    /// A check still owed travels as `recheck_pending`, and the adopting
    /// engine runs it: the picker of such a torrent holds no verdict yet.
    ///
    /// Not for a torrent a proof holds: the target would check a folder whose
    /// shared files are not in place yet, publish a verdict missing them, and
    /// clear the mark. The proof follows the torrent to the target instead
    /// (`pathclaim::hand_over`, called by the move) and starts the check
    /// there once the files are proven.
    pub fn export_state(&self, info_hash: &InfoHash) -> Option<fastresume::ResumeData> {
        self.get(info_hash).map(|t| {
            let mut rd = Self::build_resume_data(&t);
            rd.recheck_pending |= t.rechecking.load(Ordering::SeqCst);
            rd
        })
    }

    /// Adopt a torrent from another engine, progression and all.
    ///
    /// This is the receiving half of a move. It is deliberately the same code
    /// path a restart takes -- the record that crosses between engines is the
    /// exact record that would have been written to disk and read back -- so a
    /// torrent that moves engines is indistinguishable from one that restarted.
    /// The alternative, re-adding and re-checking, would re-hash every byte on
    /// disk for a torrent that never lost a piece.
    ///
    /// The caller is responsible for having already moved (or decided not to
    /// move) the payload files, and for removing the torrent from the source
    /// engine afterwards: this end only adopts.
    pub fn import_state(
        self: &Arc<Self>,
        rd: &fastresume::ResumeData,
    ) -> Result<(InfoHash, String), String> {
        let meta = self
            .metainfo_for(rd)
            .map_err(|e| format!("import: {}: {}", rd.info_hash, e))?;
        self.import_state_with(rd, meta)
    }

    /// `import_state` with the metainfo in hand, for a caller that already
    /// read it (a move between engines of one process reads it once).
    pub fn import_state_bytes(
        self: &Arc<Self>,
        rd: &fastresume::ResumeData,
        metainfo: &[u8],
    ) -> Result<(InfoHash, String), String> {
        let meta = metainfo::parse_torrent_bytes(metainfo)
            .map_err(|e| format!("import: {}: {}", rd.info_hash, e))?;
        if hex_encode(&meta.info_hash) != rd.info_hash.to_lowercase() {
            return Err(format!(
                "import: the metainfo given is not {}",
                rd.info_hash
            ));
        }
        self.import_state_with(rd, meta)
    }

    fn import_state_with(
        self: &Arc<Self>,
        rd: &fastresume::ResumeData,
        meta: meta::TorrentMeta,
    ) -> Result<(InfoHash, String), String> {
        let ih = meta.info_hash;
        let name = meta.name.clone();
        if self.torrents.contains_key(&ih) {
            return Err("torrent already present in this engine".into());
        }
        // Renamed files travel with the record: a move must not point the
        // torrent back at names its data does not have.
        meta.restore_renamed_files(&rd.file_renames);

        // The record first: a store that refuses it refuses the adoption, and
        // nothing has been inserted anywhere. The caller moves files only after
        // an Ok, and lets the source go only after one, so a refusal here
        // leaves the torrent where it was.
        self.persist_before_insert(&ih, rd)?;

        let resume_bits = hex_decode_bytes(&rd.bitfield);
        // As at startup: a bitfield that is there and cannot be used is not
        // "nothing downloaded". The torrent is adopted, and the disk says what
        // it holds (queued at the end, once it is in the catalogue).
        let bitfield_unusable = !rd.bitfield.is_empty() && resume_bits.is_empty() && !rd.seed_mode;
        let already_complete = bitfield_is_complete(&resume_bits, meta.num_pieces());
        let state = TorrentState::new_with_times(
            meta,
            rd.save_path.clone().into(),
            rd.seed_mode,
            Some(rd.added_time),
            Some(rd.completed_time),
            !rd.seed_mode && !already_complete,
        );
        self.adopt(&state);
        // An edited tracker list lives in the record, not in the .torrent on
        // disk. Dropping it here would silently undo the edit on every move.
        if !rd.trackers.is_empty() {
            *state.live_trackers.write() = rd.trackers.clone();
        }
        // Carried across an engine move: this is what makes "48 hours of
        // seeding" mean the same thing on both sides of a graduation.
        state.seed_secs.store(rd.seed_secs, Ordering::Relaxed);
        // And a check it still owed (run at the end, once it is adopted).
        state
            .recheck_owed
            .store(rd.recheck_pending, Ordering::Relaxed);
        // Its peer id travels too: the torrent stays the same peer to its
        // trackers and its swarm after a move.
        state.restore_own_peer_id(&rd.peer_id_tail);
        // What was checked stays checked: the files move with their dates.
        state.proofs.restore(&state.meta, &rd.proofs);
        // A cap set on the torrent travels with it, like its tracker edits.
        state.set_rate_limits(Some(rd.up_limit), Some(rd.down_limit));
        // And so does its download order.
        if let Some(o) = &rd.download_order {
            state.set_download_order(o.clone());
        }
        // The flag travels too: an engine move must not turn a torrent that
        // was only to be served into a download.
        state.seed_only.store(rd.seed_only, Ordering::Relaxed);
        // The source engine counted these bytes when it moved them, and
        // settles the rest when it lets go: this side counts from here on.
        state.restore_lifetime(rd.total_uploaded, rd.total_downloaded);
        // And so does what a tracker is told: an adoption opens a session, as
        // a boot does. Without this the first announce after a graduation or
        // a move reported the whole lifetime as uploaded this session.
        state.begin_announce_session();
        // Bitfield before status, for the same reason the startup path does it
        // in that order: the status is derived from completeness.
        if !resume_bits.is_empty() {
            if let Some(picker) = state.picker.get() {
                picker.lock().unwrap().import_bitfield(&resume_bits);
            }
        }
        if rd.paused {
            state.is_paused.store(true, Ordering::Relaxed);
            state
                .status
                .store(TorrentStatus::Stopped as u8, Ordering::Relaxed);
        } else if rd.seed_mode
            || state.picker.get().is_none()
            || state.picker.get().unwrap().lock().unwrap().is_complete()
        {
            state
                .status
                .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        } else {
            state
                .status
                .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        }

        let state = Arc::new(state);
        let total_size = state.meta.total_size;
        let num_pieces = state.meta.num_pieces();
        let private = state.meta.private;
        self.skey_index
            .insert(crate::crypto::mse::sha1_combine(b"req2", &ih), ih);
        if !state.seed_mode {
            self.incomplete.insert(ih);
        }
        self.insert_counted(ih, state.clone());
        self.track_in_dht(state);
        self.bus.publish(crate::rpc::events::Event::TorrentAdded {
            info_hash: hex_encode(&ih),
            name: name.clone(),
            save_path: rd.save_path.clone(),
            total_size,
            num_pieces,
            private,
            seed_mode: rd.seed_mode,
        });
        if bitfield_unusable {
            self.note_startup_issue(
                &rd.info_hash,
                "bitfield_discarded",
                "the bitfield handed over with this torrent could not be used; it is adopted and \
                 rechecked against the disk"
                    .into(),
            );
        }
        // A check the source still owed travels with the record, as it does
        // across a restart: this side runs it.
        if bitfield_unusable || rd.recheck_pending {
            if tokio::runtime::Handle::try_current().is_ok() {
                if let Err(e) = self.recheck(&ih) {
                    warn!(
                        "[import] recheck of {} not started: {}",
                        &hex_encode(&ih)[..8],
                        e
                    );
                }
            } else {
                warn!(
                    "[import] {} needs a recheck and has no runtime to run it",
                    &hex_encode(&ih)[..8]
                );
            }
        }
        Ok((ih, name))
    }
}

/// Summarise the parts of a torrent's live state that are worth persisting.
///
/// Read straight off atomics plus one short lock on the picker, so this is
/// cheap enough to run for every torrent on every sweep -- which is the point:
/// it is what lets the sweep skip the ones that have not moved. The verified
/// piece count stands in for the bitfield itself, because the bitfield cannot
/// change without the count changing too, and comparing a u32 is free next to
/// exporting and comparing a multi-kilobyte bitfield per torrent.
/// What a record says about `seed_mode`: trusted whole on load, bitfield
/// unread. True only while nothing has been found missing -- a torrent whose
/// picker holds gaps (a recheck, a piece given back) must come back as the
/// download it is.
fn trusted_whole(t: &TorrentState) -> bool {
    t.seed_mode && t.is_whole()
}

fn fingerprint_of(t: &TorrentState) -> statedb::Fingerprint {
    statedb::Fingerprint {
        total_uploaded: t.total_uploaded.load(Ordering::Relaxed),
        total_downloaded: t.total_downloaded.load(Ordering::Relaxed),
        completed_time: t.completed_time.load(Ordering::Relaxed),
        num_have: t
            .picker
            .get()
            .map(|p| p.lock().unwrap().num_have())
            .unwrap_or(0),
        paused: t.is_paused.load(Ordering::Relaxed),
        seed_mode: t.seed_mode,
        // ⚠ HOURS, not seconds. The counter moves every second a torrent
        // seeds, so putting it in raw would mark all 300k dirty at every
        // sweep and undo the whole point of the fingerprint. Quantised, a
        // seeding torrent is rewritten once an hour. The cost is that a
        // restart loses up to an hour of credit -- an UNDER-count, which
        // delays a deletion rather than bringing it forward.
        seed_hours: t.seed_time_now(crate::torrent::meta::now_secs()) / 3600,
        up_limit: t.rate_limits().0,
        down_limit: t.rate_limits().1,
        data_lost: t.data_lost.load(Ordering::Relaxed),
        data_vol: t.data_vol.load(Ordering::Relaxed),
        recheck_pending: t.recheck_owed.load(Ordering::Relaxed),
        proofs: t.proofs.generation(),
        edits: edits_hash(t),
    }
}

/// A hash of what the immediate edits change and the counters above do not
/// see: tracker list, save path, download order, renamed files. It moves
/// only when one of them does, so it dirties no torrent on its own, but a
/// row that ever differs from memory in one of them is rewritten by the next
/// sweep. Costs a few hundred bytes of hashing per torrent per sweep.
fn edits_hash(t: &TorrentState) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.live_trackers.read().hash(&mut h);
    t.save_path.read().hash(&mut h);
    if let Some(o) = t.stored_download_order() {
        (o.sequential, o.first_last, &o.file_prio).hash(&mut h);
    }
    t.meta.renamed_files().hash(&mut h);
    t.is_seed_only().hash(&mut h);
    // Only when set: a torrent without one hashes as it always has, so the
    // upgrade dirties no row; drawing one rewrites the row at the next sweep.
    if t.has_own_peer_id() {
        t.own_peer_id_tail().hash(&mut h);
    }
    h.finish()
}

/// Lower-case hex of an info hash, in one allocation.
pub fn hex_encode(hash: &[u8; 20]) -> String {
    hex_encode_bytes(hash)
}

pub fn hex_decode(hex: &str) -> Result<InfoHash, String> {
    if hex.len() != 40 {
        return Err("info_hash must be 40 hex chars".into());
    }
    // Byte pairs, not `&str` slices: a slice that ends inside a multibyte
    // character panics, and 40 bytes can hold one.
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut hash = [0u8; 20];
    for (slot, p) in hash.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
        *slot = digit(p[0])
            .zip(digit(p[1]))
            .map(|(h, l)| h << 4 | l)
            .ok_or("invalid hex")?;
    }
    Ok(hash)
}

/// Lower-case hex of `bytes`, in one allocation: no `format!` per byte,
/// which was a String each, and this runs per torrent per pass in several
/// places.
pub fn hex_encode_bytes(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(char::from(DIGITS[usize::from(b >> 4)]));
        s.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    s
}

/// Is every piece already present in this resume bitfield?
///
/// Answered without building a `PiecePicker`, which is the whole point: the
/// picker is what we are trying not to allocate. A short or empty bitfield is
/// "not complete" -- the same conservative reading `import_bitfield` gives it.
/// Torrents that just finished downloading, waiting to be written to the store.
///
/// A completion used to update memory only and rely on the five-minute sweep.
/// Anything that stopped the engine inside that window -- a deploy, a crash,
/// an OOM -- lost the fact that the torrent was complete, and the next boot
/// re-downloaded every byte of it. The manager drains this and persists at
/// once.
/// Every piece present, in the bit order `bitfield_is_complete` reads.
fn full_bitfield(num_pieces: u32) -> Vec<u8> {
    let n = num_pieces as usize;
    if n == 0 {
        return Vec::new();
    }
    let mut bytes = vec![0xFFu8; n.div_ceil(8)];
    let rem = n % 8;
    if rem != 0 {
        if let Some(last) = bytes.last_mut() {
            *last = !((1u8 << (8 - rem)) - 1);
        }
    }
    bytes
}

fn bitfield_is_complete(bytes: &[u8], num_pieces: u32) -> bool {
    let n = num_pieces as usize;
    if n == 0 || bytes.is_empty() {
        return false;
    }
    for i in 0..n {
        let byte_idx = i / 8;
        let bit_idx = 7 - (i % 8);
        if byte_idx >= bytes.len() || (bytes[byte_idx] >> bit_idx) & 1 == 0 {
            return false;
        }
    }
    true
}

/// Read byte pairs, not `&str` slices: a slice that ends inside a multibyte
/// character panics. Anything that is not hex reads as no bitfield; the
/// loader sees a non-empty record that decodes to nothing and rechecks the
/// torrent against the disk.
fn hex_decode_bytes(hex: &str) -> Vec<u8> {
    let raw = hex.as_bytes();
    if !raw.len().is_multiple_of(2) {
        return Vec::new();
    }
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    raw.as_chunks::<2>()
        .0
        .iter()
        .map(|p| Some(digit(p[0])? << 4 | digit(p[1])?))
        .collect::<Option<Vec<u8>>>()
        .unwrap_or_default()
}

/// Why `rename_file` did not rename.
#[derive(Debug, Clone, PartialEq)]
pub enum RenameError {
    /// No such torrent.
    NotFound,
    /// The request is wrong whatever the torrent's state: a bad path, or a
    /// `from` that is not one of its files.
    Invalid(String),
    /// Right request, wrong moment or a clash with what is there.
    Conflict(String),
}

impl std::fmt::Display for RenameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenameError::NotFound => write!(f, "torrent not found"),
            RenameError::Invalid(m) | RenameError::Conflict(m) => write!(f, "{m}"),
        }
    }
}

/// A `/`-separated relative path of plain names, as a `PathBuf`; `None` for an
/// empty one, an absolute one, a `\`, or a segment that is not exactly one
/// plain name on this platform (empty, `.`, `..`, and on Windows `C:` or a
/// device name with a prefix, which would leave the save path).
pub fn clean_relative(p: &str) -> Option<std::path::PathBuf> {
    if p.is_empty() || p.contains('\\') || p.contains('\0') {
        return None;
    }
    let mut out = std::path::PathBuf::new();
    for seg in p.split('/') {
        let mut comps = std::path::Path::new(seg).components();
        match (comps.next(), comps.next()) {
            (Some(std::path::Component::Normal(n)), None) if n == std::ffi::OsStr::new(seg) => {}
            _ => return None,
        }
        out.push(seg);
    }
    Some(out)
}

/// Where a torrent's files are on disk, at its current save path.
fn data_files(t: &TorrentState) -> Vec<std::path::PathBuf> {
    let root = t.save_path.read().clone();
    (0..t.meta.files.len())
        .map(|i| t.meta.disk_path(&root, i))
        .collect()
}

/// Whether `f` is there and is anything but an empty file. A file that cannot
/// be looked at counts as holding something: it is not known to be empty.
/// A link is judged by what it leads to.
fn holds_bytes(f: &std::path::Path) -> bool {
    match std::fs::metadata(f) {
        Ok(m) => !m.is_file() || m.len() > 0,
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// For each file of the torrent, whether it is the torrent's own to delete:
/// listed as empty (the removal then checks that it is, `holds_bytes`), or
/// carrying at least one piece the torrent has verified. A torrent
/// with no piece map is whole (added with skip_checking, or loaded complete),
/// so every one of its files counts.
fn verified_files(t: &TorrentState) -> Vec<bool> {
    let plen = t.meta.piece_length as u64;
    let n = t.meta.num_pieces();
    let guard = t
        .picker
        .get()
        .map(|p| p.lock().unwrap_or_else(|e| e.into_inner()));
    t.meta
        .files
        .iter()
        .map(|f| {
            if f.length == 0 {
                return true;
            }
            let Some(p) = guard.as_ref() else {
                return true;
            };
            if plen == 0 {
                return false;
            }
            let first = (f.offset / plen) as u32;
            let last = ((f.offset + f.length - 1) / plen).min(n.saturating_sub(1) as u64) as u32;
            (first..=last).any(|i| p.has_piece(i))
        })
        .collect()
}

/// The folders a torrent removed with its data may leave empty.
struct LeftFolders {
    save: std::path::PathBuf,
    /// The torrent's own folders, below `save`: walked whole. More than one
    /// once files were renamed into another.
    own: Vec<std::path::PathBuf>,
    /// Folders below `save` that its files named, each looked at alone. Only
    /// for a torrent with no name (refused at the add, but one may have been
    /// held before that): its folder is the save path, which holds everything
    /// else too and is neither walked nor removed.
    named: std::collections::BTreeSet<std::path::PathBuf>,
}

impl LeftFolders {
    fn of(t: &TorrentState) -> Self {
        let mut left = Self {
            save: t.save_path.read().clone(),
            own: Vec::new(),
            named: Default::default(),
        };
        for i in 0..t.meta.files.len() {
            // A single-file torrent has no folder.
            let (Some(folder), rest) = t.meta.folder_split(i) else {
                continue;
            };
            if folder.components().next().is_none() {
                left.named.extend(
                    rest.ancestors()
                        .skip(1)
                        .filter(|d| !d.as_os_str().is_empty())
                        .map(|d| d.to_path_buf()),
                );
            } else if !left.own.contains(&folder) {
                left.own.push(folder);
            }
        }
        left
    }

    /// Remove those that are empty, deepest first. `remove_dir` only succeeds
    /// on an empty folder, so a foreign file keeps the ones above it.
    fn remove_empty(&self) {
        for folder in &self.own {
            remove_empty_dirs_recursive(&self.save.join(folder));
        }
        // A folder sorts before what it holds. One that is a link is left
        // alone, with everything behind it.
        let mut real: std::collections::BTreeSet<&std::path::Path> = Default::default();
        for d in &self.named {
            let at_top = d.components().count() == 1;
            if (at_top || d.parent().is_some_and(|above| real.contains(above)))
                && is_real_dir(&self.save.join(d))
            {
                real.insert(d);
            }
        }
        for d in real.iter().rev() {
            let _ = std::fs::remove_dir(self.save.join(d));
        }
    }
}

/// A real folder: a link, even to a folder, is not one (`Path::is_dir`
/// follows it).
fn is_real_dir(p: &std::path::Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir())
}

/// Walks the whole of `dir`: only for a folder that is a torrent's own, never
/// for a save path (see `LeftFolders`).
fn remove_empty_dirs_recursive(dir: &std::path::Path) {
    // A link is neither walked into nor removed.
    if !is_real_dir(dir) {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                remove_empty_dirs_recursive(&entry.path());
            }
        }
    }
    let _ = std::fs::remove_dir(dir);
}

/// Bounds how many rechecks hash the disk at once. Recheck is triggered per
/// add / per explicit request (never a boot-wide O(N) scan), but a burst of
/// re-adds could otherwise thrash the disk -- cap concurrent checks.
static RECHECK_SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();

fn recheck_sem() -> &'static Arc<Semaphore> {
    // Deux rechecks simultanes lisant leurs pieces une par une plafonnaient a
    // ~2 Mo/s sur un pool qui en sert 500. Reparer 573 torrents aurait pris des
    // milliers d heures. Reglable sans rebuild pour une campagne de reparation.
    sem_at(&RECHECK_SEM, &limits().torrents)
}

/// The semaphore in `cell`, made at the count `count` holds when it is first
/// asked for.
fn sem_at<'a>(
    cell: &'a OnceLock<Arc<Semaphore>>,
    count: &std::sync::atomic::AtomicUsize,
) -> &'a Arc<Semaphore> {
    cell.get_or_init(|| Arc::new(Semaphore::new(count.load(Ordering::SeqCst))))
}

/// Set the global count `count` holds to `to`, and the semaphore in `cell`
/// with it. The semaphore is made first, at the count it is then resized
/// from: made after the swap, it would start at `to` and be "resized" from a
/// count it never had (from no cap down to 8, that left it at 0).
fn set_count(cell: &OnceLock<Arc<Semaphore>>, count: &std::sync::atomic::AtomicUsize, to: usize) {
    let sem = sem_at(cell, count);
    let from = count.swap(to, Ordering::SeqCst);
    resize_sem(sem, from, to);
}

/// A positive whole number from the environment, if one is set.
fn env_count_opt(name: &str) -> Option<usize> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
}

/// The highest value any of the three recheck limits takes. A typo of 400
/// readers on one hard drive would make it seek for every read.
pub const RECHECK_LIMIT_MAX: usize = 64;

/// Checks reading one disk at once, and pieces each one has in flight, when
/// nothing sets them: by the kind of disk. On a hard drive more readers are
/// more seeks between them. Measured on USB drives holding ebooks and FLAC
/// albums: 32.7 MiB/s with four checks of sixteen pieces, 64 MiB/s with one
/// check of four; one check of eight read 54.6, of sixteen 51.5. An SSD has no
/// head to move and wants many reads at once. Measured on an NVMe drive
/// (Crucial P3) over FLAC albums, 256 KiB pieces: four checks of eight read
/// 1 510 to 1 760 MiB/s, four of sixteen 835 to 1 560, two of eight 1 130 to
/// 1 280, one of four 450 to 940.
const HDD_PER_DISK: usize = 1;
const HDD_PIECES: usize = 4;
const SSD_PER_DISK: usize = 4;
const SSD_PIECES: usize = 8;

/// The global count when nothing caps it: more turns than there are disks
/// to take them, so the per-disk locks alone decide.
const UNCAPPED: usize = 4096;

/// Checks reading at once across every disk: the config's when it sets one,
/// else `TYPHON_RECHECK_TORRENTS`, else no cap (0). Each disk is read by one
/// check at a time already (`recheck_per_disk`); a cap on top only made a
/// fifth disk wait while it sat idle. 1..=`RECHECK_LIMIT_MAX` caps it.
fn torrents_from(config: Option<usize>) -> usize {
    match config.or_else(|| env_count_opt("TYPHON_RECHECK_TORRENTS")) {
        None | Some(0) => UNCAPPED,
        Some(v) => v.min(RECHECK_LIMIT_MAX),
    }
}

/// A limit that can be left to the kind of disk: the config's, else the
/// environment's, else `None` (auto). 0 in the config is auto too, even with
/// the variable set, so the settings tab can always go back to it.
fn per_disk_from(config: Option<usize>, env: &str) -> Option<usize> {
    match config {
        Some(0) => None,
        Some(v) => Some(v),
        None => env_count_opt(env),
    }
    .map(|v| v.clamp(1, RECHECK_LIMIT_MAX))
}

/// The three recheck limits as they are now. They start from the environment
/// and change when the config is read or saved (`set_recheck_limits`).
/// 0 for `per_disk` and `pieces` is auto: by the kind of each disk.
struct RecheckLimits {
    /// Checks and proofs reading at once across every disk.
    torrents: std::sync::atomic::AtomicUsize,
    /// Checks and proofs reading one disk at once, 0 = auto.
    per_disk: std::sync::atomic::AtomicUsize,
    /// Pieces one check or proof reads at once, 0 = auto.
    pieces: std::sync::atomic::AtomicUsize,
}

fn limits() -> &'static RecheckLimits {
    static L: OnceLock<RecheckLimits> = OnceLock::new();
    L.get_or_init(|| RecheckLimits {
        torrents: torrents_from(None).into(),
        per_disk: per_disk_from(None, "TYPHON_RECHECK_PER_DISK")
            .unwrap_or(0)
            .into(),
        pieces: per_disk_from(None, "TYPHON_RECHECK_CONCURRENCY")
            .unwrap_or(0)
            .into(),
    })
}

/// Put the recheck limits of the config in force, now.
///
/// `[daemon] recheck_torrents`, `recheck_per_disk` and `recheck_pieces`;
/// `None` (the key is absent) falls back to `TYPHON_RECHECK_TORRENTS`,
/// `TYPHON_RECHECK_PER_DISK` and `TYPHON_RECHECK_CONCURRENCY`. Past that,
/// and for 0, the first is no cap and the last two are auto: by the kind of
/// each disk (`DiskKind`). A check already reading keeps its pieces in flight; the next
/// one reads at the new width. A lower count takes effect as running checks
/// end: none is cut short, and no new one starts until the count is under it.
pub fn set_recheck_limits(torrents: Option<usize>, per_disk: Option<usize>, pieces: Option<usize>) {
    let l = limits();
    l.pieces.store(
        per_disk_from(pieces, "TYPHON_RECHECK_CONCURRENCY").unwrap_or(0),
        Ordering::SeqCst,
    );
    set_count(&RECHECK_SEM, &l.torrents, torrents_from(torrents));
    // Under the map's lock: a disk asked for meanwhile is made at the new
    // count, not resized from a count it never had.
    let mut map = disk_map().lock().unwrap_or_else(|e| e.into_inner());
    l.per_disk.store(
        per_disk_from(per_disk, "TYPHON_RECHECK_PER_DISK").unwrap_or(0),
        Ordering::SeqCst,
    );
    for d in map.values_mut() {
        let to = d.kind.per_disk();
        resize_sem(&d.sem, d.count, to);
        d.count = to;
    }
}

/// Take a semaphore of `from` permits to `to`. Permits in use are not taken
/// back: what is free goes at once, the rest as its holders let go.
fn resize_sem(sem: &Arc<Semaphore>, from: usize, to: usize) {
    if to >= from {
        sem.add_permits(to - from);
        return;
    }
    let want = from - to;
    let left = want - sem.forget_permits(want);
    if left == 0 {
        return;
    }
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        // Off a runtime nothing is checking yet: only a test lands here.
        return;
    };
    let sem = sem.clone();
    rt.spawn(async move {
        if let Ok(p) = sem.acquire_many_owned(left as u32).await {
            p.forget();
        }
    });
}

/// What a disk is, as far as reading it back goes.
///
/// Linux says it in `/sys/block/<disk>/queue/rotational`. Anything it cannot
/// tell -- a device with no entry there, a filesystem with no block device of
/// its own (mergerfs, unRAID's shfs, ZFS, NFS, SMB, FUSE, btrfs over several
/// disks) -- is a hard drive: taken for an SSD, a hard drive loses half its
/// speed to seeks; taken for a hard drive, an SSD only reads less at once.
///
/// Windows and macOS are not asked: every disk there is a hard drive, and the
/// settings are the way to raise an SSD. Windows tells through
/// `IOCTL_STORAGE_QUERY_PROPERTY` (`StorageDeviceSeekPenaltyProperty`), which
/// needs a handle on the volume and FFI this crate does not carry. A USB
/// bridge may also report an SSD behind it as rotational: it is then read as
/// a hard drive, slower than it could be, never faster than it can take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiskKind {
    Hdd,
    Ssd,
}

impl DiskKind {
    /// Checks on this disk at once: the setting, else by kind.
    fn per_disk(self) -> usize {
        match limits().per_disk.load(Ordering::SeqCst) {
            0 if self == DiskKind::Ssd => SSD_PER_DISK,
            0 => HDD_PER_DISK,
            n => n,
        }
    }

    /// Pieces in flight for one check on this disk: the setting, else by kind.
    fn pieces(self) -> usize {
        match limits().pieces.load(Ordering::SeqCst) {
            0 if self == DiskKind::Ssd => SSD_PIECES,
            0 => HDD_PIECES,
            n => n,
        }
    }

    fn label(self) -> &'static str {
        match self {
            DiskKind::Hdd => "a hard drive (or not known)",
            DiskKind::Ssd => "an SSD",
        }
    }
}

/// The kind of the disk under `key` (see `disk_key`), and its name when the
/// OS gives one.
fn disk_kind(key: &str) -> (DiskKind, Option<String>) {
    #[cfg(target_os = "linux")]
    {
        if let Some(dev) = key.strip_prefix("dev:").and_then(|d| d.parse::<u64>().ok()) {
            // glibc's gnu_dev_major / gnu_dev_minor.
            let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
            let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
            return rotational_in(std::path::Path::new("/sys/dev/block"), major, minor);
        }
    }
    let _ = key;
    (DiskKind::Hdd, None)
}

/// What `<sys>/<major>:<minor>` says of the device: its own queue for a whole
/// disk, its parent's for a partition (`sdc1` has none, `sdc` has).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn rotational_in(sys: &std::path::Path, major: u64, minor: u64) -> (DiskKind, Option<String>) {
    if major == 0 {
        // No block device behind it: FUSE, NFS, ZFS, overlay, btrfs pool.
        return (DiskKind::Hdd, None);
    }
    let dev = sys.join(format!("{major}:{minor}"));
    let name = std::fs::canonicalize(&dev)
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
    for q in [
        dev.join("queue/rotational"),
        dev.join("../queue/rotational"),
    ] {
        if let Ok(v) = std::fs::read_to_string(&q) {
            let kind = if v.trim() == "0" {
                DiskKind::Ssd
            } else {
                DiskKind::Hdd
            };
            return (kind, name);
        }
    }
    (DiskKind::Hdd, name)
}

/// Pieces one check or proof reading the disk under `key` has in flight.
pub fn recheck_width_for(key: &str) -> usize {
    let map = disk_map().lock().unwrap_or_else(|e| e.into_inner());
    match map.get(key) {
        Some(d) => d.kind.pieces(),
        None => {
            drop(map);
            disk_entry(key).1.pieces()
        }
    }
}

/// A turn on the disk under `key` (see `disk_key`), taken without waiting.
/// Whatever reads a whole torrent back from disk besides a recheck (the
/// path-claim proof) takes one before its slot of the recheck limit, in that
/// order, as a recheck does.
pub fn try_disk_slot(key: &str) -> Option<tokio::sync::OwnedSemaphorePermit> {
    disk_sem(key).try_acquire_owned().ok()
}

/// `try_disk_slot`, waited for.
pub async fn disk_slot(key: &str) -> tokio::sync::OwnedSemaphorePermit {
    disk_sem(key)
        .acquire_owned()
        .await
        .expect("a disk semaphore is never closed")
}

/// One disk's lock, what the disk is, and how many turns the lock has now.
struct DiskLock {
    sem: Arc<Semaphore>,
    kind: DiskKind,
    count: usize,
}

type DiskMap = std::sync::Mutex<std::collections::HashMap<String, DiskLock>>;

fn disk_map() -> &'static DiskMap {
    static S: OnceLock<DiskMap> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// The lock for one disk, made the first time that disk is asked for.
fn disk_sem(key: &str) -> Arc<Semaphore> {
    disk_entry(key).0
}

/// The lock and kind of one disk, made the first time it is asked for. The
/// kind is read once (a few bytes of /sys), outside the map's lock, and said
/// once in the log so a wrong guess can be seen and overridden.
fn disk_entry(key: &str) -> (Arc<Semaphore>, DiskKind) {
    {
        let map = disk_map().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(d) = map.get(key) {
            return (d.sem.clone(), d.kind);
        }
    }
    let (kind, name) = disk_kind(key);
    let mut map = disk_map().lock().unwrap_or_else(|e| e.into_inner());
    let d = map.entry(key.to_string()).or_insert_with(|| {
        let count = kind.per_disk();
        info!(
            "[recheck] disk {key}{} is {}: {count} check(s) at once, {} pieces each",
            name.map(|n| format!(" ({n})")).unwrap_or_default(),
            kind.label(),
            kind.pieces()
        );
        DiskLock {
            sem: Arc::new(Semaphore::new(count)),
            kind,
            count,
        }
    });
    (d.sem.clone(), d.kind)
}

/// Checks the disk under `key` lets read at once now: 1 for a hard drive,
/// 4 for an SSD on Linux (by `/sys`), and whatever the limit was set to.
pub fn disk_count(key: &str) -> usize {
    disk_entry(key);
    disk_map().lock().unwrap().get(key).map_or(0, |d| d.count)
}

/// Which disk a path is on, as far as the OS says.
///
/// The nearest part of the path that exists is asked: a torrent whose files
/// are not there yet is still checked on the disk that will hold them. On
/// Unix this is the device number, so two folders of one filesystem share a
/// key, and a container's bind mounts of different drives do not. Two
/// partitions of one physical drive are two keys: the OS gives no cheap way
/// to tell. Elsewhere the drive letter or share stands in.
pub fn disk_key(path: &std::path::Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        for p in path.ancestors() {
            if let Ok(m) = std::fs::metadata(p) {
                return format!("dev:{}", m.dev());
            }
        }
    }
    match path.components().next() {
        Some(std::path::Component::Prefix(p)) => {
            format!("root:{}", p.as_os_str().to_string_lossy().to_lowercase())
        }
        _ => "root:/".to_string(),
    }
}

/// What `TorrentManager::check_volumes` did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct VolumeCheck {
    /// Torrents parked because their disk is not mounted.
    pub parked: usize,
    /// Parks lifted because their disk is back.
    pub lifted: usize,
    /// Of those, the torrents that owe a check (`park_if_offline`): the
    /// caller runs them (`run_owed_checks`), from the async runtime.
    pub owed: Vec<InfoHash>,
}

/// Where a torrent's first non-empty file is, or its save path.
fn first_file_path(t: &TorrentState) -> std::path::PathBuf {
    let save_path = t.save_path.read().clone();
    t.meta
        .files
        .iter()
        .position(|f| f.length > 0)
        .map(|i| t.meta.disk_path(&save_path, i))
        .unwrap_or(save_path)
}

/// The disk a torrent's data is read from: where its first non-empty file
/// is, or its save path.
fn torrent_disk_key(t: &TorrentState) -> String {
    let save_path = t.save_path.read().clone();
    let first = t
        .meta
        .files
        .iter()
        .position(|f| f.length > 0)
        .map(|i| t.meta.disk_path(&save_path, i))
        .unwrap_or(save_path);
    disk_key(&first)
}

/// A slot of the recheck limit, taken without waiting, or `None` when every
/// slot is in use. For a caller that is not async and wants to say it waits.
pub fn try_recheck_slot() -> Option<tokio::sync::SemaphorePermit<'static>> {
    recheck_sem().try_acquire().ok()
}

/// A slot of the recheck limit, waited for. Whatever reads a whole torrent
/// back from disk besides a recheck (the path-claim proof) takes one, so the
/// two together never go over `recheck_torrents`. The holder must not
/// wait for a recheck while it holds it: a recheck needs a slot of its own.
pub async fn recheck_slot() -> tokio::sync::SemaphorePermit<'static> {
    recheck_sem()
        .acquire()
        .await
        .expect("the recheck semaphore is never closed")
}

/// What `TorrentManager::recheck_file` checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileCheck {
    /// The file's pieces only.
    File,
    /// Every piece: what the others hold was not known.
    Torrent,
}

/// The pieces a check of one file reads (`TorrentManager::recheck_file`).
#[derive(Debug, Clone)]
struct FileScope {
    /// The file's index in the torrent.
    file: usize,
    /// Its pieces, those it shares with a neighbour included.
    pieces: std::ops::Range<u32>,
    /// The torrent had no piece map and is a seed: the pieces outside the
    /// file are held when the verdict makes one.
    held_outside: bool,
}

/// Why a seed_mode torrent cannot be what it claims, or None when every file
/// is on disk at its declared size.
///
/// Presence and size only: reading the bytes is the recheck that skip_checking
/// exists to skip. A zero-length file is not looked for -- no piece depends on
/// it, and several clients never create one.
fn seed_mode_data_absent(t: &TorrentState) -> Option<String> {
    let save_path = t.save_path.read().clone();
    for (i, f) in t
        .meta
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| f.length > 0)
    {
        let full = t.meta.disk_path(&save_path, i);
        match std::fs::metadata(&full) {
            Ok(m) if m.is_file() && m.len() == f.length => {}
            Ok(m) if m.is_file() => {
                return Some(format!(
                    "skip_checking: wrong size for {}: {} bytes on disk, {} expected",
                    full.display(),
                    m.len(),
                    f.length
                ))
            }
            Ok(_) => return Some(format!("skip_checking: not a file: {}", full.display())),
            Err(e) => {
                return Some(format!(
                    "skip_checking: missing file {}: {e}",
                    full.display()
                ))
            }
        }
    }
    None
}

impl TorrentManager {
    /// True if the torrent's first file already exists on disk at its
    /// save_path. Cheap gate for auto-recheck: a fresh download with no data
    /// on disk returns false and skips the (all-miss) check.
    /// True when AT LEAST ONE of the torrent's files is present on disk.
    ///
    /// This used to probe files[0] alone, which was wrong in the exact case it
    /// mattered: a partial download very often lacks precisely the first file
    /// (priority set to zero, or a non-sequential order that never reached
    /// it). The probe then answered "nothing on disk" for a torrent holding
    /// most of its data, the recheck was skipped, and every piece was
    /// re-downloaded over bytes that were already there. Measured on a
    /// three-file torrent with two files present: 67% when the missing one was
    /// last, 0% when it was first.
    ///
    /// Short-circuits on the first hit, so the common case costs one stat.
    pub fn any_file_exists(&self, info_hash: &InfoHash) -> bool {
        let t = match self.get(info_hash) {
            Some(t) => t,
            None => return false,
        };
        let save_path = t.save_path.read().clone();
        (0..t.meta.files.len()).any(|i| t.meta.disk_path(&save_path, i).exists())
    }

    /// Hash-check data already on disk and populate the picker with the pieces
    /// that verify. Runs in the background: the torrent shows status Checking
    /// until done, then Seeding (all pieces valid) or Downloading (the picker
    /// fetches whatever did not verify). Requires a picker (download-mode add);
    /// a seed_mode torrent has none and is rejected -- its data is trusted by
    /// explicit skip_checking, which stays the trust-fast path.
    pub fn recheck(self: &Arc<Self>, info_hash: &InfoHash) -> Result<(), String> {
        self.recheck_knowing(info_hash, Vec::new())
    }

    /// `recheck`, counting `known` as verified without reading it again.
    ///
    /// For the proof of a torrent sharing files with another
    /// (`pathclaim`): it has just read those pieces from the very files this
    /// torrent reads, and hashed them against this torrent's own table, so
    /// the recheck that follows it read them a second time for the same
    /// verdict -- on a cross-seed add, most of the torrent. Every other piece
    /// is read as usual. A piece past the end is ignored. Ignored as a whole
    /// when a check of this torrent is already under way: that one reads
    /// everything anyway.
    pub fn recheck_knowing(
        self: &Arc<Self>,
        info_hash: &InfoHash,
        known: Vec<u32>,
    ) -> Result<(), String> {
        self.start_check(info_hash, known, None).map(|_| ())
    }

    /// Hash-check one file of a torrent: its pieces only, the verdict on every
    /// other piece left as it was. For one file that shows 0 % (an episode of
    /// a season), where a recheck of the torrent read every other file again.
    ///
    /// A piece that `file` shares with its neighbour is read whole, the
    /// neighbour's bytes with it: it is the piece that is hashed, and it is
    /// good only if both ends are. One that fails is fetched again, which
    /// writes the neighbour's end too.
    ///
    /// The whole torrent is checked instead (`FileCheck::Torrent`) when what
    /// the pieces outside the file hold is not known: no piece map on a
    /// torrent that is not a seed, or a check of the torrent still owed
    /// (`recheck_pending`). A check of this file or of the torrent already
    /// under way is this one. A check of another file is refused: it would
    /// leave this one unread.
    pub fn recheck_file(
        self: &Arc<Self>,
        info_hash: &InfoHash,
        file: usize,
    ) -> Result<FileCheck, String> {
        let t = self.get(info_hash).ok_or("torrent not found")?;
        let f = t
            .meta
            .files
            .get(file)
            .ok_or_else(|| format!("this torrent has no file {file}"))?;
        if f.length == 0 {
            return Err("an empty file holds no piece to check".into());
        }
        let pl = u64::from(t.meta.piece_length.max(1));
        let first = u32::try_from(f.offset / pl).map_err(|_| "file past the last piece")?;
        let last = u32::try_from((f.offset + f.length - 1) / pl)
            .map_err(|_| "file past the last piece")?;
        let pieces = first..last.saturating_add(1).min(t.meta.num_pieces());
        if pieces.is_empty() {
            return Err("file past the last piece".into());
        }
        let held_outside = t.picker.get().is_none();
        if t.recheck_owed.load(Ordering::SeqCst)
            || (held_outside && crate::rpc::dispatch::torrent_core(&t).progress < 1.0)
        {
            self.recheck(info_hash)?;
            return Ok(FileCheck::Torrent);
        }
        self.start_check(
            info_hash,
            Vec::new(),
            Some(FileScope {
                file,
                pieces,
                held_outside,
            }),
        )
    }

    /// `recheck_knowing`, of every piece (`scope` `None`) or of one file's.
    /// What it checks: the torrent for `scope` `None`, else see
    /// `recheck_file`.
    fn start_check(
        self: &Arc<Self>,
        info_hash: &InfoHash,
        known: Vec<u32>,
        scope: Option<FileScope>,
    ) -> Result<FileCheck, String> {
        let t = self.get(info_hash).ok_or("torrent not found")?;
        let whole = 0..t.meta.num_pieces();
        let asked = scope.as_ref().map_or(whole.clone(), |s| s.pieces.clone());
        let checks = if scope.is_some() {
            FileCheck::File
        } else {
            FileCheck::Torrent
        };
        let (carried, gen) = {
            // Under the lock a check ends under (it lets go of `rechecking`
            // and its scope there): the one under way, if any, is read and
            // taken over in one step. Read before the lock, a check ending
            // in between left this one dropped, or running beside a second.
            let _publish = t.check_publish();
            // One at a time per torrent: the one under way reads the files as
            // they are now anyway -- unless it reads one file only and this
            // one is of the torrent. That one is called off as a stop would,
            // and this one takes its place: its verdict covers the file too.
            if t.rechecking.swap(true, Ordering::SeqCst) {
                let running = t.recheck_scope().unwrap_or_else(|| whole.clone());
                if running != whole && scope.is_none() {
                    t.check_gen.fetch_add(1, Ordering::SeqCst);
                    t.end_recheck_progress();
                } else if running == whole {
                    return Ok(FileCheck::Torrent);
                } else if running.start > asked.start || running.end < asked.end {
                    return Err(
                        "a check of another file of this torrent is under way: recheck this one once it ends"
                            .into(),
                    );
                } else {
                    return Ok(FileCheck::File);
                }
            }
            // Known from now: the Content tab tells the file a waiting check
            // is for from the others.
            t.begin_recheck_progress_of(asked);
            t.check_verdict_in.store(false, Ordering::SeqCst);
            // Owed until its verdict, and noted with the generation in the
            // same step: a stop (`cancel_check`) takes this lock, so it lands
            // wholly before (this check then starts from the generation it
            // left, `rechecking` set anew) or wholly after (it calls this
            // check off and clears the mark). Read outside the lock, a stop
            // in between was ignored and its `rechecking` clear let a second
            // check start beside this one. A check of one file is not owed:
            // a restart in its wait loses it with nothing changed.
            let carried = scope.is_none() && t.recheck_owed.swap(true, Ordering::SeqCst);
            // Noted now: a stop asked while this check waits for its disk, or
            // while it reads, calls it off (`cancel_check`).
            (carried, t.check_gen.load(Ordering::SeqCst))
        };
        // Written down now: the check may wait hours behind the others, and a
        // restart in that wait must not find a record that says only "nothing
        // held" (`recheck_pending`). Only when it was not owed already: a
        // start or an adoption that runs a check left pending finds the mark
        // in the record it just read, and that check is `carried`. Written off
        // this task and in batches (`queue_mark_write`), outside the lock.
        if scope.is_none() && !carried {
            self.queue_mark_write(*info_hash);
        }
        // The fault the torrent shows is cleared by the verdict
        // (`run_recheck`), not here: a check a stop calls off must leave it,
        // as it leaves the pieces.
        // A torrent in error told its trackers `stopped` (or owes it) and the
        // announcer will not look at it again for half an hour. If this
        // recheck brings it back, that wait is not its own.
        let was_error = t.status.load(Ordering::Relaxed) == TorrentStatus::Error as u8;
        if !t.is_paused.load(Ordering::Relaxed) {
            t.status
                .store(TorrentStatus::Checking as u8, Ordering::Relaxed);
        }
        let mgr = self.clone();
        let ih = *info_hash;
        // Shown waiting for its turn from now, not "Checking 0 %", until both
        // locks below are taken.
        let waiting = t.wait_for_check();
        tokio::spawn(async move {
            // The disk first, then the global cap: a check waiting for a busy
            // disk must not hold a slot another disk could use. A stat on a
            // slow drive blocks, so it goes to the blocking pool.
            let key = {
                let t = t.clone();
                tokio::task::spawn_blocking(move || torrent_disk_key(&t))
                    .await
                    .unwrap_or_default()
            };
            let _disk = disk_sem(&key).acquire_owned().await;
            let _permit = recheck_sem().acquire().await;
            drop(waiting);
            let width = recheck_width_for(&key);
            // Stopped while it waited: nothing read, nothing to undo, and
            // the flags are the stop's (and maybe a newer check's) now.
            if t.check_gen.load(Ordering::SeqCst) != gen {
                return;
            }
            // Carried over, on a disk that is not there: parked, pieces and
            // mark kept, no verdict (`park_if_offline`).
            if carried {
                let offline = {
                    let t = t.clone();
                    tokio::task::spawn_blocking(move || t.park_if_offline())
                        .await
                        .unwrap_or(false)
                };
                if offline {
                    let _publish = t.check_publish();
                    if t.check_gen.load(Ordering::SeqCst) != gen {
                        return;
                    }
                    t.status.store(
                        if t.is_paused.load(Ordering::Relaxed) {
                            TorrentStatus::Stopped as u8
                        } else {
                            TorrentStatus::Error as u8
                        },
                        Ordering::Relaxed,
                    );
                    t.end_recheck_progress();
                    t.rechecking.store(false, Ordering::SeqCst);
                    return;
                }
            }
            mgr.run_check(ih, t.clone(), gen, width, known, scope).await;
            let announce = {
                // A stop landing here would have its departure taken back by
                // the `started` below: it waits, or is seen.
                let _publish = t.check_publish();
                if t.check_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                let mut announce = false;
                if was_error {
                    let back = t.status.load(Ordering::Relaxed);
                    if back == TorrentStatus::Downloading as u8
                        || back == TorrentStatus::Seeding as u8
                    {
                        // Same as a resume: a new announce session, `started`
                        // to every tracker, no departure left over, and the
                        // announcer asked to go now.
                        t.pending_announce_event.fetch_and(
                            !crate::torrent::meta::ANNOUNCE_EVENT_STOPPED,
                            Ordering::Relaxed,
                        );
                        t.begin_announce_session();
                        announce = true;
                    }
                }
                // The counter goes first: a reader seeing `rechecking` false
                // must not find a figure left over from this check.
                t.end_recheck_progress();
                t.rechecking.store(false, Ordering::SeqCst);
                announce
            };
            if announce {
                mgr.announce_soon(&ih);
            }
        });
        Ok(checks)
    }

    /// Called off by a stop since `gen` was noted.
    fn check_called_off(t: &TorrentState, gen: u64) -> bool {
        t.check_gen.load(Ordering::SeqCst) != gen
    }

    /// The torrent's picker, made if it has none.
    ///
    /// A seed_mode torrent has no picker (data trusted; no bitfield -> cheap at
    /// scale). A recheck makes an all-missing one to install its verdict in.
    /// Only rechecked torrents pay for a picker; download.rs gates piece
    /// requests on picker presence, so a recheck that finds missing/corrupt
    /// pieces will refetch them. Made only once the verdict is in hand: a
    /// check called off by a stop must not leave a seed with an empty picker,
    /// which would read as 0 % and download everything on the next start.
    fn picker_for_verdict(
        &self,
        t: &TorrentState,
    ) -> Arc<std::sync::Mutex<crate::torrent::piece_picker::PiecePicker>> {
        let mut created = false;
        let p = t
            .picker
            .get_or_init(|| {
                created = true;
                Arc::new(std::sync::Mutex::new(
                    crate::torrent::piece_picker::PiecePicker::new(t.meta.num_pieces()),
                ))
            })
            .clone();
        // A new picker starts with no order: give it the torrent's, in case
        // the recheck finds pieces to fetch.
        if created {
            p.lock().unwrap().attach_mem(self.piece_mem.clone());
            t.apply_download_order();
        }
        p
    }

    /// `gen` is `check_gen` when the check was asked: a stop that lands
    /// between the queue and the first read still calls it off.
    /// `width` is how many pieces are read at once: the disk's
    /// (`recheck_width_for`).
    #[cfg(test)]
    async fn run_recheck(&self, ih: InfoHash, t: Arc<TorrentState>, gen: u64, width: usize) {
        self.run_check(ih, t, gen, width, Vec::new(), None).await
    }

    /// `run_recheck`, with the pieces `recheck_knowing` was told are good:
    /// counted as read and verified, and not read. With a `scope`, only the
    /// pieces of that file are read and judged.
    async fn run_check(
        &self,
        ih: InfoHash,
        t: Arc<TorrentState>,
        gen: u64,
        width: usize,
        known: Vec<u32>,
        scope: Option<FileScope>,
    ) {
        let num_pieces = t.meta.num_pieces();
        let pieces = scope.as_ref().map_or(0..num_pieces, |s| s.pieces.clone());
        let known: Arc<std::collections::HashSet<u32>> =
            Arc::new(known.into_iter().filter(|p| *p < num_pieces).collect());
        // Read the files as they are now: a handle cached before the recheck
        // may be on a file the user has since replaced under the same name.
        crate::disk::evict_fds(&data_files(&t));
        t.forget_cached_reads();
        t.forget_write_verdicts();
        // Recheck is authoritative, but it must not publish a verdict it does
        // not have yet. Clearing the live picker up front left the torrent at
        // 0% for the entire scan, and the five-minute state sweep -- whose
        // dirty check is num_have -- persisted that empty bitfield within
        // minutes. A 160 GiB torrent takes hours to verify, so any restart in
        // that window resurrected a complete torrent as 0% and re-downloaded
        // data already sitting on disk. Verify into a local set and install it
        // in one critical section once the verdict is final.
        // Une piece a la fois laissait le disque a l arret entre deux lectures :
        // mesure a 0,5 piece/s (~2 Mo/s) la ou le pool en sert plusieurs
        // centaines. Les lectures partent en parallele, le hachage suit, et
        // c est le disque qui redevient le facteur limitant.
        let unreadable: Arc<std::sync::Mutex<Option<String>>> =
            Arc::new(std::sync::Mutex::new(None));
        t.begin_recheck_progress_of(pieces.clone());
        let scan = futures::stream::iter(pieces.clone())
            .map(|piece| {
                let t = t.clone();
                let unreadable = unreadable.clone();
                let known = known.clone();
                async move {
                    if t.is_removed.load(Ordering::Relaxed) || Self::check_called_off(&t, gen) {
                        return None;
                    }
                    // Counted when the read ends, whatever its verdict: this
                    // is how far the check has got, not how much was good.
                    // Not once a stop has called the check off: the stop
                    // zeroed the figure, and a read finishing after it would
                    // leave one on a torrent no longer checking.
                    struct Counted(Arc<TorrentState>, u64, u32);
                    impl Drop for Counted {
                        fn drop(&mut self) {
                            if !TorrentManager::check_called_off(&self.0, self.1) {
                                self.0.recheck_done.fetch_add(1, Ordering::Relaxed);
                                self.0.mark_rechecked(self.2);
                            }
                        }
                    }
                    let _counted = Counted(t.clone(), gen, piece);
                    if known.contains(&piece) {
                        return Some(piece);
                    }
                    // No hash table -> we cannot say this piece is good. Leave
                    // the have bit clear; the recheck reports the torrent
                    // incomplete rather than blessing unverified data.
                    // SHA-1 for v1 and hybrids, the merkle root for v2.
                    match crate::disk::read_piece_on_disk(&t, piece).await {
                        crate::disk::PieceRead::Checked(true) => Some(piece),
                        crate::disk::PieceRead::Unreadable(why) => {
                            unreadable.lock().unwrap().get_or_insert(why);
                            None
                        }
                        _ => None,
                    }
                }
            })
            .buffer_unordered(width)
            .filter_map(|r| async move { r })
            .collect::<Vec<u32>>();
        // The files' dates before the first read: a file changed while it is
        // read no longer has the one its pieces are proven against.
        let scan = {
            let (t, pieces) = (t.clone(), pieces.clone());
            async move {
                let stamps =
                    tokio::task::spawn_blocking(move || proof::stamps_for(&t, pieces)).await;
                (stamps.unwrap_or_default(), scan.await)
            }
        };
        // A stop leaves at once, not when the reads in flight end: those
        // could be stuck on a slow disk, and the check holds that disk's
        // turn until it returns. Reads already handed to the blocking pool
        // finish in the background; their results go nowhere.
        let called_off = async {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                if t.is_removed.load(Ordering::Relaxed) || Self::check_called_off(&t, gen) {
                    return;
                }
            }
        };
        let scanned = tokio::select! {
            v = scan => Some(v),
            _ = called_off => None,
        };
        let removed = || t.is_removed.load(Ordering::Relaxed);
        // Stopped mid-check: the pieces not read are no verdict. What the
        // torrent held before stays, as for a removal.
        let off = |t: &TorrentState| {
            if Self::check_called_off(t, gen) {
                info!(
                    "[recheck] {} called off by a stop, nothing changed",
                    &hex_encode(&ih)[..8]
                );
                return true;
            }
            false
        };
        let Some((stamps, mut verified)) = scanned else {
            if !removed() {
                off(&t);
            }
            return;
        };
        if removed() || off(&t) {
            return;
        }
        // Looked at before the verdict is published, so that no stat of a
        // slow disk is made while a stop waits for it.
        let absent = match &scope {
            _ if !verified.is_empty() => Vec::new(),
            None => t.files_not_on_disk(),
            Some(s) => {
                let root = t.save_path.read().clone();
                if t.meta.disk_path(&root, s.file).exists() {
                    Vec::new()
                } else {
                    vec![t.meta.disk_rel(s.file)]
                }
            }
        };
        // From the last look at `check_gen` to the record written: a stop
        // lands before (nothing is published) or after (it finds the verdict
        // finished, and its state is set over it).
        let publish = t.check_publish();
        if removed() {
            return; // torrent removed mid-check -> do not publish a verdict
        }
        if off(&t) {
            return;
        }
        // The verdict is published from here to the end of this section, the
        // lock held: a start that comes after it (`start_torrent`) is no
        // longer held back by the check, whatever `rechecking` still says.
        t.check_verdict_in.store(true, Ordering::SeqCst);
        // A recheck is somebody saying the underlying problem is dealt with.
        // Without this the torrent came back working and went on displaying
        // the fault it no longer had. Here, not when the check starts: a
        // check called off keeps the fault as well as the pieces.
        t.clear_error();
        // The disk refused a read: that is no verdict on the pieces. Clearing
        // them and writing the result down would turn a fault of the volume
        // into a torrent at 0%, and lose the record of what had been
        // downloaded. Keep what was known, say what happened, and leave the
        // way back to a recheck once the volume reads again.
        let unreadable = unreadable.lock().unwrap().take();
        if let Some(why) = unreadable {
            if t.is_paused.load(Ordering::Relaxed) {
                t.status
                    .store(TorrentStatus::Stopped as u8, Ordering::Relaxed);
            } else {
                t.status
                    .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
                t.mark_error(&format!(
                    "cannot read the data: {why}. Check the volume is mounted and readable, then recheck this torrent"
                ));
            }
            warn!(
                "[recheck] {} not verified: the disk could not be read: {why}",
                &hex_encode(&ih)[..8]
            );
            return;
        }
        verified.sort_unstable();
        let read = verified.len() as u32;
        // Nothing verified because nothing was where it was looked for: the
        // verdict is the same -- no piece held -- but a check that ends in a
        // second says nothing about WHY, and the files are often only a folder
        // up. Say how many were not there, in the log and on the torrent.
        if read == 0 && scope.is_some() {
            if let Some(file) = absent.first() {
                let file = file.to_string_lossy().replace('\\', "/");
                let save = t.save_path.read().to_string_lossy().into_owned();
                warn!(
                    "[recheck] {} file {file} verified 0/{} pieces: not on disk at the expected place under {save}",
                    &hex_encode(&ih)[..8],
                    pieces.len(),
                );
                t.set_recheck_note(&format!(
                    "cannot find the data: {file} is not on disk at the expected place under {save}. \
                     Put it there or move the torrent to where it is, then recheck it",
                ));
            }
        } else if read == 0 {
            if let Some(first) = absent.first() {
                let first = first.to_string_lossy().replace('\\', "/");
                let save = t.save_path.read().to_string_lossy().into_owned();
                warn!(
                    "[recheck] {} verified 0/{} pieces: {} of {} file(s) not on disk at the expected place under {save} (first: {first})",
                    &hex_encode(&ih)[..8],
                    num_pieces,
                    absent.len(),
                    t.meta.files.len(),
                );
                t.set_recheck_note(&format!(
                    "cannot find the data: {} of {} file(s) are not on disk at the expected place under {save} (first: {first}). \
                     Put them there or move the torrent to where they are, then recheck this torrent",
                    absent.len(),
                    t.meta.files.len(),
                ));
            }
        }
        // `lost`: held before and not any more, for the peers that were offered
        // them. `found`: a piece they had been told was gone.
        let (have, lost, found) = {
            let fresh = t.picker.get().is_none();
            let picker = self.picker_for_verdict(&t);
            let mut p = picker.lock().unwrap();
            // A seed with no piece map was offering every piece.
            let before = if fresh {
                vec![true; num_pieces as usize]
            } else {
                p.held()
            };
            match &scope {
                None => p.reset_have(),
                Some(s) => {
                    // A seed with no piece map holds every piece: those the
                    // check did not read stay held.
                    if fresh && s.held_outside {
                        for piece in (0..num_pieces).filter(|i| !s.pieces.contains(i)) {
                            p.set_have(piece);
                        }
                    }
                    for piece in s.pieces.clone() {
                        p.clear_have(piece);
                    }
                }
            }
            let mut found = false;
            for piece in &verified {
                found |= p.set_have(*piece);
            }
            let lost: Vec<u32> = (0..num_pieces)
                .filter(|&i| before[i as usize] && !p.has_piece(i))
                .collect();
            (p.num_have(), lost, found)
        };

        // Those this check read itself: a piece it was told is good was not
        // read here, and is checked before it is sent.
        let read_here: Vec<u32> = verified
            .iter()
            .copied()
            .filter(|p| !known.contains(p))
            .collect();
        t.proofs
            .rechecked(&t.meta, pieces.clone(), &read_here, &stamps);

        // Pieces found where they were looked for: the filesystem they are
        // on is the one to tell an unmounted disk by (see `data_vol`).
        if read > 0 {
            let t = t.clone();
            tokio::task::spawn_blocking(move || t.note_data_vol_of_files());
        }

        let complete = num_pieces > 0 && have >= num_pieces;
        if t.is_paused.load(Ordering::Relaxed) {
            t.status
                .store(TorrentStatus::Stopped as u8, Ordering::Relaxed);
        } else if complete {
            if t.completed_time.load(Ordering::Relaxed) == 0 {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64;
                t.completed_time.store(now, Ordering::Relaxed);
            }
            t.status
                .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
            // The recheck was the only reader; a seeder needs no hashes.
            t.release_piece_hashes();
            t.release_have_tx();
        } else {
            // Still incomplete: the download path is about to verify every
            // piece it pulls, so the table stays loaded.
            t.status
                .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
            if t.completed_time.load(Ordering::Relaxed) == 0 && t.selection_done() {
                t.completed_time
                    .store(crate::torrent::meta::now_secs(), Ordering::Relaxed);
            }
            t.fold_seed_time(crate::torrent::meta::now_secs());
        }
        // A seed until this verdict was not in the index of what is still to
        // be fetched. Stopped too: the index is a superset.
        if !complete {
            self.incomplete.insert(ih);
        }

        t.report_lost(&lost);
        if found {
            t.wake_sessions();
        }

        // Persist the verified bitfield so a restart does not re-check from
        // scratch (mirrors the resume written at add / on piece completion).
        // The verdict is in: nothing is owed any more, in the same write.
        // A check of one file owes nothing and settles nothing owed.
        if scope.is_none() {
            t.recheck_owed.store(false, Ordering::Relaxed);
        }
        let _ = self.try_persist_live(&ih);
        drop(publish);
        let outcome = if complete { "seeding" } else { "downloading" };
        match &scope {
            None => info!(
                "[recheck] {} verified {}/{} pieces -> {outcome}",
                &hex_encode(&ih)[..8],
                have,
                num_pieces,
            ),
            Some(s) => info!(
                "[recheck] {} file {} verified {}/{} of its pieces, {}/{} held -> {outcome}",
                &hex_encode(&ih)[..8],
                s.file,
                read,
                s.pieces.len(),
                have,
                num_pieces,
            ),
        }
    }
}

/// Does a resume record agree with the .torrent it points at?
///
/// An empty key is a record written before the field existed: there is nothing
/// to disagree with, so it is trusted. Anything else must match the hash the
/// file actually parses to.
fn record_matches_file(record_hash: &str, file_hash: &InfoHash) -> bool {
    record_hash.is_empty() || record_hash.eq_ignore_ascii_case(&hex_encode(file_hash))
}

/// The folder an engine keeps its state in, from its resume folder: the
/// resume folder's parent.
pub fn state_dir_of(resume_dir: &str) -> std::path::PathBuf {
    std::path::Path::new(resume_dir)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf()
}

#[cfg(test)]
mod state_dir_tests {
    use super::state_dir_of;
    use std::path::PathBuf;

    /// A resume folder named alone (a data folder left empty) still names a
    /// folder: the current one, which `canonicalize` resolves. An empty path
    /// would resolve to nothing, and the state folder would fall out of the
    /// folders the API may not name.
    #[test]
    fn a_resume_folder_with_no_parent_keeps_the_current_folder_as_state() {
        assert_eq!(state_dir_of("resume"), PathBuf::from("."));
        assert_eq!(state_dir_of("data/resume"), PathBuf::from("data"));
        assert_eq!(
            state_dir_of("/srv/hydra/resume"),
            PathBuf::from("/srv/hydra")
        );
        assert!(std::fs::canonicalize(state_dir_of("resume")).is_ok());
    }
}

#[cfg(test)]
mod resume_identity_tests {
    use super::record_matches_file;

    fn hash(byte: u8) -> [u8; 20] {
        [byte; 20]
    }

    /// The case this exists to stop. A record keyed A pointing at a file that
    /// parses to B used to restore B -- under a hash no database had ever
    /// heard of, so it could not be deleted, could not be shown, and came back
    /// at every start. Remove the check and this test fails.
    #[test]
    fn a_record_pointing_at_another_torrent_is_refused() {
        let a = "aa".repeat(20);
        assert!(!record_matches_file(&a, &hash(0xbb)));
    }

    #[test]
    fn a_record_pointing_at_its_own_torrent_is_accepted() {
        let a = "aa".repeat(20);
        assert!(record_matches_file(&a, &hash(0xaa)));
    }

    /// Hex case must not decide whether a library loads.
    #[test]
    fn the_comparison_ignores_hex_case() {
        assert!(record_matches_file(&"AA".repeat(20), &hash(0xaa)));
    }

    /// Records from before the field existed carry no key. Refusing those
    /// would empty the library of everyone upgrading from an old build.
    #[test]
    fn a_record_with_no_key_is_trusted() {
        assert!(record_matches_file("", &hash(0xaa)));
    }
}

#[cfg(test)]
mod picker_alloc_tests {
    use super::bitfield_is_complete;

    /// A full bitfield must be recognised without a picker: that recognition is
    /// exactly what lets the loader skip the allocation.
    #[test]
    fn full_bitfield_is_complete() {
        assert!(bitfield_is_complete(&[0b1111_1111], 8));
        assert!(bitfield_is_complete(&[0xFF, 0b1100_0000], 10));
    }

    /// One missing piece anywhere must keep the picker alive, otherwise a
    /// partial download would be silently promoted to "seeding" and never
    /// finish.
    #[test]
    fn one_hole_is_not_complete() {
        assert!(!bitfield_is_complete(&[0b1111_1110], 8));
        assert!(!bitfield_is_complete(&[0b0111_1111], 8));
        assert!(!bitfield_is_complete(&[0xFF, 0b1000_0000], 10));
    }

    /// Short, empty or zero-piece bitfields are "not complete" -- the same
    /// conservative reading import_bitfield gives them.
    #[test]
    fn short_or_empty_is_not_complete() {
        assert!(!bitfield_is_complete(&[], 8));
        assert!(!bitfield_is_complete(&[0xFF], 16));
        assert!(!bitfield_is_complete(&[0xFF], 0));
    }
}

#[cfg(test)]
mod full_bitfield_tests {
    use super::{bitfield_is_complete, full_bitfield};

    /// The bitfield persisted for a complete, picker-less torrent must read
    /// back as complete. When it did not, every boot re-downloaded the whole
    /// catalogue.
    #[test]
    fn full_bitfield_reads_back_complete() {
        for n in [1u32, 7, 8, 9, 10, 63, 64, 65, 38067] {
            let bf = full_bitfield(n);
            assert!(bitfield_is_complete(&bf, n), "n={}", n);
        }
    }

    /// Guard the tail mask: bits past num_pieces must stay clear, otherwise a
    /// short torrent would claim pieces it does not have.
    #[test]
    fn tail_bits_beyond_num_pieces_are_clear() {
        assert_eq!(full_bitfield(10), vec![0xFF, 0b1100_0000]);
        assert_eq!(full_bitfield(8), vec![0xFF]);
        assert!(full_bitfield(0).is_empty());
    }
}

#[cfg(test)]
mod hex_decode_tests {
    use super::{hex_decode, hex_encode, hex_encode_bytes};

    /// What `format!("{:02x}")` wrote, without its allocations, and what
    /// `hex_decode` reads back, in either case.
    #[test]
    fn a_hash_encodes_lower_case_and_reads_back() {
        let h: [u8; 20] = std::array::from_fn(|i| (i as u8).wrapping_mul(37) ^ 0xf0);
        let s = hex_encode(&h);
        let want: String = h.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(s, want);
        assert_eq!(hex_decode(&s), Ok(h));
        assert_eq!(hex_decode(&s.to_uppercase()), Ok(h));
        assert_eq!(hex_encode_bytes(&[]), "");
        assert_eq!(hex_encode_bytes(&[0x00, 0xff, 0x0a]), "00ff0a");
    }

    #[test]
    fn a_hex_hash_decodes() {
        assert_eq!(hex_decode(&"ab".repeat(20)).unwrap(), [0xab; 20]);
        assert_eq!(hex_decode(&"0F".repeat(20)).unwrap(), [0x0f; 20]);
    }

    #[test]
    fn a_hash_that_is_not_hex_is_refused() {
        assert!(hex_decode("abc").is_err());
        assert!(hex_decode(&"zz".repeat(20)).is_err());
        assert!(hex_decode(&"+f".repeat(20)).is_err());
    }

    /// 40 bytes, but not 40 characters: a multibyte character straddles an
    /// even boundary. Refused, not a panic.
    #[test]
    fn a_hash_with_a_multibyte_character_is_refused() {
        let s = format!("a{}{}", "\u{e9}", "a".repeat(37));
        assert_eq!(s.len(), 40);
        assert!(hex_decode(&s).is_err());
        let s = "\u{20ac}".repeat(13) + "a";
        assert_eq!(s.len(), 40);
        assert!(hex_decode(&s).is_err());
    }
}

#[cfg(test)]
mod hex_decode_bytes_tests {
    use super::hex_decode_bytes;

    #[test]
    fn a_hex_bitfield_decodes() {
        assert_eq!(hex_decode_bytes("ff0aC0"), vec![0xFF, 0x0A, 0xC0]);
        assert!(hex_decode_bytes("").is_empty());
    }

    /// A resume record is a file anyone can edit: what is not hex reads as
    /// no bitfield (the torrent is rechecked), it does not stop the engine.
    #[test]
    fn a_bitfield_that_is_not_hex_reads_as_empty() {
        for bad in ["f", "zz", "+f"] {
            assert!(hex_decode_bytes(bad).is_empty(), "{:?}", bad);
        }
    }

    #[test]
    fn a_bitfield_with_a_multibyte_character_reads_as_empty() {
        for bad in ["aé0", "éé", "ff€0"] {
            assert!(hex_decode_bytes(bad).is_empty(), "{:?}", bad);
        }
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use crate::torrent::meta::{TorrentStatus, ANNOUNCE_EVENT_STOPPED};
    use std::sync::atomic::Ordering;

    /// A manager on a throwaway tree. `new` opens a state database beside the
    /// resume folder, so each test gets its own rather than racing on one.
    fn manager(tag: &str) -> (Arc<TorrentManager>, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "hydra-mgr-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data = root.join("data");
        let resume = root.join("cfg").join("resume");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&resume).unwrap();
        let mgr = Arc::new(TorrentManager::new(
            data.to_string_lossy().into_owned(),
            resume.to_string_lossy().into_owned(),
            Arc::new(crate::disk::DiskManager::new(16)),
        ));
        (mgr, root)
    }

    /// A single-file torrent. Lengths are computed, never counted by hand: a
    /// bencode length is the one thing here that cannot be eyeballed, and a
    /// wrong one yields a file rejected for a reason unrelated to the test.
    fn torrent_bytes(name: &str, announce: &str, length: u64) -> Vec<u8> {
        let mut info = Vec::new();
        info.extend_from_slice(
            format!("d6:lengthi{length}e4:name{}:{name}", name.len()).as_bytes(),
        );
        info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
        info.extend_from_slice(&[0xC3; 20]);
        info.push(b'e');

        let mut out = Vec::new();
        out.extend_from_slice(format!("d8:announce{}:{announce}4:info", announce.len()).as_bytes());
        out.extend_from_slice(&info);
        out.push(b'e');
        out
    }

    fn add(mgr: &Arc<TorrentManager>, root: &std::path::Path, name: &str) -> InfoHash {
        let save = root.join("data").to_string_lossy().into_owned();
        let bytes = torrent_bytes(name, "https://tracker.example/announce", 16384);
        mgr.add_torrent_bytes(&bytes, &save, true, false)
            .unwrap_or_else(|e| panic!("add failed: {e}"))
            .0
    }

    // -----------------------------------------------------------------------
    // Adding and finding
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // skip_checking on a path that does not hold the data
    // -----------------------------------------------------------------------

    fn add_seed(
        mgr: &Arc<TorrentManager>,
        root: &std::path::Path,
        name: &str,
        stopped: bool,
    ) -> Arc<TorrentState> {
        let save = root.join("data").to_string_lossy().into_owned();
        let bytes = torrent_bytes(name, "https://tracker.example/announce", 16384);
        let ih = mgr
            .add_torrent_bytes(&bytes, &save, stopped, true)
            .unwrap()
            .0;
        mgr.get(&ih).unwrap()
    }

    #[test]
    fn a_skip_checking_add_with_its_file_present_seeds() {
        let (mgr, root) = manager("seed-ok");
        std::fs::write(root.join("data").join("book.epub"), vec![0u8; 16384]).unwrap();
        let t = add_seed(&mgr, &root, "book.epub", false);
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8
        );
        assert!(t.error_msg.lock().unwrap().is_empty());
    }

    #[test]
    fn a_skip_checking_add_with_its_file_missing_is_an_error_not_a_seed() {
        let (mgr, root) = manager("seed-missing");
        let t = add_seed(&mgr, &root, "book.epub", false);
        assert_eq!(t.status.load(Ordering::Relaxed), TorrentStatus::Error as u8);
        let msg = t.error_msg.lock().unwrap().clone();
        assert!(
            msg.contains("missing file") && msg.contains("book.epub"),
            "{msg}"
        );
        assert!(t.serving_suspended.load(Ordering::Relaxed));
    }

    #[test]
    fn a_skip_checking_add_with_a_file_of_the_wrong_size_is_an_error() {
        let (mgr, root) = manager("seed-size");
        std::fs::write(root.join("data").join("book.epub"), vec![0u8; 100]).unwrap();
        let t = add_seed(&mgr, &root, "book.epub", false);
        assert_eq!(t.status.load(Ordering::Relaxed), TorrentStatus::Error as u8);
        let msg = t.error_msg.lock().unwrap().clone();
        assert!(
            msg.contains("wrong size") && msg.contains("100 bytes"),
            "{msg}"
        );
    }

    #[test]
    fn resuming_a_torrent_whose_data_is_missing_does_not_make_it_a_seed() {
        let (mgr, root) = manager("seed-resume");
        let t = add_seed(&mgr, &root, "book.epub", true);
        assert_eq!(t.status.load(Ordering::Relaxed), TorrentStatus::Error as u8);
        mgr.start_torrent(&t.info_hash).unwrap();
        assert_eq!(t.status.load(Ordering::Relaxed), TorrentStatus::Error as u8);
    }

    #[test]
    fn an_added_torrent_is_found_by_every_route() {
        let (mgr, root) = manager("added");
        assert_eq!(mgr.count(), 0);

        let ih = add(&mgr, &root, "one");

        assert_eq!(mgr.count(), 1);
        assert!(mgr.has(&ih));
        assert!(mgr.get(&ih).is_some());
        assert_eq!(mgr.all().len(), 1);
        assert!(mgr.find_torrent(|t| t.info_hash == ih).is_some());
        assert_eq!(mgr.collect_torrents(10, |_| true), vec![ih]);

        std::fs::remove_dir_all(&root).ok();
    }

    /// The same torrent twice is one torrent. Two entries would announce as
    /// two peers for one client and double-count everything it serves.
    #[test]
    fn the_same_torrent_twice_is_refused() {
        let (mgr, root) = manager("dup");
        let save = root.join("data").to_string_lossy().into_owned();
        let bytes = torrent_bytes("dup", "https://tracker.example/announce", 16384);

        assert!(mgr.add_torrent_bytes(&bytes, &save, true, false).is_ok());
        assert!(
            mgr.add_torrent_bytes(&bytes, &save, true, false).is_err(),
            "the second add says no"
        );
        assert_eq!(mgr.count(), 1);

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn bytes_that_are_not_a_torrent_are_refused() {
        let (mgr, root) = manager("junk");
        let save = root.join("data").to_string_lossy().into_owned();
        assert!(mgr
            .add_torrent_bytes(b"not bencode", &save, true, false)
            .is_err());
        assert_eq!(mgr.count(), 0);
        std::fs::remove_dir_all(&root).ok();
    }

    /// `collect_torrents` takes a ceiling because its callers walk a catalogue
    /// of hundreds of thousands. A cap that did not hold would return all of
    /// them to something sized for a handful.
    #[test]
    fn collecting_respects_its_ceiling_and_its_filter() {
        let (mgr, root) = manager("collect");
        for n in ["a", "b", "c"] {
            add(&mgr, &root, n);
        }
        assert_eq!(mgr.count(), 3);
        assert_eq!(
            mgr.collect_torrents(2, |_| true).len(),
            2,
            "the ceiling holds"
        );
        assert!(
            mgr.collect_torrents(10, |_| false).is_empty(),
            "the filter holds"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    // -----------------------------------------------------------------------
    // Starting, stopping, suspending
    // -----------------------------------------------------------------------

    /// ⭐ Stopping a torrent owes its trackers a departure. Without it the stop
    /// is silent and every tracker keeps us in the swarm until the entry goes
    /// stale, handing our address to leechers we will not answer.
    /// A stop restored at boot owes nothing to trackers that were never told
    /// "started" by this process -- and still owes it once they were.
    #[test]
    fn a_stop_restored_at_boot_departs_only_if_this_process_announced() {
        let (mgr, root) = manager("restore");
        let quiet = add(&mgr, &root, "quiet");
        let spoken = add(&mgr, &root, "spoken");
        for ih in [&quiet, &spoken] {
            mgr.get(ih)
                .unwrap()
                .pending_announce_event
                .store(0, Ordering::Relaxed);
        }
        mgr.get(&spoken)
            .unwrap()
            .last_announce_at
            .store(1_700_000_000, Ordering::Relaxed);

        mgr.restore_stopped(&quiet).expect("restored");
        mgr.restore_stopped(&spoken).expect("restored");

        let q = mgr.get(&quiet).unwrap();
        assert!(
            q.is_paused.load(Ordering::Relaxed),
            "the stop itself is restored"
        );
        assert_eq!(
            q.pending_announce_event.load(Ordering::Relaxed),
            crate::torrent::meta::ANNOUNCE_EVENT_NONE,
            "no departure for a torrent this process never announced"
        );
        assert_eq!(
            mgr.get(&spoken)
                .unwrap()
                .pending_announce_event
                .load(Ordering::Relaxed),
            ANNOUNCE_EVENT_STOPPED,
            "this process said started, so the tracker must hear stopped"
        );
    }

    /// A download that finishes and is stopped before the announcer runs owes
    /// BOTH: the snatch happened, and so did the departure. The events used to
    /// be one value, and the stop overwrote the completion.
    #[test]
    fn a_stop_does_not_erase_an_owed_completion() {
        let (mgr, root) = manager("stop-completed");
        let ih = add(&mgr, &root, "done");
        let t = mgr.get(&ih).unwrap();
        t.pending_announce_event.store(
            crate::torrent::meta::ANNOUNCE_EVENT_COMPLETED,
            Ordering::Relaxed,
        );
        mgr.stop_torrent(&ih).expect("stopped");
        let owed = t.pending_announce_event.load(Ordering::Relaxed);
        assert_ne!(
            owed & crate::torrent::meta::ANNOUNCE_EVENT_COMPLETED,
            0,
            "completion kept"
        );
        assert_ne!(owed & ANNOUNCE_EVENT_STOPPED, 0, "departure owed");
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A resume after the departure went out is a new session with every
    /// tracker: `started` again, the counters from zero, and no departure left
    /// over from the stop.
    #[test]
    fn a_resume_opens_a_new_announce_session() {
        let (mgr, root) = manager("resume-new-session");
        let ih = add(&mgr, &root, "again");
        let t = mgr.get(&ih).unwrap();
        t.total_uploaded.store(10_000, Ordering::Relaxed);
        t.announce_book
            .lock()
            .unwrap()
            .push(crate::torrent::meta::TrackerSlot {
                key: 1,
                started: true,
                ..Default::default()
            });

        mgr.stop_torrent(&ih).expect("stopped");
        // The announcer took the departure (and the trackers heard it).
        t.pending_announce_event.swap(0, Ordering::Relaxed);
        mgr.start_torrent(&ih).expect("resumed");

        assert_eq!(
            t.pending_announce_event.load(Ordering::Relaxed) & ANNOUNCE_EVENT_STOPPED,
            0,
            "we are not leaving any more"
        );
        assert_eq!(t.session_uploaded(), 0, "counters restart with the session");
        assert!(
            t.announce_book.lock().unwrap().iter().all(|s| !s.started),
            "every tracker is owed a fresh started"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// Starting a torrent that was never paused is not a new session: the
    /// stagger start and the download slots call it on running torrents.
    #[test]
    fn starting_a_running_torrent_keeps_its_session() {
        let (mgr, root) = manager("start-running");
        let ih = add(&mgr, &root, "running");
        mgr.start_torrent(&ih).expect("started");
        let t = mgr.get(&ih).unwrap();
        t.total_uploaded.store(7_000, Ordering::Relaxed);
        mgr.start_torrent(&ih).expect("started again");
        assert_eq!(t.session_uploaded(), 7_000, "same session, same counter");
        std::fs::remove_dir_all(&root).ok();
    }

    /// The hook is how an owed event goes out now rather than at the next
    /// scheduled announce: a stop and a resume each ask for one.
    #[test]
    fn a_stop_and_a_resume_each_ask_for_an_announce_now() {
        let (mgr, root) = manager("hook");
        let ih = add(&mgr, &root, "hooked");
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let a = asked.clone();
        mgr.set_announce_hook(Arc::new(move |_ih| {
            a.fetch_add(1, Ordering::Relaxed);
        }));
        mgr.stop_torrent(&ih).expect("stopped");
        assert_eq!(asked.load(Ordering::Relaxed), 1);
        mgr.start_torrent(&ih).expect("resumed");
        assert_eq!(asked.load(Ordering::Relaxed), 2);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A port the trackers were given that then moves asks for every torrent
    /// to be announced again (#116). The first port is not a move: nothing
    /// was announced on it, and a held port is released by its own announce.
    #[test]
    fn a_forwarded_port_that_changes_asks_for_a_reannounce_and_the_first_does_not() {
        let (mgr, root) = manager("porthook");
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let a = asked.clone();
        mgr.set_port_change_hook(Arc::new(move || {
            a.fetch_add(1, Ordering::Relaxed);
        }));
        let asked = || asked.load(Ordering::Relaxed);

        // NAT-PMP: the listener comes up, the first grant is applied while
        // announces are held, then released.
        mgr.set_live_port(16171);
        mgr.set_port_pending(true);
        mgr.set_external_port(45133);
        mgr.set_port_pending(false);
        assert_eq!(asked(), 0, "the first port is not a change");
        mgr.set_external_port(45133);
        assert_eq!(asked(), 0, "a renewal on the same port is not a change");
        mgr.set_external_port(45200);
        assert_eq!(asked(), 1, "a new grant after a reconnect is");
        // Behind the NAT the listen port is not what trackers hold.
        mgr.set_live_port(16172);
        assert_eq!(asked(), 1, "the announced port did not move");
        std::fs::remove_dir_all(&root).ok();
    }

    /// gluetun and the API move the listener itself, and trackers are told
    /// the listen port: a second rebind is a move, a held first one is not.
    #[test]
    fn a_listener_rebind_after_the_first_port_asks_for_a_reannounce() {
        let (mgr, root) = manager("rebindhook");
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let a = asked.clone();
        mgr.set_port_change_hook(Arc::new(move || {
            a.fetch_add(1, Ordering::Relaxed);
        }));
        let asked = || asked.load(Ordering::Relaxed);

        mgr.set_port_pending(true);
        mgr.set_live_port(6881);
        mgr.set_live_port(51413);
        mgr.set_port_pending(false);
        assert_eq!(asked(), 0, "nothing was announced on a held port");
        mgr.set_live_port(51414);
        assert_eq!(asked(), 1, "gluetun's rotation");
        mgr.set_live_port(51414);
        assert_eq!(asked(), 1, "the same port again is not a move");
        std::fs::remove_dir_all(&root).ok();
    }

    /// A finished download reaches the completion listener, once, with its
    /// own hash -- and still asks for the `completed` announce it always did.
    #[test]
    fn a_finished_download_is_announced_and_reaches_the_completion_hook() {
        let (mgr, root) = manager("donehook");
        let ih = add(&mgr, &root, "finished");
        let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
        let h = heard.clone();
        mgr.set_completion_hook(Arc::new(move |got| h.lock().unwrap().push(got)));
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let a = asked.clone();
        mgr.set_announce_hook(Arc::new(move |_ih| {
            a.fetch_add(1, Ordering::Relaxed);
        }));
        mgr.on_completed(&ih);
        assert_eq!(*heard.lock().unwrap(), vec![ih]);
        assert_eq!(
            asked.load(Ordering::Relaxed),
            1,
            "the tracker is still told"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A recheck that cannot READ the data says so, and keeps what it knew. An
    /// unreadable file was taken for a missing one: every piece cleared, the
    /// torrent shown at 0% with no error, and the empty verdict written over the
    /// record of what had been downloaded.
    #[tokio::test]
    async fn a_recheck_that_cannot_read_the_data_keeps_the_progress_and_reports_it() {
        let (mgr, root) = manager("recheckunreadable");
        let data: Vec<u8> = (0..32768u32).map(|i| (i % 241) as u8).collect();
        let mut info = Vec::new();
        info.extend_from_slice(b"d6:lengthi32768e4:name3:bad12:piece lengthi16384e6:pieces40:");
        for chunk in data.chunks(16384) {
            let mut hasher = Sha1::new();
            hasher.update(chunk);
            info.extend_from_slice(&hasher.finalize());
        }
        info.push(b'e');
        let mut bytes = b"d4:info".to_vec();
        bytes.extend_from_slice(&info);
        bytes.push(b'e');
        let blob = bytes.clone();
        mgr.set_blob_source(Arc::new(move |_: &str| Some(blob.clone())));
        // A directory where the file should be: opening it fails, and the
        // failure is not "no such file".
        std::fs::create_dir(root.join("data").join("bad")).unwrap();
        let save = root.join("data").to_string_lossy().into_owned();
        let ih = mgr
            .add_torrent_bytes(&bytes, &save, false, false)
            .expect("added")
            .0;
        let t = mgr.get(&ih).unwrap();
        {
            let mut p = t
                .picker
                .get()
                .expect("a download has a picker")
                .lock()
                .unwrap();
            p.set_have(0);
        }

        mgr.recheck(&ih).expect("recheck starts");
        for _ in 0..200 {
            if t.status.load(Ordering::Relaxed) != TorrentStatus::Checking as u8 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8,
            "the fault is shown"
        );
        assert!(
            t.error_msg.lock().unwrap().contains("cannot read"),
            "and named: {}",
            t.error_msg.lock().unwrap()
        );
        assert!(
            t.picker.get().unwrap().lock().unwrap().has_piece(0),
            "what was known is kept: an unreadable disk says nothing about the pieces"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A two-piece single-file torrent whose data is already on disk and
    /// whole, added and ready to recheck.
    fn whole_two_piece_torrent(
        tag: &str,
    ) -> (
        Arc<TorrentManager>,
        std::path::PathBuf,
        InfoHash,
        Arc<TorrentState>,
    ) {
        let (mgr, root) = manager(tag);
        let data: Vec<u8> = (0..32768u32).map(|i| (i % 241) as u8).collect();
        std::fs::write(root.join("data").join("whole"), &data).unwrap();
        let mut info = Vec::new();
        info.extend_from_slice(b"d6:lengthi32768e4:name5:whole12:piece lengthi16384e6:pieces40:");
        for chunk in data.chunks(16384) {
            let mut hasher = Sha1::new();
            hasher.update(chunk);
            info.extend_from_slice(&hasher.finalize());
        }
        info.push(b'e');
        let mut bytes = b"d4:info".to_vec();
        bytes.extend_from_slice(&info);
        bytes.push(b'e');
        let blob = bytes.clone();
        mgr.set_blob_source(Arc::new(move |_: &str| Some(blob.clone())));
        let save = root.join("data").to_string_lossy().into_owned();
        let ih = mgr
            .add_torrent_bytes(&bytes, &save, false, false)
            .expect("added")
            .0;
        let t = mgr.get(&ih).unwrap();
        (mgr, root, ih, t)
    }

    /// A recheck that verifies nothing because the files are not where the
    /// torrent expects them says so on the torrent: how many, and which one
    /// first. The verdict is the one it always was -- no piece held, the torrent
    /// not parked -- and the first piece that lands takes the note away.
    #[tokio::test]
    async fn a_recheck_that_finds_no_file_says_how_many_are_missing() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("recheckabsent");
        let data: Vec<u8> = (0..32768u32).map(|i| (i % 241) as u8).collect();
        wait_recheck_end(&t).await;
        std::fs::remove_file(root.join("data").join("whole")).unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        wait_recheck_end(&t).await;
        let msg = t.error_msg.lock().unwrap().clone();
        assert!(
            msg.starts_with("cannot find the data: 1 of 1 file(s)"),
            "{msg}"
        );
        assert!(msg.contains("first: whole"), "{msg}");
        assert_ne!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8,
            "the verdict is unchanged: a download with nothing yet"
        );
        assert!(!t.picker.get().unwrap().lock().unwrap().has_piece(0));

        let ok =
            crate::peer::download::commit_piece(&t, mgr.disk(), 0, data[..16384].to_vec()).await;
        assert!(ok);
        assert!(t.error_msg.lock().unwrap().is_empty(), "stale note kept");
        std::fs::remove_dir_all(&root).ok();
    }

    /// Files that are there and wrong say nothing of the sort.
    #[tokio::test]
    async fn a_recheck_that_finds_the_files_wrong_does_not_say_they_are_missing() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("recheckwrong");
        wait_recheck_end(&t).await;
        std::fs::write(root.join("data").join("whole"), vec![0u8; 32768]).unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        wait_recheck_end(&t).await;
        assert!(t.error_msg.lock().unwrap().is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A recheck that finds a seed-only torrent incomplete leaves it
    /// unable to download and announcing what it lacks: not a seed (that would
    /// zero `left`), not a downloader.
    #[tokio::test]
    async fn a_recheck_leaves_an_incomplete_seed_only_torrent_not_downloading() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("recheck-seedonly");
        wait_recheck_end(&t).await;
        mgr.set_seed_only(&ih, true).unwrap();
        // One piece goes bad on disk: the recheck finds the torrent half there.
        let mut data: Vec<u8> = (0..32768u32).map(|i| (i % 241) as u8).collect();
        data[20000] ^= 0xFF;
        std::fs::write(root.join("data").join("whole"), &data).unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        wait_recheck_end(&t).await;

        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8
        );
        let dl = crate::peer::download::DownloadState::new(t.clone(), mgr.disk().clone());
        assert!(!dl.is_downloading());
        assert_eq!(t.bytes_left(), 16384, "one piece still lacking");
        assert!(t.picker.get().unwrap().lock().unwrap().has_piece(0));
        let after = std::fs::read(root.join("data").join("whole")).unwrap();
        assert_eq!(after, data, "nothing was written");
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ Skipping the files still missing finishes a torrent, as fetching them
    /// would have: it is timed, told of, leaves the download queue and counts
    /// seed time, without a `completed` for the trackers. Wanted again, it is
    /// back in the queue, and the last wanted piece finishes it once more.
    #[tokio::test]
    async fn a_torrent_is_done_once_its_wanted_files_are() {
        use crate::torrent::meta::ANNOUNCE_EVENT_COMPLETED;
        let (mgr, root) = manager("skip-done");
        let mut told = mgr.take_completion_receiver().unwrap();
        let data: Vec<u8> = (0..32768u32).map(|i| (i % 241) as u8).collect();
        let mut bytes = b"d4:infod5:filesld6:lengthi16384e4:pathl1:aeed6:lengthi16384e4:pathl1:beee4:name4:pack12:piece lengthi16384e6:pieces40:".to_vec();
        for chunk in data.chunks(16384) {
            bytes.extend_from_slice(&Sha1::digest(chunk));
        }
        bytes.extend_from_slice(b"ee");
        let blob = bytes.clone();
        mgr.set_blob_source(Arc::new(move |_: &str| Some(blob.clone())));
        let save = root.join("data").to_string_lossy().into_owned();
        let (ih, _) = mgr.add_torrent_bytes(&bytes, &save, false, false).unwrap();
        let t = mgr.get(&ih).unwrap();
        let fetch = |i: usize| {
            let piece = data[i * 16384..(i + 1) * 16384].to_vec();
            crate::peer::download::commit_piece(&t, mgr.disk(), i as u32, piece)
        };
        assert!(fetch(0).await);
        assert!(!t.is_partial_seed() && mgr.collect_incomplete(9, |_| true).len() == 1);

        let skip = |on: bool| {
            mgr.update_download_order(&ih, |o| o.set_file_priority(1, 2, u8::from(!on)))
                .unwrap()
        };
        skip(true);
        assert!(t.is_partial_seed());
        assert!(t.completed_time.load(Ordering::Relaxed) > 0);
        assert!(t.seed_since.load(Ordering::Relaxed) > 0, "seed time runs");
        assert!(mgr.collect_incomplete(9, |_| true).is_empty());
        assert_eq!(
            t.pending_announce_event.load(Ordering::Relaxed) & ANNOUNCE_EVENT_COMPLETED,
            0,
            "no whole copy, no `completed`"
        );
        assert_eq!(told.try_recv(), Ok(ih));
        // Stopped and started, it is what it was: not a whole seed.
        mgr.stop_torrent(&ih).unwrap();
        mgr.start_torrent(&ih).unwrap();
        assert!(t.is_partial_seed());

        skip(false);
        assert!(!t.is_partial_seed());
        assert_eq!(t.seed_since.load(Ordering::Relaxed), 0, "seed time stops");
        assert_eq!(mgr.collect_incomplete(9, |_| true).len(), 1);
        assert!(fetch(1).await);
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8
        );
        assert_ne!(
            t.pending_announce_event.load(Ordering::Relaxed) & ANNOUNCE_EVENT_COMPLETED,
            0
        );
        assert_eq!(told.try_recv(), Ok(ih));
        assert!(told.try_recv().is_err(), "told once each time");
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A torrent added BORN seed-only, started and asked to trust the data
    /// on disk: it is barred from downloading from the first moment it exists,
    /// the flag is in its saved record, and `seed_mode` is ignored (the data
    /// is wrong here, and a torrent that took it as whole would serve it).
    #[tokio::test]
    async fn a_torrent_born_seed_only_never_downloads_and_never_trusts_the_disk() {
        let (mgr, root) = manager("born-seedonly");
        let good: Vec<u8> = (0..32768u32).map(|i| (i % 241) as u8).collect();
        std::fs::write(root.join("data").join("whole"), vec![0xAAu8; 32768]).unwrap();
        let mut bytes =
            b"d4:infod6:lengthi32768e4:name5:whole12:piece lengthi16384e6:pieces40:".to_vec();
        for chunk in good.chunks(16384) {
            bytes.extend_from_slice(&Sha1::digest(chunk));
        }
        bytes.extend_from_slice(b"ee");
        let blob = bytes.clone();
        mgr.set_blob_source(Arc::new(move |_: &str| Some(blob.clone())));
        let save = root.join("data").to_string_lossy().into_owned();
        let (ih, _) = mgr
            .add_torrent_bytes_seed_only(&bytes, &save, false, true, false)
            .expect("added");
        let t = mgr.get(&ih).unwrap();
        assert!(t.is_seed_only(), "born seed-only");
        assert!(!t.seed_mode, "skip_checking is ignored");
        assert_eq!(t.bytes_left(), 32768, "nothing is taken as held");
        assert!(mgr.export_state(&ih).unwrap().seed_only, "and it is saved");
        let dl = crate::peer::download::DownloadState::new(t.clone(), mgr.disk().clone());
        assert!(!dl.is_downloading(), "never a download");
        // Started again, as a client would.
        let _ = mgr.start_torrent(&ih);
        assert!(!dl.is_downloading());
        // Checked over the wrong data: no piece is held.
        mgr.recheck(&ih).expect("recheck starts");
        wait_recheck_end(&t).await;
        assert!(!t.picker.get().unwrap().lock().unwrap().has_piece(0));
        assert!(!t.picker.get().unwrap().lock().unwrap().has_piece(1));
        assert_eq!(t.bytes_left(), 32768);
        assert_eq!(t.total_downloaded.load(Ordering::Relaxed), 0);
        assert!(!dl.is_downloading());
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A torrent added over its data and moved to another engine before its
    /// check had run left as a download at 0 %: the record carried the picker
    /// the check had not filled yet, the target took it for nothing
    /// downloaded, and the source's check, its torrent gone, ended without a
    /// verdict. The target downloaded again what was on disk. The check is
    /// held at the semaphore for the whole move, as the queue of a big import
    /// holds it.
    #[tokio::test]
    async fn a_torrent_moved_while_its_check_is_queued_is_checked_where_it_lands() {
        let hold = recheck_sem()
            .acquire_many(limits().torrents.load(Ordering::SeqCst) as u32)
            .await
            .unwrap();
        let (src, root, ih, t) = whole_two_piece_torrent("movedmidcheck");
        // What the add endpoint does for a torrent whose data is on disk.
        src.recheck(&ih).expect("recheck starts");
        assert!(t.rechecking.load(Ordering::SeqCst), "its check is queued");
        let record = src.export_state(&ih).expect("exported");
        assert!(record.recheck_pending, "the record says a check is owed");
        // The graduation carries the record through the job's parameters.
        let carried: fastresume::ResumeData =
            serde_json::from_value(serde_json::to_value(&record).unwrap()).unwrap();
        assert!(carried.recheck_pending, "and the mark survives the trip");
        let source = src.blob_source.read().unwrap().clone().expect("a source");
        let blob = source(&record.info_hash).expect("the metainfo");

        let (dst, dst_root) = manager("movedmidcheck-dst");
        // Both engines of a node read the metainfo from one store.
        dst.set_blob_source(source.clone());
        dst.import_state_bytes(&record, &blob).expect("adopted");
        src.remove_torrent(&ih, true).expect("released");
        let moved = dst.get(&ih).expect("held by the target");
        assert!(
            moved.rechecking.load(Ordering::SeqCst),
            "the target checks the disk instead of downloading"
        );
        drop(hold);
        wait_recheck_end(&moved).await;
        assert_eq!(
            moved.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8,
            "the data on disk is whole: a seed, not a download at 0 %"
        );
        assert_eq!(moved.picker.get().unwrap().lock().unwrap().num_have(), 2);
        assert!(
            !dst.export_state(&ih).expect("exported").recheck_pending,
            "the verdict is in: nothing is owed any more"
        );
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&dst_root).ok();
    }

    /// A torrent a proof holds is checked when the proof ends, by the proof,
    /// which follows it to the engine it is moved to: exported before that,
    /// it carries no mark, or the target would check a folder whose shared
    /// files are not in place yet and clear the mark with a verdict missing
    /// them.
    #[tokio::test]
    async fn a_torrent_held_for_proof_is_exported_without_a_check_owed() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("movedheld");
        assert!(
            !mgr.export_state(&ih).expect("exported").recheck_pending,
            "nothing pending, nothing to check"
        );
        let hold = t.hold_for_proof();
        assert!(
            !mgr.export_state(&ih).expect("exported").recheck_pending,
            "the proof starts the check, on this engine"
        );
        drop(hold);
        assert!(!mgr.export_state(&ih).expect("exported").recheck_pending);
        std::fs::remove_dir_all(&root).ok();
    }

    /// The recheck after a proof does not read again the pieces the proof
    /// has just read and verified: told they are good, it counts them so and
    /// reads only the others. Piece 0 is spoilt on disk here and still
    /// counted, which only a piece left unread can be; a plain recheck after
    /// it reads it and finds it bad. A piece past the end is ignored.
    #[tokio::test]
    async fn a_recheck_knowing_pieces_does_not_read_them_again() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("recheckknown");
        let mut data: Vec<u8> = (0..32768u32).map(|i| (i % 241) as u8).collect();
        data[100] ^= 0xFF;
        std::fs::write(root.join("data").join("whole"), &data).unwrap();
        let have = |t: &Arc<TorrentState>| t.picker.get().unwrap().lock().unwrap().num_have();

        mgr.recheck_knowing(&ih, vec![0, 7])
            .expect("recheck starts");
        wait_recheck_end(&t).await;
        assert_eq!(have(&t), 2, "piece 0 as told, piece 1 read and good");

        mgr.recheck(&ih).expect("recheck starts");
        wait_recheck_end(&t).await;
        assert_eq!(have(&t), 1, "read this time: piece 0 is bad");
        std::fs::remove_dir_all(&root).ok();
    }

    /// A full check proves what it read, and that goes with the torrent to
    /// another engine: nothing is read again before the first piece is sent.
    /// The pieces a check was told are good were not read by it.
    #[tokio::test]
    async fn what_a_check_read_is_proven_and_moves_with_the_torrent() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("checkproves");
        mgr.recheck_knowing(&ih, vec![0]).expect("recheck starts");
        wait_recheck_end(&t).await;
        assert!(!t.proofs.is_proven(0) && t.proofs.is_proven(1));

        mgr.recheck(&ih).expect("recheck starts");
        wait_recheck_end(&t).await;
        assert_eq!(t.proofs.count(), 2);

        let record = mgr.export_state(&ih).expect("exported");
        let blob = t.metainfo_bytes().expect("in the store");
        let (dst, dst_root) = manager("checkproves-dst");
        dst.import_state_bytes(&record, &blob).expect("adopted");
        assert_eq!(dst.get(&ih).unwrap().proofs.count(), 2);
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&dst_root).ok();
    }

    /// Three files over three 16 KiB pieces, each piece across a boundary:
    /// `a` is 0..20000 (pieces 0, 1), `b` 20000..40000 (pieces 1, 2) and `c`
    /// 40000..49000 (piece 2). On disk and whole, added and checked once.
    async fn three_file_torrent(
        tag: &str,
    ) -> (
        Arc<TorrentManager>,
        std::path::PathBuf,
        InfoHash,
        Arc<TorrentState>,
    ) {
        let (mgr, root, ih, t) = three_file_torrent_as(tag, false);
        mgr.recheck(&ih).expect("first check");
        wait_recheck_end(&t).await;
        assert_eq!(held(&t), vec![0, 1, 2], "whole at first");
        (mgr, root, ih, t)
    }

    /// `three_file_torrent`, added as `seed_mode` says and not checked.
    fn three_file_torrent_as(
        tag: &str,
        seed_mode: bool,
    ) -> (
        Arc<TorrentManager>,
        std::path::PathBuf,
        InfoHash,
        Arc<TorrentState>,
    ) {
        let (mgr, root) = manager(tag);
        let data: Vec<u8> = (0..49000u32).map(|i| (i % 251) as u8).collect();
        let dir = root.join("data").join("S");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a"), &data[..20000]).unwrap();
        std::fs::write(dir.join("b"), &data[20000..40000]).unwrap();
        std::fs::write(dir.join("c"), &data[40000..]).unwrap();
        let mut info = b"d5:filesl".to_vec();
        for (name, len) in [("a", 20000), ("b", 20000), ("c", 9000)] {
            info.extend_from_slice(format!("d6:lengthi{len}e4:pathl1:{name}ee").as_bytes());
        }
        info.extend_from_slice(b"e4:name1:S12:piece lengthi16384e6:pieces60:");
        for chunk in data.chunks(16384) {
            let mut hasher = Sha1::new();
            hasher.update(chunk);
            info.extend_from_slice(&hasher.finalize());
        }
        info.push(b'e');
        let mut bytes = b"d4:info".to_vec();
        bytes.extend_from_slice(&info);
        bytes.push(b'e');
        let blob = bytes.clone();
        mgr.set_blob_source(Arc::new(move |_: &str| Some(blob.clone())));
        let save = root.join("data").to_string_lossy().into_owned();
        let ih = mgr
            .add_torrent_bytes(&bytes, &save, false, seed_mode)
            .expect("added")
            .0;
        let t = mgr.get(&ih).unwrap();
        (mgr, root, ih, t)
    }

    /// The pieces the picker holds.
    fn held(t: &TorrentState) -> Vec<u32> {
        let p = t.picker.get().expect("a picker").lock().unwrap();
        (0..t.meta.num_pieces())
            .filter(|i| p.has_piece(*i))
            .collect()
    }

    /// Overwrite `len` bytes of a file of `three_file_torrent` at `at`.
    fn spoil(root: &std::path::Path, name: &str, at: u64, len: usize) {
        use std::io::{Seek, Write};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(root.join("data").join("S").join(name))
            .unwrap();
        f.seek(std::io::SeekFrom::Start(at)).unwrap();
        f.write_all(&vec![0xEE; len]).unwrap();
    }

    /// A torrent added with skip_checking whose piece 1 is bad on disk, once
    /// a recheck has said so: pieces 0 and 2 held, piece 1 to fetch.
    async fn vouched_for_then_found_incomplete(
        tag: &str,
    ) -> (
        Arc<TorrentManager>,
        std::path::PathBuf,
        InfoHash,
        Arc<TorrentState>,
    ) {
        let (mgr, root, ih, t) = three_file_torrent_as(tag, true);
        spoil(&root, "b", 0, 10);
        mgr.recheck(&ih).expect("recheck starts");
        wait_recheck_end(&t).await;
        assert!(t.seed_mode, "how it was added does not change");
        assert_eq!(held(&t), vec![0, 2]);
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8,
            "the verdict"
        );
        (mgr, root, ih, t)
    }

    /// ⭐ Added with skip_checking, then found incomplete by a recheck: a stop
    /// and a start leave it the download the recheck made it, not a seed.
    #[tokio::test]
    async fn a_start_keeps_what_a_recheck_found_missing_from_a_skip_checking_torrent() {
        let (mgr, root, ih, t) = vouched_for_then_found_incomplete("vouchstart").await;
        mgr.stop_torrent(&ih).unwrap();
        mgr.start_torrent(&ih).unwrap();
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8
        );
        assert_eq!(t.bytes_left(), 16384, "piece 1 is still to fetch");
        std::fs::remove_dir_all(&root).ok();
    }

    /// The same when its disk goes away and comes back.
    #[tokio::test]
    async fn a_disk_back_keeps_what_a_recheck_found_missing_from_a_skip_checking_torrent() {
        let (_mgr, root, _ih, t) = vouched_for_then_found_incomplete("vouchlift").await;
        t.park_absent("test");
        assert!(t.lift_absent_park(), "the files are there");
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8
        );
        assert_eq!(t.bytes_left(), 16384);
        std::fs::remove_dir_all(&root).ok();
    }

    /// It is looked for like any download: listed among the incomplete ones
    /// (web seeds, local discovery), and searched in the DHT.
    #[tokio::test]
    async fn a_skip_checking_torrent_found_incomplete_is_listed_as_incomplete() {
        let (mgr, root, ih, t) = vouched_for_then_found_incomplete("vouchlisted").await;
        assert_eq!(mgr.collect_incomplete(10, |_| true), vec![ih]);
        assert!(!crate::dht::is_finished(&t));
        std::fs::remove_dir_all(&root).ok();
    }

    /// And the pieces it fetches are saved by the quick pass, as any
    /// download's are.
    #[tokio::test]
    async fn the_quick_pass_saves_a_skip_checking_torrent_found_incomplete() {
        let (mgr, root, ih, t) = three_file_torrent_as("vouchquick", true);
        spoil(&root, "b", 0, 10);
        spoil(&root, "c", 8000, 10);
        mgr.recheck(&ih).expect("recheck starts");
        wait_recheck_end(&t).await;
        assert_eq!(held(&t), vec![0]);
        let data: Vec<u8> = (0..49000u32).map(|i| (i % 251) as u8).collect();
        let piece = data[16384..32768].to_vec();
        assert!(mgr.disk.write_piece(&t, 1, piece).await.unwrap());
        t.picker.get().unwrap().lock().unwrap().set_have(1);
        assert_eq!(mgr.save_downloading_resume(), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    /// skip_checking itself is untouched: never checked, or checked and found
    /// whole, the torrent is a seed again after a stop and after its disk
    /// comes back, and a torrent never checked gets no piece map.
    #[tokio::test]
    async fn a_skip_checking_torrent_nothing_was_found_missing_from_stays_a_seed() {
        for checked in [false, true] {
            let (mgr, root, ih, t) = three_file_torrent_as(&format!("vouchok-{checked}"), true);
            if checked {
                mgr.recheck(&ih).expect("recheck starts");
                wait_recheck_end(&t).await;
            }
            let seeds = || t.status.load(Ordering::Relaxed) == TorrentStatus::Seeding as u8;
            assert!(seeds());
            mgr.stop_torrent(&ih).unwrap();
            mgr.start_torrent(&ih).unwrap();
            assert!(seeds(), "after a stop (checked {checked})");
            t.park_absent("test");
            assert!(t.lift_absent_park());
            assert!(seeds(), "after a park (checked {checked})");
            assert_eq!(t.bytes_left(), 0);
            assert!(mgr.collect_incomplete(10, |_| true).is_empty());
            assert!(crate::dht::is_finished(&t));
            assert_eq!(t.picker.get().is_some(), checked);
            std::fs::remove_dir_all(&root).ok();
        }
    }

    /// ⭐ A removal with its data deletes only the files that carry a piece
    /// the torrent verified: the files a torrent merely names, with nothing
    /// verified, stay on the disk.
    #[tokio::test]
    async fn n7_removal_keeps_files_with_no_verified_piece() {
        let (mgr, root, ih, _t) = three_file_torrent_as("n7-unverified", false);
        let dir = root.join("data").join("S");
        mgr.remove_torrent(&ih, false).expect("removed");
        for n in ["a", "b", "c"] {
            assert!(dir.join(n).exists(), "{n} was never verified: it stays");
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// Only the files under a verified piece go: piece 0 is `a` alone.
    #[tokio::test]
    async fn n7_removal_takes_the_files_under_a_verified_piece() {
        let (mgr, root, ih, t) = three_file_torrent_as("n7-partial", false);
        t.picker.get().unwrap().lock().unwrap().set_have(0);
        let dir = root.join("data").join("S");
        mgr.remove_torrent(&ih, false).expect("removed");
        assert!(!dir.join("a").exists(), "a holds a verified piece");
        assert!(dir.join("b").exists(), "b holds none");
        assert!(dir.join("c").exists(), "c holds none");
        std::fs::remove_dir_all(&root).ok();
    }

    /// A torrent added with skip_checking counts its pieces as verified.
    #[tokio::test]
    async fn n7_removal_takes_every_file_of_a_skip_checking_torrent() {
        let (mgr, root, ih, _t) = three_file_torrent_as("n7-seedmode", true);
        let dir = root.join("data").join("S");
        mgr.remove_torrent(&ih, false).expect("removed");
        for n in ["a", "b", "c"] {
            assert!(!dir.join(n).exists(), "{n} is the seed's own");
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// A name the .torrent lists with no length is no proof of anything: a
    /// removal with its data takes such a file only when it is empty, and a
    /// file with bytes in it -- which this engine never wrote -- stays.
    #[tokio::test]
    async fn a_removal_keeps_a_file_with_bytes_the_torrent_lists_as_empty() {
        for seed_mode in [false, true] {
            let (mgr, root) = manager(&format!("listed-empty-{seed_mode}"));
            let dir = root.join("data").join("S");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("a"), [7u8; 100]).unwrap();
            std::fs::write(dir.join("b"), b"ten bytes!").unwrap();
            std::fs::write(dir.join("c"), b"").unwrap();
            let mut bytes = b"d4:infod5:filesl".to_vec();
            for (name, len) in [("a", 100), ("b", 0), ("c", 0)] {
                bytes.extend_from_slice(format!("d6:lengthi{len}e4:pathl1:{name}ee").as_bytes());
            }
            bytes.extend_from_slice(b"e4:name1:S12:piece lengthi16384e6:pieces20:");
            bytes.extend_from_slice(&Sha1::digest([7u8; 100]));
            bytes.extend_from_slice(b"ee");
            let save = root.join("data").to_string_lossy().into_owned();
            let ih = mgr
                .add_torrent_bytes(&bytes, &save, true, seed_mode)
                .expect("added")
                .0;
            if let Some(p) = mgr.get(&ih).unwrap().picker.get() {
                p.lock().unwrap().set_have(0);
            }
            mgr.remove_torrent(&ih, false).expect("removed");
            assert!(!dir.join("a").exists(), "its own verified file goes");
            assert_eq!(
                std::fs::read(dir.join("b")).ok().as_deref(),
                Some(&b"ten bytes!"[..]),
                "a file with bytes, listed as empty, was deleted (seed_mode {seed_mode})"
            );
            assert!(!dir.join("c").exists(), "an empty file goes");
            std::fs::remove_dir_all(&root).ok();
        }
    }

    /// A file renamed on the disk and then in the torrent leaves nothing
    /// open under its old name: a later torrent of that name writes a file of
    /// its own, not into the renamed one.
    #[tokio::test]
    async fn a_renamed_file_is_not_written_through_its_old_name() {
        let (mgr, root) = manager("rename-old-descriptor");
        let data = root.join("data");
        let blob = |byte: u8, salt: &str| {
            let mut b =
                b"d4:infod6:lengthi16384e4:name7:old.bin12:piece lengthi16384e6:pieces20:".to_vec();
            b.extend_from_slice(&Sha1::digest([byte; 16384]));
            b.extend_from_slice(format!("6:x-salt{}:{salt}ee", salt.len()).as_bytes());
            b
        };
        // The engine reads the piece hashes back from here, by info hash.
        let blobs: Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>> =
            Arc::default();
        let held = blobs.clone();
        mgr.set_blob_source(Arc::new(move |h: &str| {
            held.lock().unwrap().get(h).cloned()
        }));
        std::fs::write(data.join("old.bin"), [1u8; 16384]).unwrap();
        let save = data.to_string_lossy().into_owned();
        let a = mgr
            .add_torrent_bytes(&blob(1, "a"), &save, true, true)
            .expect("a added")
            .0;
        blobs.lock().unwrap().insert(hex_encode(&a), blob(1, "a"));
        let disk = crate::disk::DiskManager::new(16);
        let ta = mgr.get(&a).unwrap();
        assert_eq!(
            disk.read_block(&ta, 0, 0, 16384).await.expect("served")[..],
            [1u8; 16384][..]
        );
        std::fs::rename(data.join("old.bin"), data.join("new.bin")).unwrap();
        mgr.rename_file(&a, "old.bin", "new.bin").expect("renamed");

        let b = mgr
            .add_torrent_bytes(&blob(2, "b"), &save, true, false)
            .expect("b added")
            .0;
        blobs.lock().unwrap().insert(hex_encode(&b), blob(2, "b"));
        let tb = mgr.get(&b).unwrap();
        disk.write_piece(&tb, 0, vec![2u8; 16384])
            .await
            .expect("written");
        assert!(
            std::fs::read(data.join("new.bin")).unwrap() == vec![1u8; 16384],
            "the renamed file was written through its old name"
        );
        assert!(
            std::fs::read(data.join("old.bin")).ok() == Some(vec![2u8; 16384]),
            "the new torrent's own file was not created"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A check of one file reads its pieces and judges no other: a piece
    /// of another file spoiled on disk stays held, the file's own spoiled
    /// piece is let go.
    #[tokio::test]
    async fn a_file_check_judges_only_the_pieces_of_that_file() {
        let (mgr, root, ih, t) = three_file_torrent("filecheck-scope").await;
        // Piece 0 is `a` alone; piece 2 is the end of `b` and all of `c`.
        spoil(&root, "a", 0, 100);

        let scope = mgr.recheck_file(&ih, 2).expect("check of c starts");
        assert_eq!(scope, FileCheck::File);
        wait_recheck_end(&t).await;
        assert_eq!(held(&t), vec![0, 1, 2], "piece 0 is not c's: not judged");
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8,
            "still whole as far as is known"
        );

        mgr.recheck_file(&ih, 0).expect("check of a starts");
        wait_recheck_end(&t).await;
        assert_eq!(
            held(&t),
            vec![1, 2],
            "a's spoiled piece let go, the rest kept"
        );
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8
        );
        assert!(!t.recheck_owed.load(Ordering::SeqCst), "nothing owed");
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A piece a file shares with its neighbour is read whole, the
    /// neighbour's bytes with it: spoiled at the neighbour's end, it fails
    /// the check of the file, and is fetched again.
    #[tokio::test]
    async fn a_file_check_reads_the_boundary_piece_whole() {
        let (mgr, root, ih, t) = three_file_torrent("filecheck-boundary").await;
        // The last bytes of `b` lie in piece 2, which `c` shares.
        spoil(&root, "b", 19000, 100);

        mgr.recheck_file(&ih, 2).expect("check of c starts");
        wait_recheck_end(&t).await;
        assert_eq!(
            held(&t),
            vec![0, 1],
            "the shared piece fails with b's bytes"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// The figure of a check of one file is over that file's pieces, so it
    /// reaches 100 % when they are read.
    #[tokio::test]
    async fn a_file_check_figure_is_over_its_own_pieces() {
        let (_mgr, root, _ih, t) = three_file_torrent("filecheck-figure").await;
        t.rechecking.store(true, Ordering::SeqCst);
        t.begin_recheck_progress_of(2..3);
        assert_eq!(crate::rpc::dispatch::checking_progress(&t), Some(0.0));
        t.recheck_done.store(1, Ordering::SeqCst);
        assert_eq!(crate::rpc::dispatch::checking_progress(&t), Some(1.0));
        t.end_recheck_progress();
        t.rechecking.store(false, Ordering::SeqCst);
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A recheck of the torrent asked while a check of one file waits
    /// takes its place, where it used to be dropped as "one under way": its
    /// verdict covers every file.
    #[tokio::test]
    async fn a_torrent_recheck_takes_over_a_waiting_file_check() {
        let (mgr, root, ih, t) = three_file_torrent("filecheck-takeover").await;
        spoil(&root, "a", 0, 100);
        let hold = recheck_sem()
            .acquire_many(limits().torrents.load(Ordering::SeqCst) as u32)
            .await
            .unwrap();
        mgr.recheck_file(&ih, 2).expect("check of c queued");
        assert_eq!(t.recheck_scope(), Some(2..3));
        assert!(
            mgr.recheck_file(&ih, 0).is_err(),
            "a check of another file is refused while one is under way"
        );
        mgr.recheck(&ih).expect("check of the torrent queued");
        assert_eq!(t.recheck_scope(), Some(0..3), "the torrent's now");
        drop(hold);
        wait_recheck_end(&t).await;
        assert_eq!(held(&t), vec![1, 2], "piece 0, not c's, was judged");
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A recheck of the torrent asked as a check of one file ends is not
    /// lost and does not run beside another: the running check is read under
    /// the lock it ends under. Read before it, the file check ending in
    /// between left `rechecking` cleared under a check still running.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_torrent_recheck_asked_as_a_file_check_ends_is_kept() {
        let (mgr, root, ih, t) = three_file_torrent("filecheck-ending").await;
        spoil(&root, "a", 0, 100);
        let hold = recheck_sem()
            .acquire_many(limits().torrents.load(Ordering::SeqCst) as u32)
            .await
            .unwrap();
        mgr.recheck_file(&ih, 2).expect("check of c queued");

        // The file check is ending: it holds the lock while the torrent
        // recheck is asked, and lets go of the torrent under it.
        let ending = t.check_publish();
        let asked = {
            let (mgr, ih) = (mgr.clone(), ih);
            tokio::task::spawn_blocking(move || mgr.recheck(&ih))
        };
        // Not an await: the lock is held, and the ask waits on it from
        // another thread.
        std::thread::sleep(std::time::Duration::from_millis(100));
        t.check_gen.fetch_add(1, Ordering::SeqCst);
        t.end_recheck_progress();
        t.rechecking.store(false, Ordering::SeqCst);
        drop(ending);
        asked.await.unwrap().expect("recheck asked");

        assert!(t.rechecking.load(Ordering::SeqCst), "a check is on");
        assert_eq!(t.recheck_scope(), Some(0..3), "of the torrent");
        drop(hold);
        wait_recheck_end(&t).await;
        assert_eq!(held(&t), vec![1, 2], "its verdict covers piece 0");
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A seed added trusted has no piece map: a check of one file makes
    /// one, and the pieces it did not read are held, not lost -- the seed
    /// does not drop to the one file and download the rest again.
    #[tokio::test]
    async fn a_file_check_of_a_seed_with_no_piece_map_keeps_the_rest() {
        let (mgr, root, ih, t) = three_file_torrent_as("filecheck-seed", true);
        assert!(t.picker.get().is_none(), "a trusted seed carries none");
        spoil(&root, "a", 0, 100);
        spoil(&root, "c", 0, 100);

        assert_eq!(mgr.recheck_file(&ih, 2), Ok(FileCheck::File));
        wait_recheck_end(&t).await;
        assert_eq!(held(&t), vec![0, 1], "c's piece let go, a's not judged");
        assert!(mgr.recheck_file(&ih, 9).is_err(), "no such file");
        std::fs::remove_dir_all(&root).ok();
    }

    async fn wait_recheck_end(t: &Arc<TorrentState>) {
        for _ in 0..500 {
            if !t.rechecking.load(Ordering::SeqCst) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the recheck does not end");
    }

    /// Two folders of one filesystem are one disk, and a file not there yet
    /// is on the disk of the folder that will hold it.
    #[test]
    fn a_path_is_keyed_by_the_disk_it_is_on() {
        let root = std::env::temp_dir().join(format!("typhon_diskkey_{}", std::process::id()));
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        let a = disk_key(&root.join("a"));
        assert_eq!(a, disk_key(&root.join("b")), "same filesystem, same disk");
        assert_eq!(
            a,
            disk_key(&root.join("a").join("not").join("yet.mkv")),
            "a file not there yet is on its folder's disk"
        );
        assert!(!a.is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    /// Pruning the empty folders of a torrent never leaves its folder: a
    /// link in the tree is a name, not a folder to walk into and empty.
    #[cfg(unix)]
    #[test]
    fn pruning_empty_folders_does_not_follow_a_link_out() {
        let root = std::env::temp_dir().join(format!("typhon_prune_{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let folder = root.join("torrent");
        std::fs::create_dir_all(folder.join("empty_inside")).unwrap();
        std::fs::create_dir_all(root.join("outside").join("empty_beyond")).unwrap();
        std::os::unix::fs::symlink(root.join("outside"), folder.join("link")).unwrap();
        remove_empty_dirs_recursive(&folder);
        assert!(
            root.join("outside").join("empty_beyond").is_dir(),
            "a folder behind a link was removed"
        );
        assert!(
            !folder.join("empty_inside").exists(),
            "own empty folder stays"
        );
        assert!(folder.join("link").is_symlink(), "a link is left alone");
        std::fs::remove_dir_all(&root).ok();
    }

    /// One lock per disk, shared by everything on it.
    #[test]
    fn each_disk_has_one_lock() {
        let a = disk_sem("test:disk-a");
        assert!(Arc::ptr_eq(&a, &disk_sem("test:disk-a")));
        assert!(!Arc::ptr_eq(&a, &disk_sem("test:disk-b")));
        assert_eq!(a.available_permits(), disk_count("test:disk-a"));
        assert_eq!(
            disk_count("test:disk-a"),
            HDD_PER_DISK,
            "not a device: a hard drive"
        );
    }

    /// Linux's word on a disk: a whole disk's own queue, a partition's
    /// parent's; 0 is an SSD, anything else or nothing a hard drive, and a
    /// device of major 0 (FUSE, NFS, ZFS, overlay) is not asked at all.
    #[cfg(unix)]
    #[test]
    fn a_disk_is_an_ssd_only_when_linux_says_so() {
        let sys = std::env::temp_dir().join(format!("typhon_sysfs_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sys);
        let block = sys.join("block");
        let dev = sys.join("dev");
        for (disk, rota) in [("nvme0n1", "0\n"), ("sdc", "1\n")] {
            std::fs::create_dir_all(block.join(disk).join("queue")).unwrap();
            std::fs::write(block.join(disk).join("queue/rotational"), rota).unwrap();
        }
        std::fs::create_dir_all(block.join("sdc/sdc1")).unwrap();
        std::fs::create_dir_all(&dev).unwrap();
        std::os::unix::fs::symlink(block.join("nvme0n1"), dev.join("259:0")).unwrap();
        std::os::unix::fs::symlink(block.join("sdc/sdc1"), dev.join("8:33")).unwrap();

        assert_eq!(
            rotational_in(&dev, 259, 0),
            (DiskKind::Ssd, Some("nvme0n1".into()))
        );
        assert_eq!(
            rotational_in(&dev, 8, 33),
            (DiskKind::Hdd, Some("sdc1".into())),
            "a partition: its disk's queue"
        );
        assert_eq!(
            rotational_in(&dev, 0, 52),
            (DiskKind::Hdd, None),
            "no block device"
        );
        assert_eq!(rotational_in(&dev, 8, 99).0, DiskKind::Hdd, "not listed");
        std::fs::remove_dir_all(&sys).ok();
    }

    /// Left to the disk, a hard drive gets one check of four pieces and an
    /// SSD four of eight; a disk the OS does not describe is a hard drive.
    #[test]
    fn an_ssd_reads_more_at_once_than_a_hard_drive() {
        assert_eq!(limits().per_disk.load(Ordering::SeqCst), 0, "auto in tests");
        assert_eq!((DiskKind::Hdd.per_disk(), DiskKind::Hdd.pieces()), (1, 4));
        assert_eq!((DiskKind::Ssd.per_disk(), DiskKind::Ssd.pieces()), (4, 8));
        assert_eq!(disk_kind("root:c:").0, DiskKind::Hdd);
        assert_eq!(recheck_width_for("test:not-a-device"), HDD_PIECES);
    }

    /// A per-disk limit set to 0 in the config is auto (the variable is
    /// not read then); absent, the variable; then auto.
    #[test]
    fn a_per_disk_limit_of_zero_is_left_to_the_disk() {
        let unset = "TYPHON_TEST_NO_SUCH_LIMIT";
        assert_eq!(per_disk_from(Some(0), unset), None, "0 is auto");
        assert_eq!(per_disk_from(Some(3), unset), Some(3));
        assert_eq!(per_disk_from(Some(400), unset), Some(RECHECK_LIMIT_MAX));
        assert_eq!(per_disk_from(None, unset), None);
    }

    /// The global count: the config's when set, none at all by default or
    /// at 0 (the per-disk locks decide), and never over 64 when capped.
    #[test]
    fn the_global_recheck_count_is_uncapped_unless_set() {
        assert_eq!(torrents_from(Some(2)), 2, "the config's");
        assert_eq!(torrents_from(Some(0)), UNCAPPED, "0: no cap");
        assert_eq!(
            torrents_from(Some(400)),
            RECHECK_LIMIT_MAX,
            "a typo is capped"
        );
        // The variable is not set under test: no cap either.
        assert_eq!(torrents_from(None), UNCAPPED);
    }

    /// A limit set before any check has run (the config's, read at start)
    /// makes the semaphore at that count. It used to be made after the new
    /// count was stored and then "resized" from the old one, which it never
    /// had: from no cap down to 8 left it at 0, every check and proof waiting
    /// for permits that would never come.
    #[tokio::test]
    async fn a_limit_set_before_the_first_check_is_the_count() {
        for (start, to) in [(UNCAPPED, 8), (4, 8), (8, 4)] {
            let cell = OnceLock::new();
            let count = std::sync::atomic::AtomicUsize::new(start);
            set_count(&cell, &count, to);
            let sem = cell.get().expect("made");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            assert_eq!(
                sem.available_permits(),
                to,
                "from {start} to {to} on a semaphore not made yet"
            );
            assert_eq!(count.load(Ordering::SeqCst), to);
        }
    }

    /// A lower limit takes back what is free at once and the rest as checks
    /// end, without cutting one short; a higher one is there at once.
    #[tokio::test]
    async fn a_recheck_limit_is_changed_while_checks_run() {
        let sem = Arc::new(Semaphore::new(4));
        let running = sem.clone().acquire_many_owned(3).await.unwrap();
        resize_sem(&sem, 4, 1);
        assert_eq!(
            sem.available_permits(),
            0,
            "the free one went, the 3 checks go on"
        );
        drop(running);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(sem.available_permits(), 1, "once they end: 1");
        resize_sem(&sem, 1, 3);
        assert_eq!(sem.available_permits(), 3, "raised at once");
    }

    /// The review's case: all 4 slots busy, lowered to 2, raised back to 4
    /// before the checks end. The limit must end at 4 once they do.
    #[tokio::test]
    async fn a_lower_then_higher_limit_while_checks_run_ends_at_the_higher() {
        let sem = Arc::new(Semaphore::new(4));
        let running = sem.clone().acquire_many_owned(4).await.unwrap();
        resize_sem(&sem, 4, 2);
        resize_sem(&sem, 2, 4);
        drop(running);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(sem.available_permits(), 4, "the limit is back at 4");
        let all = sem.clone().try_acquire_many_owned(4);
        assert!(all.is_ok(), "four checks can run at once");
    }

    /// Variant: one check ends while the lowering still waits, then the limit
    /// goes back up, then the rest end.
    #[tokio::test]
    async fn a_limit_raised_while_a_lowering_waits_ends_at_the_higher() {
        let sem = Arc::new(Semaphore::new(4));
        let mut running = sem.clone().acquire_many_owned(4).await.unwrap();
        resize_sem(&sem, 4, 2);
        let one = running.split(1).unwrap();
        drop(one);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        resize_sem(&sem, 2, 4);
        drop(running);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(sem.available_permits(), 4, "the limit is back at 4");
    }

    /// ⭐ A torrent stopped while its recheck waited for the disk stayed under
    /// Checking, offered Start, and was checked later anyway. The stop calls
    /// the check off: the torrent reads as stopped at once, the check never
    /// runs, and what the torrent held is left as it was. A recheck asked
    /// afterwards runs normally.
    #[tokio::test]
    async fn a_stop_calls_off_a_queued_recheck() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("recheckstop");
        let state =
            |t: &Arc<TorrentState>| crate::rpc::dispatch::torrent_to_json(t)["state"].clone();
        let had = t.picker.get().unwrap().lock().unwrap().num_have();
        let key = torrent_disk_key(&t);
        let disk = disk_sem(&key)
            .acquire_many_owned(disk_count(&key) as u32)
            .await
            .unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        assert_eq!(state(&t), "checking_files");

        mgr.cancel_check(&ih);
        mgr.stop_torrent(&ih).unwrap();
        assert_eq!(state(&t), "paused", "stopped, not checking");
        assert_eq!(
            crate::rpc::dispatch::torrent_to_json(&t)["check_queued"],
            false,
            "nor waiting for a check"
        );
        assert!(!t.rechecking.load(Ordering::SeqCst));

        drop(disk);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(
            t.picker.get().unwrap().lock().unwrap().num_have(),
            had,
            "the check never ran: nothing changed"
        );
        assert_eq!(state(&t), "paused", "and it did not come back as checking");

        mgr.recheck(&ih).expect("a new recheck starts");
        wait_recheck_end(&t).await;
        assert_eq!(
            t.picker.get().unwrap().lock().unwrap().num_have(),
            2,
            "a recheck asked after the stop runs"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A stop releases a proof hold at once: the torrent no longer reads as
    /// checking, and the job, when its turn comes, sees it was called off. A
    /// hold taken after the stop holds again.
    #[tokio::test]
    async fn a_stop_releases_a_proof_hold() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("proofstop");
        let hold = t.hold_for_proof();
        assert!(t.held_for_proof());
        assert!(!hold.cancelled());
        mgr.cancel_check(&ih);
        assert!(!t.held_for_proof(), "released by the stop");
        assert!(hold.cancelled(), "and the job knows");
        let again = t.hold_for_proof();
        assert!(t.held_for_proof(), "a new proof holds again");
        assert!(!again.cancelled());
        drop((hold, again));
        assert!(!t.held_for_proof());
        std::fs::remove_dir_all(&root).ok();
    }

    /// The torrent's picker set to hold piece 0 alone, so that a verdict
    /// (both pieces) can be told from no verdict.
    fn hold_only_the_first_piece(t: &TorrentState) {
        let picker = t.picker.get().unwrap();
        let mut p = picker.lock().unwrap();
        p.reset_have();
        p.set_have(0);
    }

    fn num_have(t: &TorrentState) -> u32 {
        t.picker.get().unwrap().lock().unwrap().num_have()
    }

    /// What the Content tab shows under a check: the bytes of a file lying in
    /// pieces the check has read, nothing outside a check.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rechecked_bytes_follow_the_pieces_read() {
        let (_mgr, _root, _ih, t) = whole_two_piece_torrent("seenmap");
        wait_recheck_end(&t).await;
        assert_eq!(t.rechecked_bytes(0, 10), None, "no check, no figure");
        t.begin_recheck_progress();
        let pl = t.meta.piece_length as u64;
        assert_eq!(t.rechecked_bytes(0, pl * 2), Some(0), "nothing read yet");
        t.mark_rechecked(0);
        assert_eq!(t.rechecked_bytes(0, pl * 2), Some(pl), "piece 0 of 2");
        assert_eq!(t.rechecked_bytes(pl, pl), Some(0), "a file in piece 1");
        t.mark_rechecked(1);
        assert_eq!(t.rechecked_bytes(0, pl * 2), Some(pl * 2));
        t.end_recheck_progress();
        assert_eq!(t.rechecked_bytes(0, 10), None, "the map is dropped");
    }

    /// ⭐ A stop that landed once the check had read everything, between its
    /// last look at `check_gen` and its verdict, found nothing held there:
    /// the verdict went onto the stopped torrent and was written down. The
    /// last look is now made under the lock a stop takes, so a stop made
    /// while the check waits for it calls the verdict off.
    // The guard is held across the sleeps on purpose: it stands for the stop
    // that waits on the publish.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reads_that_finish_after_a_stop_cannot_publish() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("cancelverdict");
        wait_recheck_end(&t).await;
        hold_only_the_first_piece(&t);
        let gen = t.check_gen.load(Ordering::SeqCst);
        let held = t.check_publish();
        let check = {
            let (mgr, t) = (mgr.clone(), t.clone());
            tokio::spawn(async move { mgr.run_recheck(ih, t, gen, 4).await })
        };
        for _ in 0..500 {
            if t.recheck_done.load(Ordering::SeqCst) == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(t.recheck_done.load(Ordering::SeqCst), 2, "every piece read");
        // Time to reach the lock and wait there.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!check.is_finished(), "the verdict waits for the lock");
        // The stop, as `cancel_check` then `stop_torrent` make it.
        t.check_gen.fetch_add(1, Ordering::SeqCst);
        t.is_paused.store(true, Ordering::Relaxed);
        t.status
            .store(TorrentStatus::Stopped as u8, Ordering::Relaxed);
        drop(held);
        check.await.unwrap();
        assert_eq!(num_have(&t), 1, "the reads' verdict was not installed");
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Stopped as u8
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A check stopped while its reads are stuck on the disk gives the
    /// disk's turn back at once, not when the reads end: the next check of
    /// that disk would otherwise wait for a check nobody wants any more. The
    /// reads end later in the background, and publish nothing.
    #[test]
    fn a_stop_frees_the_disk_of_a_check_whose_reads_are_stuck() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        rt.block_on(async {
            let (mgr, root, ih, t) = whole_two_piece_torrent("cancelactive");
            wait_recheck_end(&t).await;
            hold_only_the_first_piece(&t);
            let key = torrent_disk_key(&t);
            let count = disk_count(&key) as u32;
            let disk = disk_sem(&key).acquire_many_owned(count).await.unwrap();
            mgr.recheck(&ih).expect("recheck starts");
            // It finds its disk (a stat, on the blocking pool), then waits for
            // it. The pool must be done with that before its one thread is
            // taken: it does not run its jobs in order, and a stat left behind
            // the blocker would never give the check its turn.
            let deadline = std::time::Duration::from_secs(30);
            tokio::task::yield_now().await;
            let pool = tokio::runtime::Handle::current().metrics();
            tokio::time::timeout(deadline, async {
                while pool.blocking_queue_depth() > 0
                    || pool.num_idle_blocking_threads() < pool.num_blocking_threads()
                {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the check finds its disk");
            // The pool's one thread taken: the check's reads cannot end.
            let (release, wait) = std::sync::mpsc::channel::<()>();
            let (entered, ready) = tokio::sync::oneshot::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                entered.send(()).unwrap();
                let _ = wait.recv();
            });
            ready.await.unwrap();
            drop(disk);
            // Every test of this process shares the disk's lock, so its turn can
            // come after theirs: the deadline is long, and only a failure waits
            // for it.
            let _ = tokio::time::timeout(deadline, async {
                while t.waiting_for_check() {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await;
            assert!(!t.waiting_for_check(), "the check has its turn");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            assert!(t.rechecking.load(Ordering::SeqCst));
            assert_eq!(
                t.recheck_done.load(Ordering::SeqCst),
                0,
                "its reads are stuck"
            );

            mgr.cancel_check(&ih);
            mgr.stop_torrent(&ih).unwrap();
            let turn =
                tokio::time::timeout(deadline, disk_sem(&key).acquire_many_owned(count)).await;
            assert!(
                turn.is_ok(),
                "the disk is given back while the reads are stuck"
            );
            drop(turn);

            release.send(()).unwrap();
            blocker.await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            assert_eq!(num_have(&t), 1, "the stuck reads published nothing");
            assert_eq!(t.recheck_done.load(Ordering::SeqCst), 0, "nor a figure");
            assert_eq!(crate::rpc::dispatch::torrent_to_json(&t)["state"], "paused");
            std::fs::remove_dir_all(&root).ok();
        });
    }

    /// A recheck cleared the fault the torrent showed when it started, so a
    /// check a stop called off left a torrent parked for an unmounted disk
    /// looking healthy, serving again, with nothing checked. The fault goes
    /// with the verdict now: called off, it stays; run, it goes.
    #[tokio::test]
    async fn a_cancelled_queued_recheck_keeps_the_fault() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("cancelfault");
        wait_recheck_end(&t).await;
        hold_only_the_first_piece(&t);
        t.park_absent("the disk is not mounted");
        let fault = t.error_msg.lock().unwrap().clone();
        let key = torrent_disk_key(&t);
        let disk = disk_sem(&key)
            .acquire_many_owned(disk_count(&key) as u32)
            .await
            .unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        mgr.cancel_check(&ih);
        mgr.stop_torrent(&ih).unwrap();
        drop(disk);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(
            *t.error_msg.lock().unwrap(),
            fault,
            "the fault is still shown"
        );
        assert!(
            t.serving_suspended.load(Ordering::Relaxed),
            "and still not served"
        );
        assert!(t.data_lost.load(Ordering::Relaxed));
        assert!(t.files_absent.load(Ordering::Relaxed));
        assert_eq!(num_have(&t), 1, "nothing checked, nothing changed");

        mgr.recheck(&ih).expect("a new recheck starts");
        wait_recheck_end(&t).await;
        assert!(
            t.error_msg.lock().unwrap().is_empty(),
            "a verdict clears it"
        );
        assert!(!t.serving_suspended.load(Ordering::Relaxed));
        assert!(!t.data_lost.load(Ordering::Relaxed));
        assert!(!t.files_absent.load(Ordering::Relaxed));
        assert_eq!(num_have(&t), 2);
        assert!(t.is_paused.load(Ordering::Relaxed), "and it stays stopped");
        std::fs::remove_dir_all(&root).ok();
    }

    /// A stopped torrent whose check finds pieces missing stays stopped: the
    /// incomplete verdict does not make it a download.
    #[tokio::test]
    async fn a_stopped_incomplete_recheck_stays_stopped() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("checkstoppedpartial");
        wait_recheck_end(&t).await;
        std::fs::OpenOptions::new()
            .write(true)
            .open(root.join("data").join("whole"))
            .unwrap()
            .set_len(16384)
            .unwrap();
        mgr.stop_torrent(&ih).unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        wait_recheck_end(&t).await;
        assert_eq!(num_have(&t), 1);
        assert!(t.is_paused.load(Ordering::Relaxed));
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Stopped as u8
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ Rechecks on one disk go one at a time. Four at once on a hard
    /// drive made it seek between them for every read, and each went at a
    /// fraction of the speed of one alone. The check waits for the disk,
    /// showing as checking, and runs once the disk is free.
    #[tokio::test]
    async fn a_recheck_waits_for_its_disk() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("recheckdisk");
        let key = torrent_disk_key(&t);
        let disk = disk_sem(&key)
            .acquire_many_owned(disk_count(&key) as u32)
            .await
            .unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(
            t.rechecking.load(Ordering::SeqCst),
            "still waiting for the disk"
        );
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Checking as u8,
            "and showing as checking meanwhile"
        );
        assert_eq!(t.recheck_done.load(Ordering::SeqCst), 0, "nothing read yet");
        let json = |t: &Arc<TorrentState>| crate::rpc::dispatch::torrent_to_json(t);
        assert_eq!(json(&t)["state"], "checking_files");
        assert_eq!(
            json(&t)["check_queued"],
            true,
            "shown waiting, not checking 0 %"
        );
        drop(disk);
        wait_recheck_end(&t).await;
        assert_eq!(
            json(&t)["check_queued"],
            false,
            "and no longer once it has run"
        );
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// The torrent of `whole_two_piece_torrent`, left a download one piece
    /// short, then its file whole again: what a check asked now has to find,
    /// and until it has the torrent is an incomplete one a start would fetch.
    async fn incomplete_before_its_check(
        tag: &str,
    ) -> (
        Arc<TorrentManager>,
        std::path::PathBuf,
        InfoHash,
        Arc<TorrentState>,
    ) {
        let (mgr, root, ih, t) = whole_two_piece_torrent(tag);
        wait_recheck_end(&t).await;
        let file = root.join("data").join("whole");
        let whole = std::fs::read(&file).unwrap();
        std::fs::write(&file, &whole[..16384]).unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        wait_recheck_end(&t).await;
        assert_eq!(num_have(&t), 1);
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8,
            "an incomplete download"
        );
        std::fs::write(&file, &whole).unwrap();
        (mgr, root, ih, t)
    }

    /// ⭐ A torrent held stopped while it was proven, its check asked behind a
    /// busy disk, then started (what `pathclaim` does at the end of a proof):
    /// the check stayed `Stopped` under the queue and the start made it a
    /// download, which fetched everything while the check waited, over data
    /// that was on disk. It stays under its check until the verdict, then is
    /// what the verdict says, having downloaded nothing.
    #[tokio::test]
    async fn a_torrent_started_under_a_queued_check_does_not_download_before_the_verdict() {
        let (mgr, root, ih, t) = incomplete_before_its_check("startqueued").await;
        mgr.stop_torrent(&ih).unwrap();
        let key = torrent_disk_key(&t);
        let disk = disk_sem(&key)
            .acquire_many_owned(disk_count(&key) as u32)
            .await
            .unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        assert!(t.rechecking.load(Ordering::SeqCst), "queued");
        assert!(t.is_paused.load(Ordering::Relaxed), "held stopped");

        mgr.start_torrent(&ih).unwrap();
        for _ in 0..3 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            assert!(t.rechecking.load(Ordering::SeqCst), "still queued");
            assert!(!t.is_paused.load(Ordering::Relaxed), "the pause is lifted");
            assert_eq!(
                t.status.load(Ordering::Relaxed),
                TorrentStatus::Checking as u8,
                "it downloads nothing while its check waits"
            );
            mgr.start_torrent(&ih).unwrap();
        }
        assert_eq!(t.total_downloaded.load(Ordering::Relaxed), 0);
        drop(disk);
        wait_recheck_end(&t).await;
        assert_eq!(num_have(&t), 2, "the check found what was on disk");
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8
        );
        assert_eq!(t.total_downloaded.load(Ordering::Relaxed), 0);
        std::fs::remove_dir_all(&root).ok();
    }

    /// The same torrent started all along, its check queued: a start (a slot
    /// freed, a resume) leaves it under the check, and a stop then a start
    /// of the queue managers' own (not the operator's) does not make it a
    /// download either.
    #[tokio::test]
    async fn a_running_torrent_with_a_queued_check_does_not_download_before_the_verdict() {
        let (mgr, root, ih, t) = incomplete_before_its_check("runqueued").await;
        let key = torrent_disk_key(&t);
        let disk = disk_sem(&key)
            .acquire_many_owned(disk_count(&key) as u32)
            .await
            .unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Checking as u8
        );
        mgr.start_torrent(&ih).unwrap();
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Checking as u8,
            "a start"
        );
        mgr.stop_torrent(&ih).unwrap();
        mgr.start_torrent(&ih).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Checking as u8,
            "a stop and a start"
        );
        assert_eq!(t.total_downloaded.load(Ordering::Relaxed), 0);
        drop(disk);
        wait_recheck_end(&t).await;
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8
        );
        assert_eq!(t.total_downloaded.load(Ordering::Relaxed), 0);
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A start landing after the verdict of a check is published and before
    /// the check lets go of `rechecking` (a held torrent, its check nearly
    /// instant, then started) lifted the pause, found `rechecking` set and
    /// returned: `Stopped`, not paused, never started or announced. The
    /// check is over for the start: it goes on, and the torrent is a seed by
    /// its verified bitfield.
    #[tokio::test]
    async fn a_start_after_the_verdict_but_before_the_flag_clears_starts_the_torrent() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("verdictwindow");
        wait_recheck_end(&t).await;
        mgr.recheck(&ih).expect("recheck starts");
        wait_recheck_end(&t).await;
        assert!(
            t.check_verdict_in.load(Ordering::SeqCst),
            "the verdict said so"
        );
        mgr.stop_torrent(&ih).unwrap();
        // The window: verdict published for a paused torrent, `rechecking`
        // not yet let go.
        t.rechecking.store(true, Ordering::SeqCst);
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Stopped as u8
        );
        mgr.start_torrent(&ih).unwrap();
        assert!(!t.is_paused.load(Ordering::Relaxed));
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8,
            "started by its verified bitfield"
        );
        t.rechecking.store(false, Ordering::SeqCst);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A torrent the operator stopped while its check waited stays stopped
    /// after the check is called off, and a start with no check owed any more
    /// is a plain start: the guard above does not hold a stopped torrent to
    /// a check that is gone.
    #[tokio::test]
    async fn a_stop_the_operator_asks_leaves_no_check_to_hold_a_start() {
        let (mgr, root, ih, t) = incomplete_before_its_check("userstop").await;
        let key = torrent_disk_key(&t);
        let disk = disk_sem(&key)
            .acquire_many_owned(disk_count(&key) as u32)
            .await
            .unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        mgr.stop_torrent_by_user(&ih).unwrap();
        assert!(!t.rechecking.load(Ordering::SeqCst));
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Stopped as u8
        );
        drop(disk);
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Stopped as u8,
            "the called-off check did not start it"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A recheck on a STOPPED torrent left it displayed as stopped for the
    /// whole verification, the disk busy and nothing saying why. The check has
    /// to show, stopped or not, and the torrent has to come back exactly as it
    /// was -- stopped, not started. The check is held at the semaphore so the
    /// state is read while it is certainly under way.
    #[tokio::test]
    async fn a_recheck_shows_as_checking_stopped_or_not_and_restores_the_state() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("recheckshown");
        let state =
            |t: &Arc<TorrentState>| crate::rpc::dispatch::torrent_to_json(t)["state"].clone();

        // Stopped.
        mgr.stop_torrent(&ih).unwrap();
        assert_eq!(state(&t), "paused");
        let hold = recheck_sem()
            .acquire_many(limits().torrents.load(Ordering::SeqCst) as u32)
            .await
            .unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        assert_eq!(
            state(&t),
            "checking_files",
            "a stopped torrent being checked"
        );
        assert!(
            t.is_paused.load(Ordering::Relaxed),
            "and it is still stopped underneath"
        );
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Stopped as u8,
            "the check did not start it"
        );
        drop(hold);
        wait_recheck_end(&t).await;
        assert_eq!(state(&t), "paused", "back to what it was");
        assert!(t.is_paused.load(Ordering::Relaxed));
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Stopped as u8,
            "not started"
        );
        assert_eq!(
            t.picker.get().unwrap().lock().unwrap().num_have(),
            2,
            "and the check did its work"
        );

        // Running.
        mgr.start_torrent(&ih).unwrap();
        let hold = recheck_sem()
            .acquire_many(limits().torrents.load(Ordering::SeqCst) as u32)
            .await
            .unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        assert_eq!(state(&t), "checking_files");
        drop(hold);
        wait_recheck_end(&t).await;
        assert_eq!(state(&t), "seeding");
        assert!(!t.is_paused.load(Ordering::Relaxed));
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A torrent added over data already on disk is saved with no piece
    /// held: what it has is the check's to say, and the check waits its turn.
    /// A restart in that wait used to load it as a download at 0 %, nothing
    /// queued to look at the disk, and fetch again bytes that were already
    /// there. The check owed is in the record, so the next start runs it --
    /// and once it has run, the start after that does not run it again.
    #[tokio::test]
    async fn a_check_still_queued_at_a_restart_runs_after_it() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("recheckrestart");
        let hold = recheck_sem()
            .acquire_many(limits().torrents.load(Ordering::SeqCst) as u32)
            .await
            .unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        // What a restart writes on its way out: the sweep, every torrent.
        mgr.flush_all_resume();
        assert_eq!(t.picker.get().unwrap().lock().unwrap().num_have(), 0);

        let reload = || {
            let again = Arc::new(TorrentManager::new(
                root.join("data").to_string_lossy().into_owned(),
                root.join("cfg")
                    .join("resume")
                    .to_string_lossy()
                    .into_owned(),
                Arc::new(crate::disk::DiskManager::new(16)),
            ));
            again.set_blob_source(mgr.blob_source.read().unwrap().clone().unwrap());
            assert_eq!(again.load_resume_data(), 1);
            let t = again.get(&ih).unwrap();
            (again, t)
        };

        let (again, t2) = reload();
        assert!(
            t2.rechecking.load(Ordering::SeqCst),
            "the check owed before the restart is under way after it"
        );
        drop(hold);
        wait_recheck_end(&t2).await;
        assert_eq!(t2.picker.get().unwrap().lock().unwrap().num_have(), 2);
        assert_eq!(
            t2.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8
        );
        // The first manager's check ends too, and writes its own verdict.
        wait_recheck_end(&t).await;
        drop(again);

        // Checked: the next start trusts the record and reads nothing.
        let (_third, t3) = reload();
        assert!(
            !t3.rechecking.load(Ordering::SeqCst),
            "a check that has run is not run at every start"
        );
        assert_eq!(
            t3.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// Until the writer of `queue_mark_write` has drained what it was given.
    async fn wait_mark_writes(mgr: &TorrentManager) {
        for _ in 0..500 {
            {
                let q = mgr.mark_writes.lock().unwrap();
                if q.0.is_empty() && !q.1 {
                    return;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the recheck mark was not written");
    }

    /// What the store says of `ih`'s `recheck_pending`.
    fn stored_mark(mgr: &TorrentManager, ih: &InfoHash) -> bool {
        let db = mgr.state_db.as_ref().expect("a state database");
        db.load_all()
            .into_iter()
            .find(|rd| rd.info_hash == hex_encode(ih))
            .expect("a record")
            .recheck_pending
    }

    /// A start reading the records `mgr` wrote, as a restart would.
    fn reloaded(mgr: &TorrentManager, root: &std::path::Path) -> Arc<TorrentManager> {
        let again = Arc::new(TorrentManager::new(
            root.join("data").to_string_lossy().into_owned(),
            root.join("cfg")
                .join("resume")
                .to_string_lossy()
                .into_owned(),
            Arc::new(crate::disk::DiskManager::new(16)),
        ));
        again.set_blob_source(mgr.blob_source.read().unwrap().clone().unwrap());
        assert_eq!(again.load_resume_data(), 1);
        again
    }

    /// ⭐ A check the user calls off is not owed any more: the stop clears the
    /// mark and writes it, so the next start does not run by itself the check
    /// that was stopped. Nothing but the mark's own writes reach the record
    /// here (no sweep, no shutdown flush): the stop's write is what the start
    /// reads.
    #[tokio::test]
    async fn a_check_the_user_calls_off_is_not_run_after_a_restart() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("recheckcalledoff");
        let hold = recheck_sem()
            .acquire_many(limits().torrents.load(Ordering::SeqCst) as u32)
            .await
            .unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        wait_mark_writes(&mgr).await;
        assert!(
            stored_mark(&mgr, &ih),
            "the mark is on disk before the check gets its turn"
        );

        mgr.stop_torrent_by_user(&ih).expect("stopped");
        assert!(!t.recheck_owed.load(Ordering::Relaxed));
        wait_mark_writes(&mgr).await;
        assert!(!stored_mark(&mgr, &ih), "and the stop's clearing is too");
        drop(hold);

        let again = reloaded(&mgr, &root);
        let t2 = again.get(&ih).unwrap();
        assert!(
            !t2.rechecking.load(Ordering::SeqCst),
            "the check the user stopped does not start again by itself"
        );
        assert!(!t2.recheck_owed.load(Ordering::Relaxed));
        std::fs::remove_dir_all(&root).ok();
    }

    /// A stop the user did not ask for (queues, share limits, rules) leaves
    /// the check owed: it is not the user calling it off.
    #[tokio::test]
    async fn an_automatic_stop_leaves_the_check_owed() {
        let (mgr, root, ih, _t) = whole_two_piece_torrent("recheckautostop");
        let hold = recheck_sem()
            .acquire_many(limits().torrents.load(Ordering::SeqCst) as u32)
            .await
            .unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        mgr.stop_torrent(&ih).expect("stopped");
        wait_mark_writes(&mgr).await;
        assert!(stored_mark(&mgr, &ih), "still owed on disk");

        let again = reloaded(&mgr, &root);
        let t2 = again.get(&ih).unwrap();
        assert!(
            t2.rechecking.load(Ordering::SeqCst),
            "the check still owed runs after the restart"
        );
        drop(hold);
        wait_recheck_end(&t2).await;
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A complete seed whose check was still waiting its turn (a bulk
    /// verify) at a restart, its disk not mounted at the reload: the owed
    /// check used to run at start, read nothing (the files are absent, not
    /// unreadable), publish 0 pieces, save it and clear its mark, and the
    /// seed came back at 0 % to download everything again. It is parked as a
    /// start parks a torrent on a missing disk, pieces and mark kept, and the
    /// check runs once the disk is back.
    #[tokio::test]
    async fn an_owed_check_over_a_disk_not_mounted_keeps_the_pieces() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("owedunmounted");
        mgr.recheck(&ih).expect("first check");
        wait_recheck_end(&t).await;
        // A seed loaded whole has no picker: all its pieces.
        let have = |t: &Arc<TorrentState>| {
            t.picker
                .get()
                .map_or(t.meta.num_pieces(), |p| p.lock().unwrap().num_have())
        };
        assert_eq!(have(&t), 2, "a complete seed");

        // Its next check waits behind the others, and the daemon stops.
        let hold = recheck_sem()
            .acquire_many(limits().torrents.load(Ordering::SeqCst) as u32)
            .await
            .unwrap();
        mgr.recheck(&ih).expect("recheck queued");
        mgr.flush_all_resume();
        // That process is gone: its queued check never runs.
        t.check_gen.fetch_add(1, Ordering::SeqCst);

        // The disk is not mounted at the next start.
        let data = root.join("data");
        let away = root.join("data-unmounted");
        // The engine keeps its files open; Windows refuses to move them.
        crate::disk::evict_fds(&data_files(&t));
        std::fs::rename(&data, &away).unwrap();
        let again = reloaded(&mgr, &root);
        let t2 = again.get(&ih).unwrap();
        drop(hold);
        wait_recheck_end(&t2).await;
        assert_eq!(have(&t2), 2, "the pieces stay");
        assert!(t2.files_absent.load(Ordering::Relaxed), "parked as absent");
        assert!(
            t2.recheck_owed.load(Ordering::SeqCst),
            "the check still owed"
        );
        again.flush_all_resume();
        assert!(stored_mark(&again, &ih), "and so says the record");
        let stored = again
            .state_db
            .as_ref()
            .unwrap()
            .load_all()
            .into_iter()
            .find(|rd| rd.info_hash == hex_encode(&ih))
            .unwrap();
        assert!(!stored.bitfield.is_empty(), "the record keeps its pieces");

        // The disk is back: the park lifts and the check runs.
        std::fs::rename(&away, &data).unwrap();
        let done = again.check_volumes(false);
        assert_eq!(done.owed, vec![ih], "the lift hands the owed check back");
        again.run_owed_checks(&done.owed);
        assert!(t2.rechecking.load(Ordering::SeqCst), "the check runs");
        wait_recheck_end(&t2).await;
        assert_eq!(have(&t2), 2);
        assert!(!t2.recheck_owed.load(Ordering::SeqCst), "its verdict is in");
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ The check shows how far it has got, in a field of its own: `progress`
    /// keeps saying what the torrent holds until the verdict lands (the *arr
    /// read it), and a verification of hours was a number that did not move.
    #[tokio::test]
    async fn a_recheck_publishes_how_far_it_has_got_in_its_own_field() {
        let (mgr, root, ih, t) = whole_two_piece_torrent("recheckprogress");
        let field = |t: &Arc<TorrentState>| {
            crate::rpc::dispatch::torrent_to_json(t)["checking_progress"].clone()
        };
        let progress =
            |t: &Arc<TorrentState>| crate::rpc::dispatch::torrent_to_json(t)["progress"].clone();
        assert!(field(&t).is_null(), "no check, no figure");

        // Queued: under way, nothing read yet. `progress` is what it was.
        let before = progress(&t);
        let hold = recheck_sem()
            .acquire_many(limits().torrents.load(Ordering::SeqCst) as u32)
            .await
            .unwrap();
        mgr.recheck(&ih).expect("recheck starts");
        assert_eq!(field(&t), 0.0);
        assert_eq!(progress(&t), before, "progress is not the check's figure");
        drop(hold);
        wait_recheck_end(&t).await;
        assert!(field(&t).is_null(), "and it goes back to null");

        // The pass itself counts the pieces it reads: run it on its own with
        // the flag up, and read the figure it leaves.
        t.rechecking.store(true, Ordering::SeqCst);
        let gen = t.check_gen.load(Ordering::SeqCst);
        mgr.run_recheck(ih, t.clone(), gen, 4).await;
        assert_eq!(field(&t), 1.0, "both pieces were read");
        t.rechecking.store(false, Ordering::SeqCst);
        assert!(field(&t).is_null());
        std::fs::remove_dir_all(&root).ok();
    }

    /// A recheck reads the files as they are now. A file put back by the user
    /// (deleted then written, or moved in: a new file under the same name) was
    /// read through the handle opened on the old one, so the recheck kept
    /// finding the piece wrong; removing and re-adding the torrent was the only
    /// way to see the new file.
    #[tokio::test]
    async fn a_recheck_reads_a_file_replaced_since_the_last_one() {
        let (mgr, root) = manager("recheckreplaced");
        let video: Vec<u8> = (0..16384u32).map(|i| (i % 241) as u8).collect();
        let nfo: Vec<u8> = (0..100u32).map(|i| (i % 7) as u8 + b'a').collect();
        let mut info = Vec::new();
        info.extend_from_slice(
            b"d5:filesld6:lengthi16384e4:pathl5:a.mkveed6:lengthi100e4:pathl5:a.nfoee\
              e4:name3:rel12:piece lengthi16384e6:pieces40:",
        );
        for piece in [&video[..], &nfo[..]] {
            let mut hasher = Sha1::new();
            hasher.update(piece);
            info.extend_from_slice(&hasher.finalize());
        }
        info.push(b'e');
        let mut bytes = b"d4:info".to_vec();
        bytes.extend_from_slice(&info);
        bytes.push(b'e');
        let blob = bytes.clone();
        mgr.set_blob_source(Arc::new(move |_: &str| Some(blob.clone())));
        let dir = root.join("data").join("rel");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.mkv"), &video).unwrap();
        // The wrong .nfo first: same size, other bytes.
        std::fs::write(dir.join("a.nfo"), vec![b'x'; 100]).unwrap();
        let save = root.join("data").to_string_lossy().into_owned();
        let ih = mgr
            .add_torrent_bytes(&bytes, &save, false, false)
            .expect("added")
            .0;
        let t = mgr.get(&ih).unwrap();
        let recheck = |t: Arc<TorrentState>| {
            let mgr = mgr.clone();
            async move {
                mgr.recheck(&ih).expect("recheck starts");
                for _ in 0..300 {
                    if !t.rechecking.load(Ordering::SeqCst) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                assert!(!t.rechecking.load(Ordering::SeqCst), "the recheck ends");
            }
        };
        recheck(t.clone()).await;
        let has = |p: u32| t.picker.get().unwrap().lock().unwrap().has_piece(p);
        assert!(has(0) && !has(1), "the wrong .nfo is found wrong");

        // The right one put in its place: a new file, not the old one rewritten.
        std::fs::remove_file(dir.join("a.nfo")).unwrap();
        std::fs::write(dir.join("a.nfo"), &nfo).unwrap();
        recheck(t.clone()).await;
        assert!(has(1), "the recheck sees the .nfo now on disk");
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8,
            "and the torrent is complete"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ A torrent parked in error has told its trackers `stopped` and will not
    /// be announced for half an hour. The recheck that brings it back must not
    /// wait for that: its announce goes out now, with a fresh `started`, so
    /// its peers come back instead of leaving it at 50% for the interval.
    /// Both ways in: lost data (`mark_data_lost`) and a refused write.
    #[tokio::test]
    async fn a_recheck_that_lifts_an_error_announces_started_now() {
        for cause in ["data_lost", "write_error"] {
            let (mgr, root) = manager(&format!("recheckerr-{cause}"));
            let data: Vec<u8> = (0..32768u32).map(|i| (i % 241) as u8).collect();
            // Piece 0 is on disk and good; piece 1 is on disk and wrong.
            let mut on_disk = data.clone();
            for b in on_disk[16384..].iter_mut() {
                *b ^= 0xFF;
            }
            std::fs::write(root.join("data").join("half"), &on_disk).unwrap();
            let mut info = Vec::new();
            info.extend_from_slice(
                b"d6:lengthi32768e4:name4:half12:piece lengthi16384e6:pieces40:",
            );
            for chunk in data.chunks(16384) {
                let mut hasher = Sha1::new();
                hasher.update(chunk);
                info.extend_from_slice(&hasher.finalize());
            }
            info.push(b'e');
            let mut bytes = b"d4:info".to_vec();
            bytes.extend_from_slice(&info);
            bytes.push(b'e');
            let blob = bytes.clone();
            mgr.set_blob_source(Arc::new(move |_: &str| Some(blob.clone())));
            let save = root.join("data").to_string_lossy().into_owned();
            let ih = mgr
                .add_torrent_bytes(&bytes, &save, false, false)
                .expect("added")
                .0;
            let t = mgr.get(&ih).unwrap();
            t.picker
                .get()
                .expect("a download has a picker")
                .lock()
                .unwrap()
                .set_have(0);
            t.announce_book
                .lock()
                .unwrap()
                .push(crate::torrent::meta::TrackerSlot {
                    key: 1,
                    started: true,
                    ..Default::default()
                });
            t.status
                .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);

            match cause {
                "data_lost" => t.mark_data_lost("sync failed"),
                _ => t.mark_write_error("disk full"),
            }
            assert_eq!(
                t.status.load(Ordering::Relaxed),
                TorrentStatus::Error as u8,
                "{cause}"
            );
            // The runner saw the error and said `stopped`: the trackers dropped us.
            t.announce_book.lock().unwrap()[0].started = false;
            t.pending_announce_event.store(0, Ordering::Relaxed);

            let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let a = asked.clone();
            mgr.set_announce_hook(Arc::new(move |_ih| {
                a.fetch_add(1, Ordering::Relaxed);
            }));

            mgr.recheck(&ih).expect("recheck starts");
            for _ in 0..300 {
                if !t.rechecking.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(
                !t.rechecking.load(Ordering::SeqCst),
                "{cause}: the recheck ended"
            );
            assert_eq!(
                t.status.load(Ordering::Relaxed),
                TorrentStatus::Downloading as u8,
                "{cause}"
            );

            assert_eq!(
                asked.load(Ordering::Relaxed),
                1,
                "{cause}: the torrent is back in work, so its announce is asked for now, not in 30 min"
            );
            assert_eq!(
                t.pending_announce_event.load(Ordering::Relaxed) & ANNOUNCE_EVENT_STOPPED,
                0,
                "{cause}: no departure is owed to a torrent that is back"
            );
            assert!(
                t.announce_book
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|s| !s.started && !s.stopped_owed),
                "{cause}: every tracker is owed a fresh started"
            );
            std::fs::remove_dir_all(&root).ok();
        }
    }

    /// ⭐ A recheck that finds the data whole is not a completion. Nothing was
    /// downloaded: no `completed` for the trackers, nothing on the channel the
    /// completion workflows listen to. Real data, a real hash, the real
    /// recheck -- and a witness that the channel does carry a completion, so
    /// the silence is the recheck's and not a dead receiver's.
    #[tokio::test]
    async fn a_recheck_that_finds_the_data_whole_is_not_a_completion() {
        let (mgr, root) = manager("recheckwhole");
        let mut completions = mgr.take_completion_receiver().expect("receiver");
        let data: Vec<u8> = (0..16384u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(root.join("data").join("whole"), &data).unwrap();
        let mut hasher = Sha1::new();
        hasher.update(&data);
        let mut info = Vec::new();
        info.extend_from_slice(b"d6:lengthi16384e4:name5:whole12:piece lengthi16384e6:pieces20:");
        info.extend_from_slice(&hasher.finalize());
        info.push(b'e');
        let mut bytes = b"d4:info".to_vec();
        bytes.extend_from_slice(&info);
        bytes.push(b'e');
        // The hashes a recheck compares against come from the store's copy of
        // the metainfo, never from memory: stand one in.
        let blob = bytes.clone();
        mgr.set_blob_source(Arc::new(move |_: &str| Some(blob.clone())));
        let save = root.join("data").to_string_lossy().into_owned();
        let ih = mgr
            .add_torrent_bytes(&bytes, &save, false, false)
            .expect("added")
            .0;
        let t = mgr.get(&ih).unwrap();

        mgr.recheck(&ih).expect("recheck starts");
        for _ in 0..200 {
            if t.status.load(Ordering::Relaxed) == TorrentStatus::Seeding as u8 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8,
            "verified whole"
        );
        assert!(
            completions.try_recv().is_err(),
            "a recheck is not a completion"
        );
        assert_eq!(
            t.pending_announce_event.load(Ordering::Relaxed)
                & crate::torrent::meta::ANNOUNCE_EVENT_COMPLETED,
            0,
            "and the trackers are not told `completed`"
        );

        // The witness: the download path's call does reach the receiver.
        t.notify_completed();
        assert_eq!(completions.try_recv().ok(), Some(ih));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn stopping_pauses_the_torrent_and_owes_the_trackers_a_departure() {
        let (mgr, root) = manager("stop");
        let ih = add(&mgr, &root, "stopme");
        mgr.start_torrent(&ih).expect("started");

        let t = mgr.get(&ih).unwrap();
        t.pending_announce_event.store(0, Ordering::Relaxed);
        assert!(!t.is_paused.load(Ordering::Relaxed));

        mgr.stop_torrent(&ih).expect("stopped");

        assert!(t.is_paused.load(Ordering::Relaxed));
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Stopped as u8
        );
        assert_eq!(
            t.pending_announce_event.load(Ordering::Relaxed),
            ANNOUNCE_EVENT_STOPPED,
            "a stop the trackers are never told about is a stop that did not happen for them"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn starting_lifts_the_pause() {
        let (mgr, root) = manager("start");
        let ih = add(&mgr, &root, "startme");
        let t = mgr.get(&ih).unwrap();
        assert!(t.is_paused.load(Ordering::Relaxed), "added stopped");

        mgr.start_torrent(&ih).expect("started");
        assert!(!t.is_paused.load(Ordering::Relaxed));

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn serving_can_be_suspended_and_resumed() {
        let (mgr, root) = manager("suspend");
        let ih = add(&mgr, &root, "susp");
        let t = mgr.get(&ih).unwrap();

        mgr.set_serving_suspended(&ih, true).expect("suspended");
        assert!(t.serving_suspended.load(Ordering::Relaxed));
        mgr.set_serving_suspended(&ih, false).expect("resumed");
        assert!(!t.serving_suspended.load(Ordering::Relaxed));

        std::fs::remove_dir_all(&root).ok();
    }

    /// Every verb refuses a torrent that is not here. Answering `Ok` would let
    /// a caller believe a stop, a start or a move that never happened.
    #[test]
    fn every_verb_refuses_a_torrent_that_is_not_here() {
        let (mgr, root) = manager("absent");
        let absent: InfoHash = [0x11; 20];

        assert!(mgr.start_torrent(&absent).is_err());
        assert!(mgr.stop_torrent(&absent).is_err());
        assert!(mgr.remove_torrent(&absent, true).is_err());
        assert!(mgr.set_serving_suspended(&absent, true).is_err());
        assert!(mgr.set_trackers(&absent, vec![]).is_err());
        assert!(mgr.set_save_path(&absent, "/tmp").is_err());
        assert!(mgr.recheck(&absent).is_err());
        assert!(mgr.export_state(&absent).is_none());
        assert!(!mgr.any_file_exists(&absent));
        assert!(!mgr.has(&absent));

        std::fs::remove_dir_all(&root).ok();
    }

    // -----------------------------------------------------------------------
    // Editing
    // -----------------------------------------------------------------------

    #[test]
    fn trackers_and_save_path_can_be_changed() {
        let (mgr, root) = manager("edit");
        let ih = add(&mgr, &root, "edit");
        let t = mgr.get(&ih).unwrap();

        let tiers = vec![
            vec!["https://first.example/announce".to_string()],
            vec!["https://second.example/announce".to_string()],
        ];
        mgr.set_trackers(&ih, tiers.clone()).expect("set");
        assert_eq!(*t.live_trackers.read(), tiers);

        mgr.set_save_path(&ih, "/somewhere/else").expect("set");
        assert_eq!(t.save_path.read().to_string_lossy(), "/somewhere/else");

        std::fs::remove_dir_all(&root).ok();
    }

    /// The same host in two tiers is one tracker holding one torrent. Counting
    /// it twice makes the tracker column disagree with the torrent list for no
    /// visible reason.
    #[test]
    fn a_host_in_two_tiers_counts_once_for_one_torrent() {
        let (mgr, root) = manager("hosts");
        let ih = add(&mgr, &root, "hosts");
        mgr.set_trackers(
            &ih,
            vec![
                vec!["https://same.example/announce".to_string()],
                vec!["https://same.example/announce2".to_string()],
            ],
        )
        .expect("set");

        let counts = mgr.tracker_host_counts();
        assert_eq!(counts.get("same.example").copied(), Some(1), "{counts:?}");

        std::fs::remove_dir_all(&root).ok();
    }

    fn walks(mgr: &TorrentManager) -> u64 {
        mgr.tracker_walks.load(Ordering::Relaxed)
    }

    /// The Trackers tab polls; each poll used to walk the whole catalogue.
    /// Calls close together must share one walk.
    #[test]
    fn tracker_host_counts_walks_the_catalogue_once_for_close_calls() {
        let (mgr, root) = manager("hosts-cache");
        add(&mgr, &root, "hosts-cache-a");
        add(&mgr, &root, "hosts-cache-b");

        let first = mgr.tracker_host_counts();
        for _ in 0..50 {
            assert_eq!(mgr.tracker_host_counts(), first);
        }
        assert_eq!(first.get("tracker.example").copied(), Some(2), "{first:?}");
        assert_eq!(walks(&mgr), 1, "51 calls, one walk");

        std::fs::remove_dir_all(&root).ok();
    }

    /// A torrent added stopped must have its row at once: the operator sets
    /// the passkey before the first announce. Adding and removing are seen on
    /// the next call, cache or not.
    #[test]
    fn tracker_host_counts_sees_an_added_torrent_with_a_new_host_at_once() {
        let (mgr, root) = manager("hosts-add");
        add(&mgr, &root, "hosts-add-a");
        assert_eq!(mgr.tracker_host_counts().len(), 1);

        let save = root.join("data").to_string_lossy().into_owned();
        let bytes = torrent_bytes("hosts-add-b", "https://fresh.example/announce", 16384);
        let (ih, _) = mgr
            .add_torrent_bytes(&bytes, &save, true, false)
            .expect("added");
        let counts = mgr.tracker_host_counts();
        assert_eq!(counts.get("fresh.example").copied(), Some(1), "{counts:?}");

        mgr.remove_torrent(&ih, false).expect("removed");
        let counts = mgr.tracker_host_counts();
        assert!(!counts.contains_key("fresh.example"), "{counts:?}");

        std::fs::remove_dir_all(&root).ok();
    }

    /// Every writer of a torrent's tracker list invalidates, the manager's own
    /// `set_trackers` and the ones that take the lock directly (workers, rules,
    /// the editor, MCP) alike: the guard is the single point.
    #[test]
    fn tracker_host_counts_sees_a_tracker_edit_at_once() {
        let (mgr, root) = manager("hosts-edit");
        let ih = add(&mgr, &root, "hosts-edit");
        assert!(mgr.tracker_host_counts().contains_key("tracker.example"));

        mgr.set_trackers(&ih, vec![vec!["https://one.example/announce".to_string()]])
            .expect("set");
        let counts = mgr.tracker_host_counts();
        assert_eq!(counts.get("one.example").copied(), Some(1), "{counts:?}");
        assert!(!counts.contains_key("tracker.example"), "{counts:?}");

        let t = mgr.get(&ih).unwrap();
        t.live_trackers.write()[0].push("https://two.example/announce".to_string());
        let counts = mgr.tracker_host_counts();
        assert_eq!(counts.get("two.example").copied(), Some(1), "{counts:?}");

        std::fs::remove_dir_all(&root).ok();
    }

    /// A count taken while an insert is under way -- after the torrent was
    /// built, before it is in the map -- must not be kept as the answer once
    /// the insert is done: the next call has to see the new host.
    #[test]
    fn tracker_host_counts_taken_during_an_insert_is_not_kept() {
        let (mgr, root) = manager("hosts-mid-insert");
        add(&mgr, &root, "hosts-mid-a");
        assert_eq!(mgr.tracker_host_counts().len(), 1);

        *mgr.before_map_insert.lock().unwrap() = Some(Box::new(|m: &TorrentManager| {
            let _ = m.tracker_host_counts();
        }));
        let save = root.join("data").to_string_lossy().into_owned();
        let bytes = torrent_bytes("hosts-mid-b", "https://fresh.example/announce", 16384);
        mgr.add_torrent_bytes(&bytes, &save, true, false)
            .expect("added");
        assert!(mgr.before_map_insert.lock().unwrap().is_none(), "hook ran");

        let counts = mgr.tracker_host_counts();
        assert_eq!(counts.get("fresh.example").copied(), Some(1), "{counts:?}");

        std::fs::remove_dir_all(&root).ok();
    }

    /// Same window for the 1 Hz tick: a sweep run while a torrent is being
    /// inserted must not leave the per-state counts without it until the next
    /// periodic sweep.
    #[test]
    fn a_sweep_during_an_insert_does_not_leave_the_counts_short() {
        let (mgr, root) = manager("rates-mid-insert");
        add(&mgr, &root, "rates-mid-a");
        mgr.update_rates();
        let held = |m: &TorrentManager| m.status_counts()[..STATUS_PAUSED].iter().sum::<usize>();
        assert_eq!(held(&mgr), 1);

        *mgr.before_map_insert.lock().unwrap() = Some(Box::new(|m: &TorrentManager| {
            m.update_rates();
        }));
        add(&mgr, &root, "rates-mid-b");
        assert!(mgr.before_map_insert.lock().unwrap().is_none(), "hook ran");

        mgr.update_rates();
        assert_eq!(held(&mgr), 2, "{:?}", mgr.status_counts());

        std::fs::remove_dir_all(&root).ok();
    }

    // -----------------------------------------------------------------------
    // The 1 Hz tick sees only the hot torrents
    // -----------------------------------------------------------------------

    fn visited(mgr: &TorrentManager) -> usize {
        mgr.visited_last_tick.load(Ordering::Relaxed)
    }

    fn hot_len(mgr: &TorrentManager) -> usize {
        mgr.link.hot.len()
    }

    /// A peer session on `ih`, registered the way a real one is.
    fn connect(mgr: &TorrentManager, ih: &InfoHash, n: u8) -> crate::torrent::meta::PeerGuard {
        let t = mgr.get(ih).expect("torrent");
        let addr: std::net::SocketAddr = format!("10.0.0.{n}:6881").parse().unwrap();
        let stats = Arc::new(crate::torrent::meta::PeerStats::new(
            addr,
            [n; 20],
            "test".into(),
            false,
            false,
        ));
        crate::torrent::meta::PeerGuard::new(t, stats)
    }

    fn sleep_past_the_rate_window() {
        std::thread::sleep(std::time::Duration::from_millis(650));
    }

    /// A torrent whose flag says hot but which is not in the set -- a
    /// peerless source marked it in the middle of an exit -- is put back by
    /// the next sweep as soon as it moves bytes.
    #[test]
    fn a_sweep_puts_back_a_moving_torrent_flagged_hot_but_out_of_the_set() {
        let (mgr, root) = manager("hot-stale-flag");
        let ih = add(&mgr, &root, "hot-stale-flag");
        mgr.update_rates();
        let t = mgr.get(&ih).unwrap();
        assert!(!mgr.link.hot.contains(&ih));

        // The state the lost window leaves: flag up, no entry.
        t.in_hot.store(true, Ordering::SeqCst);
        t.total_downloaded.fetch_add(1 << 20, Ordering::Relaxed);
        mgr.link.dirty.store(true, Ordering::Release);
        mgr.update_rates();
        assert!(mgr.link.hot.contains(&ih), "left out of the set");

        std::fs::remove_dir_all(&root).ok();
    }

    /// ⭐ N cold torrents and one hot one: a tick that is not a sweep looks at
    /// the one. The sweep, on the first call and then every 30 s, looks at all.
    #[test]
    fn a_tick_outside_the_sweep_visits_only_the_hot_torrents() {
        let (mgr, root) = manager("hot-visit");
        let hashes: Vec<InfoHash> = (0..40)
            .map(|i| add(&mgr, &root, &format!("cold{i:02}")))
            .collect();
        let _peer = connect(&mgr, &hashes[7], 1);
        assert_eq!(hot_len(&mgr), 1, "a peer registering is the way in");

        let t0 = std::time::Instant::now();
        mgr.update_rates_at(t0);
        assert_eq!(visited(&mgr), 40, "the first tick is always a sweep");
        for s in 1..=5 {
            mgr.update_rates_at(t0 + std::time::Duration::from_secs(s));
            assert_eq!(visited(&mgr), 1, "tick {s}: the hot torrent only");
        }
        mgr.update_rates_at(t0 + std::time::Duration::from_secs(31));
        assert_eq!(visited(&mgr), 40, "30 s on, a sweep again");
        mgr.update_rates_at(t0 + std::time::Duration::from_secs(32));
        assert_eq!(visited(&mgr), 1);

        // A torrent that comes or goes is a reason to count again at once.
        add(&mgr, &root, "late");
        mgr.update_rates_at(t0 + std::time::Duration::from_secs(33));
        assert_eq!(visited(&mgr), 41, "an add is counted on the next tick");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A torrent whose last peer left is not cold while a rate is non-zero:
    /// it leaves the set after both have fallen to zero, not before.
    #[test]
    fn a_torrent_that_lost_its_last_peer_stays_hot_until_its_rates_are_zero() {
        let (mgr, root) = manager("hot-exit");
        let ih = add(&mgr, &root, "leaver");
        let t = mgr.get(&ih).unwrap();
        let guard = connect(&mgr, &ih, 1);
        let t0 = std::time::Instant::now();
        let at = |s: u64| t0 + std::time::Duration::from_secs(s);

        mgr.update_rates_at(at(0)); // sweep: the rates are seeded
        t.total_uploaded.fetch_add(100_000, Ordering::Relaxed);
        sleep_past_the_rate_window();
        mgr.update_rates_at(at(1));
        assert!(t.upload_rate.get() > 0, "it uploaded");

        drop(guard);
        assert_eq!(t.peers_connected.load(Ordering::Relaxed), 0);
        mgr.update_rates_at(at(2));
        assert_eq!(visited(&mgr), 1);
        assert_eq!(hot_len(&mgr), 1, "no peer but a rate: still hot");
        assert_eq!(mgr.cached_torrents_uploading.load(Ordering::Relaxed), 1);

        sleep_past_the_rate_window();
        mgr.update_rates_at(at(3)); // nothing moved: the rate falls to 0
        assert_eq!(t.upload_rate.get(), 0);
        assert_eq!(hot_len(&mgr), 1, "it was not cold when this tick began");
        mgr.update_rates_at(at(4)); // now it is
        assert_eq!(visited(&mgr), 1);
        assert_eq!(hot_len(&mgr), 0, "no peer, both rates zero: out");
        mgr.update_rates_at(at(5));
        assert_eq!(visited(&mgr), 0, "and the tick no longer looks at it");

        // A new peer brings it back.
        let _again = connect(&mgr, &ih, 2);
        assert_eq!(hot_len(&mgr), 1);
        mgr.update_rates_at(at(6));
        assert_eq!(visited(&mgr), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ The figures read after a mix of ticks are the ones a direct recount
    /// gives: per-state counts, lifetime totals, what moved.
    #[test]
    fn the_counts_and_totals_equal_a_direct_recount_between_sweeps() {
        let (mgr, root) = manager("hot-exact");
        let hashes: Vec<InfoHash> = (0..12)
            .map(|i| add(&mgr, &root, &format!("mix{i:02}")))
            .collect();
        for (i, ih) in hashes.iter().enumerate() {
            let t = mgr.get(ih).unwrap();
            t.restore_lifetime(1_000 * i as u64, 10 * i as u64);
            if i % 3 == 0 {
                t.status
                    .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
            }
        }
        let t0 = std::time::Instant::now();
        let at = |s: u64| t0 + std::time::Duration::from_secs(s);
        let _p1 = connect(&mgr, &hashes[3], 1);
        let _p2 = connect(&mgr, &hashes[4], 2);
        mgr.update_rates_at(at(0));

        let recount = |mgr: &TorrentManager| {
            let mut counts = [0usize; STATUS_SLOTS];
            let (mut up, mut down) = (0u64, 0u64);
            mgr.for_each(|t| {
                let s = t.status.load(Ordering::Relaxed) as usize;
                counts[s.min(STATUS_PAUSED - 1)] += 1;
                if t.is_paused.load(Ordering::Relaxed) {
                    counts[STATUS_PAUSED] += 1;
                }
                up += t.total_uploaded.load(Ordering::Relaxed);
                down += t.total_downloaded.load(Ordering::Relaxed);
            });
            (counts, up, down)
        };
        let (counts, up, down) = recount(&mgr);
        assert_eq!(mgr.status_counts(), counts);
        assert_eq!(mgr.totals(), (up, down));

        let mut moved = (0u64, 0u64);
        for s in 1..=4u64 {
            for k in [3usize, 4] {
                let t = mgr.get(&hashes[k]).unwrap();
                t.total_uploaded.fetch_add(500 * s, Ordering::Relaxed);
                t.total_downloaded.fetch_add(20 * s, Ordering::Relaxed);
                moved.0 += 500 * s;
                moved.1 += 20 * s;
            }
            mgr.update_rates_at(at(s));
            assert_eq!(visited(&mgr), 2, "no sweep: the two peers only");
            let (counts, up, down) = recount(&mgr);
            assert_eq!(mgr.status_counts(), counts);
            assert_eq!(mgr.totals(), (up, down), "tick {s}");
            assert_eq!(mgr.moved(), moved, "tick {s}");
        }
        assert_eq!(mgr.cached_active_peers.load(Ordering::Relaxed), 2);
        assert_eq!(mgr.cached_torrents_with_peers.load(Ordering::Relaxed), 2);

        // A change of state is counted on the next tick, not 30 s later.
        let t3 = mgr.get(&hashes[3]).unwrap();
        t3.status
            .store(TorrentStatus::Stopped as u8, Ordering::Relaxed);
        t3.note_status_changed();
        mgr.update_rates_at(at(5));
        let (counts, up, down) = recount(&mgr);
        assert_eq!(mgr.status_counts(), counts);
        assert_eq!(mgr.totals(), (up, down));
        // And removal takes the torrent's history out of the totals.
        mgr.remove_torrent(&hashes[9], true).expect("removed");
        mgr.update_rates_at(at(6));
        let (counts, up, down) = recount(&mgr);
        assert_eq!(mgr.status_counts(), counts);
        assert_eq!(mgr.totals(), (up, down));

        // A sweep of the same state changes nothing.
        let before = (mgr.status_counts(), mgr.totals(), mgr.moved());
        mgr.update_rates_at(at(40));
        assert_eq!(before, (mgr.status_counts(), mgr.totals(), mgr.moved()));
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ Bytes moved in the second a torrent loses its last peer are counted
    /// in that tick, not lost with the torrent's place in the walk.
    #[test]
    fn bytes_moved_as_the_last_peer_leaves_are_counted() {
        let (mgr, root) = manager("hot-lastbytes");
        let ih = add(&mgr, &root, "lastbytes");
        let t = mgr.get(&ih).unwrap();
        let guard = connect(&mgr, &ih, 1);
        let t0 = std::time::Instant::now();
        mgr.update_rates_at(t0);
        t.total_uploaded.fetch_add(7_000, Ordering::Relaxed);
        t.total_downloaded.fetch_add(3_000, Ordering::Relaxed);
        drop(guard);
        mgr.update_rates_at(t0 + std::time::Duration::from_secs(1));
        assert_eq!(visited(&mgr), 1);
        assert_eq!(mgr.moved(), (7_000, 3_000), "the last second is in");
        assert_eq!(mgr.totals(), (7_000, 3_000));
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ Traffic that has no peer behind it -- a web seed's pieces -- enters
    /// the hot set where the piece lands, and one that was never announced to
    /// the set is credited, once, by the sweep.
    #[test]
    fn bytes_with_no_peer_behind_them_are_not_lost() {
        let (mgr, root) = manager("hot-webseed");
        let seeded = add(&mgr, &root, "webseeded");
        let silent = add(&mgr, &root, "silent");
        let t0 = std::time::Instant::now();
        let at = |s: u64| t0 + std::time::Duration::from_secs(s);
        mgr.update_rates_at(at(0));
        assert_eq!(hot_len(&mgr), 0);

        // What `commit` does after a web-seed piece.
        let t = mgr.get(&seeded).unwrap();
        t.total_downloaded.fetch_add(16_384, Ordering::Relaxed);
        t.mark_hot();
        mgr.update_rates_at(at(1));
        assert_eq!(visited(&mgr), 1);
        assert_eq!(mgr.moved(), (0, 16_384), "credited the second it landed");
        sleep_past_the_rate_window();
        t.total_downloaded.fetch_add(16_384, Ordering::Relaxed);
        mgr.update_rates_at(at(2));
        assert!(t.download_rate.get() > 0, "and it has a rate, with no peer");

        // A source nobody told the set about: the sweep is the net.
        mgr.get(&silent)
            .unwrap()
            .total_uploaded
            .fetch_add(500, Ordering::Relaxed);
        mgr.update_rates_at(at(3));
        assert_eq!(mgr.moved(), (0, 32_768), "not seen by a hot tick");
        mgr.update_rates_at(at(40));
        assert_eq!(mgr.moved(), (500, 32_768), "seen, once, by the sweep");
        assert_eq!(hot_len(&mgr), 2, "and now in the set");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A piece that lands through the commit path -- the one a web seed
    /// uses, with no peer connected -- puts the torrent in the set, and the
    /// very next tick credits it.
    #[tokio::test]
    async fn a_piece_committed_with_no_peer_puts_the_torrent_in_the_hot_set() {
        let (mgr, root, _ih, t) = whole_two_piece_torrent("hot-commit");
        wait_recheck_end(&t).await;
        let data: Vec<u8> = (0..32768u32).map(|i| (i % 241) as u8).collect();
        let t0 = std::time::Instant::now();
        mgr.update_rates_at(t0);
        assert_eq!(hot_len(&mgr), 0);

        let ok =
            crate::peer::download::commit_piece(&t, mgr.disk(), 0, data[..16384].to_vec()).await;
        assert!(ok);
        assert_eq!(t.peers_connected.load(Ordering::Relaxed), 0);
        assert_eq!(hot_len(&mgr), 1, "the piece is what brought it in");
        mgr.update_rates_at(t0 + std::time::Duration::from_secs(1));
        assert_eq!(visited(&mgr), 1);
        assert_eq!(mgr.moved(), (0, 16_384));
        std::fs::remove_dir_all(&root).ok();
    }

    /// A removed torrent leaves the set at once.
    #[test]
    fn a_removed_torrent_leaves_the_hot_set() {
        let (mgr, root) = manager("hot-removed");
        let ih = add(&mgr, &root, "doomed");
        let _peer = connect(&mgr, &ih, 1);
        assert_eq!(hot_len(&mgr), 1);
        mgr.remove_torrent(&ih, true).expect("removed");
        assert_eq!(hot_len(&mgr), 0);
        mgr.update_rates();
        assert_eq!(visited(&mgr), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A peer that comes and goes between the exit's flag-down and its removal
    /// from the set raised the flag and put the torrent back, which the removal
    /// then undid. The flag must not stay up over a torrent outside the set:
    /// the next peer would trust it and never put the torrent back.
    #[test]
    fn a_peer_that_comes_and_goes_during_an_exit_leaves_no_stale_flag() {
        let (mgr, root) = manager("hot-stale-exit");
        let ih = add(&mgr, &root, "stale-exit");
        mgr.update_rates();
        // Armed while the torrent is in the set: its first exit runs it.
        let ih2 = ih;
        *mgr.during_hot_exit.lock().unwrap() = Some(Box::new(move |m: &TorrentManager| {
            let p = connect(m, &ih2, 2);
            drop(p);
        }));
        {
            let _p = connect(&mgr, &ih, 1);
            assert_eq!(hot_len(&mgr), 1);
            mgr.update_rates();
        }
        for _ in 0..40 {
            mgr.update_rates();
            if mgr.during_hot_exit.lock().unwrap().is_none() {
                break;
            }
            sleep_past_the_rate_window();
        }
        assert!(mgr.during_hot_exit.lock().unwrap().is_none(), "no exit");

        let _last = connect(&mgr, &ih, 3);
        assert_eq!(hot_len(&mgr), 1, "a torrent with a peer is in the set");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A peer registering while the torrent is leaving the set must not be
    /// left outside it: peers come and go on one thread while another ticks.
    #[test]
    fn a_peer_registering_during_an_exit_is_not_left_outside_the_set() {
        let (mgr, root) = manager("hot-race");
        let ih = add(&mgr, &root, "racy");
        let t = mgr.get(&ih).unwrap();
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ticker = {
            let (mgr, done) = (mgr.clone(), done.clone());
            std::thread::spawn(move || {
                while !done.load(Ordering::Relaxed) {
                    mgr.update_rates();
                }
            })
        };
        for round in 0..3_000u32 {
            let guard = connect(&mgr, &ih, (round % 200) as u8 + 1);
            std::thread::yield_now();
            drop(guard);
        }
        let _last = connect(&mgr, &ih, 250);
        done.store(true, Ordering::Relaxed);
        ticker.join().unwrap();
        assert_eq!(t.peers_connected.load(Ordering::Relaxed), 1);
        mgr.update_rates();
        assert_eq!(hot_len(&mgr), 1, "a torrent with a peer is in the set");
        assert!(t.in_hot.load(Ordering::SeqCst));
        let _ = std::fs::remove_dir_all(root);
    }

    // -----------------------------------------------------------------------
    // Moving between engines
    // -----------------------------------------------------------------------

    /// Export and import are the two halves of a move between engines. The
    /// receiving side must end up with the same torrent, by hash and by name.
    #[test]
    fn a_torrent_exported_from_one_engine_imports_into_another() {
        let (from, root_a) = manager("export");
        let (into, root_b) = manager("import");
        let save = root_a.join("data").to_string_lossy().into_owned();
        let bytes = torrent_bytes("moving", "https://tracker.example/announce", 16384);
        let (ih, _) = from
            .add_torrent_bytes(&bytes, &save, true, false)
            .expect("added");

        // The receiving engine reads the metainfo from its store: resume data
        // carries the info hash, not the dict. In production that store is the
        // SQLite blob table; here it is the bytes we added.
        let blob = bytes.clone();
        into.set_blob_source(Arc::new(move |_hash: &str| Some(blob.clone())));

        let state = from.export_state(&ih).expect("exported");
        let (imported_ih, name) = into.import_state(&state).expect("imported");

        assert_eq!(imported_ih, ih, "the same torrent, by hash");
        assert_eq!(name, "moving");
        assert!(into.has(&ih));

        std::fs::remove_dir_all(&root_a).ok();
        std::fs::remove_dir_all(&root_b).ok();
    }

    /// Without a store there is no metainfo, and an import that guessed one
    /// would adopt a torrent it cannot verify. The refusal says which of the
    /// two is missing, because "import failed" sends an operator reading
    /// source.
    #[test]
    fn importing_without_a_store_refuses_and_says_why() {
        let (from, root_a) = manager("export-nostore");
        let (into, root_b) = manager("import-nostore");
        let ih = add(&from, &root_a, "orphan");
        let state = from.export_state(&ih).expect("exported");

        let err = into
            .import_state(&state)
            .expect_err("no store, no metainfo");
        assert!(err.contains("store"), "{err}");
        assert!(!into.has(&ih));

        std::fs::remove_dir_all(&root_a).ok();
        std::fs::remove_dir_all(&root_b).ok();
    }

    // -----------------------------------------------------------------------
    // Removing
    // -----------------------------------------------------------------------

    /// Removing flags the state before dropping it, so peer tasks holding an
    /// `Arc` see it and leave instead of going on serving -- and instead of
    /// `write_piece` recreating the files that were just deleted.
    #[test]
    fn removing_flags_the_state_before_forgetting_it() {
        let (mgr, root) = manager("remove");
        let ih = add(&mgr, &root, "goner");
        let held = mgr.get(&ih).expect("a peer task would hold this");

        mgr.remove_torrent(&ih, true).expect("removed");

        assert!(!mgr.has(&ih), "gone from the catalogue");
        assert_eq!(mgr.count(), 0);
        assert!(
            held.is_removed.load(Ordering::Relaxed),
            "the Arc a peer task still holds knows it is over"
        );
        assert!(
            mgr.remove_torrent(&ih, true).is_err(),
            "and twice is an error"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    /// `keep_data` is the difference between forgetting a torrent and deleting
    /// somebody's files. It has to be the one the caller asked for.
    #[test]
    fn keeping_the_data_leaves_the_file_where_it_is() {
        let (mgr, root) = manager("keepdata");
        let data = root.join("data");
        let ih = add(&mgr, &root, "kept");
        let file = data.join("kept");
        std::fs::write(&file, vec![0u8; 16384]).unwrap();
        assert!(mgr.any_file_exists(&ih), "the data is on disk");

        mgr.remove_torrent(&ih, true).expect("removed");
        assert!(file.exists(), "keep_data means keep the data");

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_torrent_with_no_data_on_disk_says_so() {
        let (mgr, root) = manager("nodata");
        let ih = add(&mgr, &root, "empty");
        assert!(
            !mgr.any_file_exists(&ih),
            "nothing was written, so a recheck would be all-miss and is skipped"
        );
        std::fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod manager_tests {
    use super::*;

    fn manager(tag: &str) -> (Arc<TorrentManager>, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "typhon-mgr-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let data = root.join("data");
        let resume = root.join("resume");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&resume).unwrap();
        let mgr = Arc::new(TorrentManager::new(
            data.to_string_lossy().into_owned(),
            resume.to_string_lossy().into_owned(),
            Arc::new(DiskManager::new(16)),
        ));
        (mgr, root)
    }

    /// Bencode lengths are COMPUTED. The piece hash varies with the name so
    /// two fixtures are two different torrents.
    fn torrent_bytes(name: &str, trackers: &[&str]) -> Vec<u8> {
        let mut info = Vec::new();
        info.extend_from_slice(format!("d6:lengthi16384e4:name{}:{name}", name.len()).as_bytes());
        info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
        let mut piece = [0xABu8; 20];
        piece[0] = name.as_bytes()[0];
        piece[1] = name.len() as u8;
        info.extend_from_slice(&piece);
        info.push(b'e');

        let mut out = Vec::new();
        out.push(b'd');
        if let Some(first) = trackers.first() {
            out.extend_from_slice(format!("8:announce{}:{first}", first.len()).as_bytes());
        }
        if trackers.len() > 1 {
            out.extend_from_slice(b"13:announce-listl");
            for t in trackers {
                out.extend_from_slice(format!("l{}:{t}e", t.len()).as_bytes());
            }
            out.push(b'e');
        }
        out.extend_from_slice(b"4:info");
        out.extend_from_slice(&info);
        out.push(b'e');
        out
    }

    fn add(mgr: &Arc<TorrentManager>, name: &str) -> InfoHash {
        mgr.add_torrent_bytes(
            &torrent_bytes(name, &["https://tracker.example/announce"]),
            "/tmp",
            true,
            true,
        )
        .unwrap_or_else(|e| panic!("add {name}: {e}"))
        .0
    }

    /// ⭐ A torrent removed while it downloads keeps nothing in flight, even
    /// while a session still holds its state: the pieces go with the removal,
    /// the engine's counters say so, and the lingering session asks for no
    /// more.
    #[test]
    fn a_torrent_removed_mid_download_keeps_no_piece_in_flight() {
        let (mgr, root) = manager("remove-inflight");
        let blob = torrent_bytes("delta", &["https://tracker.example/announce"]);
        let ih = mgr
            .add_torrent_bytes(&blob, &root.join("data").to_string_lossy(), true, false)
            .unwrap()
            .0;
        let t = mgr.get(&ih).unwrap();
        let picker = t.picker.get().expect("a download has a picker").clone();
        picker.lock().unwrap().start_piece(0, 16384, 16384, 41);
        picker.lock().unwrap().receive_block(0, 0, &[0u8; 8192]); // refused: wrong size
        assert_eq!(
            mgr.piece_mem().pieces(),
            1,
            "the engine counts the picker it adopted"
        );
        // A second torrent's piece, to show the removal takes only its own.
        let other = mgr
            .add_torrent_bytes(
                &torrent_bytes("echo", &["https://tracker.example/announce"]),
                &root.join("data").to_string_lossy(),
                true,
                false,
            )
            .unwrap()
            .0;
        mgr.get(&other)
            .unwrap()
            .picker
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .start_piece(0, 16384, 16384, 42);
        assert_eq!(mgr.piece_mem().pieces(), 2);

        // `t` stands for a session still holding the torrent.
        mgr.remove_torrent(&ih, true).expect("removed");
        assert_eq!(picker.lock().unwrap().in_flight(), (0, 0));
        assert_eq!(
            (mgr.piece_mem().pieces(), mgr.piece_mem().bytes()),
            (1, 0),
            "only the other torrent's"
        );

        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        t.is_paused.store(false, Ordering::Relaxed);
        let mut dl =
            crate::peer::download::DownloadState::new(t.clone(), Arc::new(DiskManager::new(4)));
        dl.on_have_all();
        dl.on_unchoke();
        assert!(
            dl.get_requests().is_empty(),
            "a removed torrent asks for nothing"
        );
        drop(dl);
        drop(t);
        drop(picker);
        mgr.remove_torrent(&other, true).expect("removed");
        assert_eq!((mgr.piece_mem().pieces(), mgr.piece_mem().bytes()), (0, 0));
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ The header reads totals once a second per tab; they must be the same
    /// number whether they come from the walk or from the cache, and a reader
    /// that arrives before the first tick must not be handed a zero.
    #[test]
    fn totals_are_exact_before_the_first_tick_and_cached_after() {
        let (mgr, root) = manager("totals");
        let a = add(&mgr, "alpha");
        let b = add(&mgr, "bravo");
        mgr.get(&a)
            .unwrap()
            .total_uploaded
            .store(1_000, Ordering::Relaxed);
        mgr.get(&b)
            .unwrap()
            .total_uploaded
            .store(234, Ordering::Relaxed);
        mgr.get(&b)
            .unwrap()
            .total_downloaded
            .store(56, Ordering::Relaxed);
        assert_eq!(mgr.len(), 2);
        assert_eq!(
            mgr.totals(),
            (1_234, 56),
            "before any tick: counted in place"
        );
        mgr.update_rates();
        assert_eq!(
            mgr.totals(),
            (1_234, 56),
            "after a tick: same figure, from the cache"
        );
        mgr.get(&a)
            .unwrap()
            .total_uploaded
            .store(2_000, Ordering::Relaxed);
        assert_eq!(mgr.totals(), (1_234, 56), "between ticks the cache holds");
        mgr.update_rates();
        assert_eq!(mgr.totals(), (2_234, 56));
        assert_eq!(
            mgr.count_where(|t| t.total_downloaded.load(Ordering::Relaxed) > 0),
            1
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn hex_round_trips_an_info_hash() {
        let ih: InfoHash = [0x0f; 20];
        let hex = hex_encode(&ih);
        assert_eq!(hex.len(), 40);
        assert_eq!(hex_decode(&hex).unwrap(), ih);
    }

    /// ⭐ A hash that is not 40 hex characters is not a hash. Accepting a
    /// short one would address a torrent nobody asked for.
    #[test]
    fn a_hash_of_the_wrong_shape_is_refused() {
        assert!(hex_decode("").is_err());
        assert!(hex_decode(&"0".repeat(39)).is_err());
        assert!(hex_decode(&"0".repeat(41)).is_err());
        assert!(hex_decode(&"z".repeat(40)).is_err(), "not hex");
    }

    #[test]
    fn hex_decoding_is_case_insensitive() {
        let upper = "AABBCCDDEEFF00112233445566778899AABBCCDD";
        let lower = upper.to_lowercase();
        assert_eq!(hex_decode(upper).unwrap(), hex_decode(&lower).unwrap());
    }

    /// An empty manager holds nothing and says so consistently across every
    /// way of asking.
    #[test]
    fn an_empty_manager_is_consistently_empty() {
        let (mgr, root) = manager("empty");
        assert_eq!(mgr.count(), 0);
        assert!(mgr.all().is_empty());
        assert!(!mgr.has(&[0u8; 20]));
        assert!(mgr.get(&[0u8; 20]).is_none());
        assert!(mgr.tracker_host_counts().is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_added_torrent_is_visible_through_every_accessor() {
        let (mgr, root) = manager("added");
        let ih = add(&mgr, "alpha");
        assert_eq!(mgr.count(), 1);
        assert!(mgr.has(&ih));
        assert!(mgr.get(&ih).is_some());
        assert_eq!(mgr.all().len(), 1);
        assert_eq!(mgr.all()[0].info_hash, ih);
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ The per-tracker counts key every obligation and every breaker. One
    /// torrent on one tracker is ONE count, not one per tier.
    #[test]
    fn the_tracker_counts_add_up_to_the_library() {
        let (mgr, root) = manager("counts");
        add(&mgr, "alpha");
        add(&mgr, "bravo");
        let counts = mgr.tracker_host_counts();
        let total: i64 = counts.values().sum();
        assert_eq!(total, 2, "got {counts:?}");
        assert_eq!(counts.get("tracker.example").copied(), Some(2));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn removing_a_torrent_takes_it_out_of_the_catalogue() {
        let (mgr, root) = manager("remove");
        let ih = add(&mgr, "alpha");
        mgr.remove_torrent(&ih, true).expect("removed");
        assert_eq!(mgr.count(), 0);
        assert!(!mgr.has(&ih));
        let _ = std::fs::remove_dir_all(root);
    }

    /// Removing something that is not here is an error, never a silent
    /// success that would report work nobody did.
    #[test]
    fn removing_a_torrent_that_is_not_here_is_an_error() {
        let (mgr, root) = manager("remove-absent");
        assert!(mgr.remove_torrent(&[9u8; 20], true).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn starting_and_stopping_a_torrent_that_is_not_here_is_an_error() {
        let (mgr, root) = manager("startstop-absent");
        assert!(mgr.start_torrent(&[9u8; 20]).is_err());
        assert!(mgr.stop_torrent(&[9u8; 20]).is_err());
        assert!(mgr.set_serving_suspended(&[9u8; 20], true).is_err());
        assert!(mgr.set_save_path(&[9u8; 20], "/tmp").is_err());
        assert!(mgr.set_trackers(&[9u8; 20], vec![]).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_torrent_can_be_stopped_and_started_again() {
        let (mgr, root) = manager("startstop");
        let ih = add(&mgr, "alpha");
        mgr.stop_torrent(&ih).expect("stopped");
        mgr.start_torrent(&ih).expect("started");
        assert!(mgr.has(&ih), "it is still in the catalogue either way");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ Replacing the tracker list REPLACES it. Appending instead is how a
    /// torrent ends up announcing to a tracker the operator removed.
    #[test]
    fn setting_the_trackers_replaces_the_list() {
        let (mgr, root) = manager("trackers");
        let ih = add(&mgr, "alpha");
        mgr.set_trackers(
            &ih,
            vec![vec!["https://other.example/announce".to_string()]],
        )
        .expect("set");
        let counts = mgr.tracker_host_counts();
        assert_eq!(
            counts.get("other.example").copied(),
            Some(1),
            "got {counts:?}"
        );
        assert!(
            !counts.contains_key("tracker.example"),
            "the old host is gone: {counts:?}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_save_path_can_be_rewritten() {
        let (mgr, root) = manager("savepath");
        let ih = add(&mgr, "alpha");
        mgr.set_save_path(&ih, "/tmp/moved").expect("set");
        let t = mgr.get(&ih).unwrap();
        assert_eq!(t.save_path.read().to_string_lossy(), "/tmp/moved");
        let _ = std::fs::remove_dir_all(root);
    }

    /// The row the state database holds for `ih`.
    fn stored(mgr: &TorrentManager, ih: &InfoHash) -> fastresume::ResumeData {
        let hex = hex_encode(ih);
        mgr.state_db
            .as_ref()
            .expect("state db")
            .load_all()
            .into_iter()
            .find(|r| r.info_hash == hex)
            .expect("row")
    }

    /// Make a persisted torrent dirty again, so the next sweep collects it.
    fn make_dirty(mgr: &TorrentManager, ih: &InfoHash) {
        mgr.save_all_resume();
        mgr.get(ih)
            .unwrap()
            .total_uploaded
            .fetch_add(4096, Ordering::Relaxed);
    }

    /// ⭐ An edit that lands while a sweep is between "look at the torrent"
    /// and "commit the row" must not be overwritten by the older copy. The
    /// sweep is split in two so the test can place the edit exactly there.
    #[test]
    fn a_tracker_edit_during_a_sweep_is_not_overwritten() {
        let (mgr, root) = manager("race-trackers");
        let ih = add(&mgr, "alpha");
        make_dirty(&mgr, &ih);
        let db = mgr.state_db.clone().unwrap();

        let swept = mgr.collect_dirty();
        let new = vec![vec!["https://tracker2.example/announce".to_string()]];
        mgr.set_trackers(&ih, new.clone()).expect("set");
        mgr.commit_dirty(&db, swept, 1, std::time::Instant::now());

        assert_eq!(stored(&mgr, &ih).trackers, new, "the edit survived");
        mgr.save_all_resume();
        assert_eq!(
            stored(&mgr, &ih).trackers,
            new,
            "and a later sweep keeps it"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// Rows whose metainfo is absent can be thousands (a state row left
    /// behind by a removal); they fill the list. A record the loader REFUSED
    /// holds a row of the store and a torrent that never loads: it must still
    /// be listed, not only counted.
    #[test]
    fn a_refused_record_is_listed_even_when_skipped_rows_fill_the_list() {
        let (mgr, root) = manager("issues-cap");
        for i in 0..(MAX_STARTUP_ISSUES + 50) {
            mgr.note_startup_issue(&format!("{i:040x}"), "resume_skipped", "no metainfo".into());
        }
        mgr.note_startup_issue("ff", "resume_refused", "blob disagrees".into());
        let (n, issues) = mgr.startup_issues();
        assert_eq!(n, MAX_STARTUP_ISSUES + 51, "all counted");
        assert!(
            issues.iter().any(|i| i.kind == "resume_refused"),
            "the refused record is listed"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A sweep landing while a removal is half done (row deleted, torrent
    /// still in the map) must not write the row back.
    #[test]
    fn a_sweep_during_a_removal_does_not_bring_the_row_back() {
        let (mgr, root) = manager("race-remove-window");
        let ih = add(&mgr, "alpha");
        make_dirty(&mgr, &ih);
        let m2 = mgr.clone();
        *mgr.remove_window_hook.lock().unwrap() = Some(Box::new(move || m2.save_all_resume()));
        mgr.remove_torrent_timed(&ih, true).0.expect("removed");
        let hex = hex_encode(&ih);
        let db = mgr.state_db.as_ref().unwrap();
        assert!(
            !db.load_all().iter().any(|r| r.info_hash == hex),
            "the removed torrent's row came back"
        );
        mgr.save_all_resume();
        assert!(!db.load_all().iter().any(|r| r.info_hash == hex));
        let _ = std::fs::remove_dir_all(root);
    }

    /// An immediate edit (not a sweep) landing in the same window must not
    /// write the row back either, and must say it did not take.
    #[test]
    fn an_edit_during_a_removal_does_not_bring_the_row_back() {
        let (mgr, root) = manager("race-remove-edit");
        let ih = add(&mgr, "alpha");
        make_dirty(&mgr, &ih);
        let seen: Arc<std::sync::Mutex<Option<Result<(), String>>>> = Default::default();
        let (m2, s2) = (mgr.clone(), seen.clone());
        *mgr.remove_window_hook.lock().unwrap() = Some(Box::new(move || {
            let r = m2.set_trackers(&ih, vec![vec!["https://tracker2.example/a".into()]]);
            *s2.lock().unwrap() = Some(r);
        }));
        mgr.remove_torrent_timed(&ih, true).0.expect("removed");
        let hex = hex_encode(&ih);
        let db = mgr.state_db.as_ref().unwrap();
        assert!(
            !db.load_all().iter().any(|r| r.info_hash == hex),
            "an edit made during the removal brought the row back"
        );
        let r = seen.lock().unwrap().take().expect("the hook ran");
        assert!(r.is_err(), "the edit claimed to take: {r:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Same window, legacy store (no database): the JSON sweep skips a
    /// torrent being removed.
    #[test]
    fn a_json_sweep_during_a_removal_does_not_bring_the_file_back() {
        let (mut mgr, root) = manager("race-remove-json");
        Arc::get_mut(&mut mgr).expect("sole owner").state_db = None;
        let ih = add(&mgr, "alpha");
        mgr.save_all_resume();
        let file_back = || {
            std::fs::read_dir(root.join("resume")).unwrap().any(|e| {
                e.unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(&hex_encode(&ih))
            })
        };
        assert!(file_back(), "the legacy sweep wrote the file");
        let m2 = mgr.clone();
        *mgr.remove_window_hook.lock().unwrap() = Some(Box::new(move || m2.save_all_resume()));
        mgr.remove_torrent_timed(&ih, true).0.expect("removed");
        assert!(!file_back(), "the removed torrent's file came back");
        let _ = std::fs::remove_dir_all(root);
    }

    /// The other interleaving: the sweep collected the torrent, then it was
    /// removed, then the sweep commits.
    #[test]
    fn a_sweep_collected_before_a_removal_does_not_bring_the_row_back() {
        let (mgr, root) = manager("race-remove-collected");
        let ih = add(&mgr, "alpha");
        make_dirty(&mgr, &ih);
        let db = mgr.state_db.clone().unwrap();
        let swept = mgr.collect_dirty();
        assert_eq!(swept, vec![ih]);
        mgr.remove_torrent_timed(&ih, true).0.expect("removed");
        mgr.commit_dirty(&db, swept, 1, std::time::Instant::now());
        let hex = hex_encode(&ih);
        assert!(!db.load_all().iter().any(|r| r.info_hash == hex));
        let _ = std::fs::remove_dir_all(root);
    }

    /// The JSON written when a database `put` fails is NOT read at the next
    /// start while the table has rows. This pins that, because it is why
    /// `try_persist` answers Err for such a write: the change is not kept.
    #[test]
    fn the_json_fallback_is_not_read_at_restart_while_the_table_has_rows() {
        let (mgr, root) = manager("fallback-restart");
        let ih = add(&mgr, "alpha");
        mgr.save_all_resume();
        let mut rd = stored(&mgr, &ih);
        rd.total_uploaded = 777_777;
        fastresume::try_save(&mgr.resume_dir, &ih, &rd).expect("json write");
        let loaded = mgr.load_state_records();
        let got = loaded
            .iter()
            .find(|r| r.info_hash == hex_encode(&ih))
            .expect("row");
        assert_ne!(got.total_uploaded, 777_777, "the JSON fallback was read");
        let _ = std::fs::remove_dir_all(root);
    }

    /// The worst case: a restart would look for the files at the old path.
    #[test]
    fn a_save_path_edit_during_a_sweep_is_not_overwritten() {
        let (mgr, root) = manager("race-savepath");
        let ih = add(&mgr, "alpha");
        make_dirty(&mgr, &ih);
        let db = mgr.state_db.clone().unwrap();

        let swept = mgr.collect_dirty();
        mgr.set_save_path(&ih, "/tmp/moved").expect("set");
        mgr.commit_dirty(&db, swept, 1, std::time::Instant::now());

        assert_eq!(stored(&mgr, &ih).save_path, "/tmp/moved");
        mgr.save_all_resume();
        assert_eq!(stored(&mgr, &ih).save_path, "/tmp/moved");
        let _ = std::fs::remove_dir_all(root);
    }

    /// What a sweep wrote is a mark on the torrent itself: set by the sweep,
    /// cleared when pieces it vouched for are retracted (so the next sweep
    /// rewrites the row), and never the 0 that means "nothing written".
    #[test]
    fn the_saved_mark_lives_on_the_torrent() {
        let (mgr, root) = manager("saved-mark");
        let ih = add(&mgr, "alpha");
        let t = mgr.get(&ih).unwrap();
        mgr.save_all_resume();
        assert_ne!(t.saved_fingerprint.load(Ordering::Relaxed), 0, "not marked");
        assert!(mgr.collect_dirty().is_empty(), "dirty right after a sweep");

        mgr.retract_pieces(&ih, &[], "test");
        assert_eq!(t.saved_fingerprint.load(Ordering::Relaxed), 0);
        assert_eq!(
            mgr.collect_dirty(),
            vec![ih],
            "a retract must rewrite the row"
        );
        mgr.save_all_resume();
        assert!(mgr.collect_dirty().is_empty());

        let fp = fingerprint_of(&t);
        assert_eq!(fp.digest(), fp.digest());
        assert_ne!(
            fp.digest(),
            statedb::Fingerprint {
                num_have: fp.num_have + 1,
                ..fp
            }
            .digest()
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// The fingerprint sees what the immediate edits change, so a row that
    /// ever differs from memory in one of them is rewritten by the next
    /// sweep; and it does not move on its own, so no torrent turns dirty
    /// for nothing.
    #[test]
    fn the_fingerprint_follows_the_edits_and_only_them() {
        let (mgr, root) = manager("fp-edits");
        let ih = add(&mgr, "alpha");
        let t = mgr.get(&ih).unwrap();
        let base = fingerprint_of(&t);
        assert!(base == fingerprint_of(&t), "stable while nothing is edited");

        mgr.set_trackers(&ih, vec![vec!["https://tracker2.example/a".into()]])
            .unwrap();
        let after_trackers = fingerprint_of(&t);
        assert!(after_trackers != base, "trackers");
        mgr.set_save_path(&ih, "/tmp/elsewhere").unwrap();
        let after_path = fingerprint_of(&t);
        assert!(after_path != after_trackers, "save path");
        mgr.update_download_order(&ih, |o| o.sequential = true)
            .unwrap();
        assert!(fingerprint_of(&t) != after_path, "download order");

        // Nothing dirty after the edits were saved, and a sweep with nothing
        // moved collects nothing.
        mgr.save_all_resume();
        assert!(mgr.collect_dirty().is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    /// `find_torrent` stops at the first match; `collect_torrents` is bounded.
    /// An unbounded collect over 300k torrents on a request path is what the
    /// cap exists to prevent.
    #[test]
    fn finding_and_collecting_respect_their_predicate_and_their_cap() {
        let (mgr, root) = manager("find");
        for n in ["alpha", "bravo", "charlie"] {
            add(&mgr, n);
        }
        assert!(mgr.find_torrent(|t| t.meta.name == "bravo").is_some());
        assert!(mgr.find_torrent(|t| t.meta.name == "nobody").is_none());

        assert_eq!(mgr.collect_torrents(2, |_| true).len(), 2, "the cap holds");
        assert_eq!(mgr.collect_torrents(100, |_| true).len(), 3);
        assert!(mgr.collect_torrents(100, |_| false).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    /// A file that is not a torrent is refused at the door rather than stored
    /// as an empty one.
    #[test]
    fn something_that_is_not_a_torrent_is_refused() {
        let (mgr, root) = manager("notatorrent");
        assert!(mgr
            .add_torrent_bytes(b"this is not bencode", "/tmp", true, true)
            .is_err());
        assert!(mgr.add_torrent_bytes(b"", "/tmp", true, true).is_err());
        assert_eq!(mgr.count(), 0, "nothing was stored");
        let _ = std::fs::remove_dir_all(root);
    }

    /// The same torrent added twice is refused, not duplicated.
    #[test]
    fn the_same_torrent_cannot_be_added_twice() {
        let (mgr, root) = manager("dup");
        add(&mgr, "alpha");
        assert!(mgr
            .add_torrent_bytes(
                &torrent_bytes("alpha", &["https://tracker.example/announce"]),
                "/tmp",
                true,
                true
            )
            .is_err());
        assert_eq!(mgr.count(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A multi-tier announce list is read whole: a torrent announcing to two
    /// hosts counts on both, or one tracker's obligation goes unseen.
    #[test]
    fn every_tier_of_the_announce_list_is_read() {
        let (mgr, root) = manager("tiers");
        mgr.add_torrent_bytes(
            &torrent_bytes(
                "multi",
                &["https://a.example/announce", "https://b.example/announce"],
            ),
            "/tmp",
            true,
            true,
        )
        .expect("added");
        let counts = mgr.tracker_host_counts();
        assert!(counts.contains_key("a.example"), "got {counts:?}");
        assert!(counts.contains_key("b.example"), "got {counts:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Grabbed counts the adds of this run, one each, and nothing else.
    #[test]
    fn grabbed_counts_each_fresh_add_of_this_run() {
        let (mgr, root) = manager("grabbed");
        assert_eq!(mgr.added_this_session(), 0);
        add(&mgr, "alpha");
        add(&mgr, "bravo");
        assert_eq!(mgr.added_this_session(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A torrent that serves in bursts stays "active" for the whole hold, joins
    /// and leaves the set exactly once, and each change is announced once.
    #[test]
    fn a_torrent_stays_active_for_the_hold_after_its_last_upload() {
        use crate::rpc::events::Event;
        let (mgr, root) = manager("active-hold");
        let a = add(&mgr, "alpha");
        let b = add(&mgr, "bravo");
        let mut rx = mgr.bus().subscribe();
        let t0 = std::time::Instant::now();
        let secs = |n| t0 + std::time::Duration::from_secs(n);

        mgr.refresh_active(&[a, b], secs(0));
        assert!(mgr.active_set().contains(&a) && mgr.active_set().contains(&b));
        match rx.try_recv() {
            Ok(Event::ActiveChanged {
                added,
                removed,
                count,
            }) => {
                assert_eq!((added.len(), removed.len(), count), (2, 0, 2));
            }
            other => panic!("expected the two joins, got {other:?}"),
        }
        // Bravo goes quiet, alpha keeps a trickle: bravo is still active inside
        // the hold, and nothing is announced while nothing changed.
        mgr.refresh_active(&[a], secs(3));
        assert!(mgr.active_set().contains(&b), "held for 5 s");
        assert!(rx.try_recv().is_err(), "no change, no event");
        // Past the hold bravo leaves, alpha stays.
        mgr.refresh_active(&[a], secs(6));
        assert!(mgr.active_set().contains(&a) && !mgr.active_set().contains(&b));
        match rx.try_recv() {
            Ok(Event::ActiveChanged {
                added,
                removed,
                count,
            }) => {
                assert_eq!((added.len(), removed, count), (0, vec![hex_encode(&b)], 1));
            }
            other => panic!("expected bravo's leave, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// Rates and the unseeded count are recomputed on demand; on an empty
    /// library both must be a no-op rather than a panic.
    #[test]
    fn the_periodic_recomputations_are_safe_on_an_empty_library() {
        let (mgr, root) = manager("periodic");
        mgr.update_rates();
        mgr.update_unseeded_count();
        mgr.save_all_resume();
        mgr.flush_all_resume();
        assert_eq!(
            mgr.load_resume_data(),
            0,
            "nothing was written, nothing loads"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ Resume data round-trips: a torrent saved and reloaded comes back.
    /// This is what a restart depends on, and what 4 759 torrents silently
    /// failed on at load in September.
    #[test]
    fn a_saved_torrent_comes_back_after_a_reload() {
        let (mgr, root) = manager("resume");
        let ih = add(&mgr, "alpha");
        mgr.save_all_resume();
        mgr.flush_all_resume();

        // A second manager over the same directories is what a restart is.
        let data = root.join("data");
        let resume = root.join("resume");
        let again = Arc::new(TorrentManager::new(
            data.to_string_lossy().into_owned(),
            resume.to_string_lossy().into_owned(),
            Arc::new(DiskManager::new(16)),
        ));
        // ⭐ The metainfo comes from the STORE, not from the resume record, so
        // a manager with no blob source has nothing to rebuild the torrent
        // FROM -- see the companion test below.
        let blob = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        again.set_blob_source(Arc::new(move |_hash: &str| Some(blob.clone())));

        let loaded = again.load_resume_data();
        assert_eq!(loaded, 1, "the torrent came back");
        assert!(again.has(&ih), "and under the same hash");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A multi-file torrent `name/{a.bin, sub/b.bin}`, 8192 bytes each, one
    /// piece. The name may hold a `/`.
    fn multi_blob(name: &str) -> Vec<u8> {
        let mut info = b"d5:filesl".to_vec();
        info.extend_from_slice(b"d6:lengthi8192e4:pathl5:a.binee");
        info.extend_from_slice(b"d6:lengthi8192e4:pathl3:sub5:b.binee");
        info.extend_from_slice(
            format!(
                "e4:name{}:{name}12:piece lengthi16384e6:pieces20:",
                name.len()
            )
            .as_bytes(),
        );
        info.extend_from_slice(&[0x5A; 20]);
        info.push(b'e');
        let mut blob = b"d4:info".to_vec();
        blob.extend_from_slice(&info);
        blob.push(b'e');
        blob
    }

    /// ⭐ A folder of files with no name is refused when it is ADDED (it would
    /// make the save path the torrent's folder), but one already held keeps
    /// reading from the store: after an update it must still load and verify.
    #[test]
    fn an_unnamed_folder_is_refused_at_the_add_but_reads_back_from_the_store() {
        let (mgr, root) = manager("unnamed");
        let save = root.join("data").to_string_lossy().into_owned();
        let unnamed = multi_blob("");
        let e = mgr
            .add_torrent_bytes(&unnamed, &save, true, false)
            .unwrap_err();
        assert!(e.contains("has no name"), "{e}");
        let unnamed_ih = metainfo::parse_torrent_bytes(&unnamed).unwrap().info_hash;
        assert!(!mgr.has(&unnamed_ih), "added although refused");

        // A record of a torrent that is held, whose stored metainfo is that one.
        let named = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        let (ih, _) = mgr.add_torrent_bytes(&named, &save, true, false).unwrap();
        let rd = TorrentManager::build_resume_data(&mgr.get(&ih).unwrap());
        let stored = unnamed.clone();
        mgr.set_blob_source(Arc::new(move |_: &str| Some(stored.clone())));
        let meta = mgr.metainfo_for(&rd).expect("a held torrent still reads");
        assert!(meta.multi_file && meta.name.is_empty());
        assert_eq!(meta.files.len(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A torrent of several files with no name that was held before such an
    /// add was refused, with its two files at `save`.
    /// Every piece verified: what the files of these folder tests stand for.
    fn hold_all_pieces(t: &TorrentState) {
        if let Some(p) = t.picker.get() {
            let mut p = p.lock().unwrap();
            for i in 0..t.meta.num_pieces() {
                p.set_have(i);
            }
        }
    }

    fn hold_unnamed(mgr: &Arc<TorrentManager>, save: &std::path::Path) -> InfoHash {
        let save_str = save.to_string_lossy().into_owned();
        let named = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        let (seed, _) = mgr
            .add_torrent_bytes(&named, &save_str, true, false)
            .unwrap();
        let mut record = TorrentManager::build_resume_data(&mgr.get(&seed).unwrap());
        mgr.remove_torrent(&seed, true).unwrap();
        let blob = multi_blob("");
        let ih = metainfo::parse_torrent_bytes(&blob).unwrap().info_hash;
        record.info_hash = hex_encode(&ih);
        mgr.import_state_bytes(&record, &blob).unwrap();
        hold_all_pieces(&mgr.get(&ih).unwrap());
        std::fs::create_dir_all(save.join("sub")).unwrap();
        std::fs::write(save.join("a.bin"), b"x").unwrap();
        std::fs::write(save.join("sub").join("b.bin"), b"x").unwrap();
        ih
    }

    /// ⭐ Removing a torrent with no name and its data takes its files and the
    /// folders they named, once empty: its folder is the save path, which is
    /// neither walked nor removed.
    #[test]
    fn removing_an_unnamed_torrent_leaves_the_save_path_and_its_other_folders() {
        let (mgr, root) = manager("unnamed-remove");
        let save = root.join("downloads");
        let ih = hold_unnamed(&mgr, &save);
        std::fs::create_dir_all(save.join("category").join("empty")).unwrap();
        mgr.remove_torrent(&ih, false).unwrap();
        assert!(!save.join("a.bin").exists(), "its file stays");
        assert!(!save.join("sub").exists(), "the folder it named stays");
        assert!(
            save.join("category").join("empty").is_dir(),
            "a folder that is not the torrent's was removed"
        );

        // Nothing else in the save path: it stays, empty.
        let alone = root.join("alone");
        let ih = hold_unnamed(&mgr, &alone);
        mgr.remove_torrent(&ih, false).unwrap();
        assert!(alone.is_dir(), "the save path was removed");
        assert_eq!(std::fs::read_dir(&alone).unwrap().count(), 0);

        // A folder it named that holds something else stays, with it.
        let shared = root.join("shared");
        let ih = hold_unnamed(&mgr, &shared);
        std::fs::create_dir_all(shared.join("sub").join("theirs")).unwrap();
        mgr.remove_torrent(&ih, false).unwrap();
        assert!(!shared.join("sub").join("b.bin").exists());
        assert!(
            shared.join("sub").join("theirs").is_dir(),
            "a folder no file of the torrent named was removed"
        );

        // A folder it named that is a link: the link stays, and so do the
        // folders behind it.
        #[cfg(unix)]
        {
            let linked = root.join("linked");
            let ih = hold_unnamed(&mgr, &linked);
            let t = mgr.get(&ih).unwrap();
            t.meta.set_disk_rel(1, "link/inner/b.bin".into());
            let behind = root.join("behind");
            std::fs::create_dir_all(behind.join("inner")).unwrap();
            std::os::unix::fs::symlink(&behind, linked.join("link")).unwrap();
            mgr.remove_torrent(&ih, false).unwrap();
            assert!(linked.join("link").is_symlink(), "the link was removed");
            assert!(
                behind.join("inner").is_dir(),
                "a folder behind a link was removed"
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// A saved record is not trusted: a path that is not a relative path of
    /// plain names is ignored, the rest is applied.
    #[test]
    fn a_saved_rename_that_is_not_a_plain_relative_path_is_ignored() {
        let meta = metainfo::parse_torrent_bytes(&multi_blob("pack")).unwrap();
        let bad = [
            "../x/y.bin",
            "/abs/y.bin",
            "pack//y.bin",
            "pack/./y.bin",
            "pack/../../y.bin",
            "loose.bin",
            "",
            "p\\q/y.bin",
        ];
        for (i, b) in bad.iter().enumerate() {
            meta.restore_renamed_files(&[(i % 2, b.to_string())].into_iter().collect());
            assert!(
                meta.renamed_files().is_empty(),
                "{b:?} was applied: {:?}",
                meta.renamed_files()
            );
        }
        meta.restore_renamed_files(
            &[
                (0, "Copy/ok.bin".to_string()),
                (7, "Copy/none.bin".to_string()),
            ]
            .into_iter()
            .collect(),
        );
        assert_eq!(
            meta.renamed_files().len(),
            1,
            "the good one, and not the file this torrent lacks"
        );
        assert_eq!(meta.disk_rel(0), std::path::PathBuf::from("Copy/ok.bin"));
    }

    /// Every segment must be exactly one plain name; `C:` is one only where it
    /// is not a drive.
    #[test]
    fn a_rename_path_is_checked_segment_by_segment() {
        for ok in ["a", "a/b", "a b/c.d", "..a/b", "a./b"] {
            assert!(clean_relative(ok).is_some(), "{ok:?}");
        }
        for bad in [
            "", "/", "/a", "a/", "a//b", ".", "./a", "a/..", "../a", "a\\b", "a\0b",
        ] {
            assert!(clean_relative(bad).is_none(), "{bad:?}");
        }
        #[cfg(windows)]
        for bad in ["C:", "C:/x", "a/C:", "a/C:x", "\\\\?\\x"] {
            assert!(clean_relative(bad).is_none(), "{bad:?}");
        }
    }

    /// Without a rename a torrent named `a/b` is exactly what it was: its
    /// folder is `a/b` whole, and a removal sweeps empty folders under THAT,
    /// not under `a`.
    #[test]
    fn a_torrent_named_with_a_slash_keeps_its_whole_folder() {
        let (mgr, root) = manager("slash-name");
        let blob = multi_blob("a/b");
        let source = blob.clone();
        mgr.set_blob_source(Arc::new(move |_hash: &str| Some(source.clone())));
        let save = root.join("data");
        let ih = mgr
            .add_torrent_bytes(&blob, &save.to_string_lossy(), true, false)
            .unwrap()
            .0;
        let t = mgr.get(&ih).unwrap();
        let p = std::path::PathBuf::from;
        assert_eq!(t.meta.content_name(), "a/b");
        assert_eq!(t.meta.folder_split(0), (Some(p("a/b")), p("a.bin")));
        assert_eq!(t.meta.folder_split(1), (Some(p("a/b")), p("sub/b.bin")));
        // Renamed inside that folder: still its folder.
        mgr.rename_file(&ih, "a/b/a.bin", "a/b/z.bin").unwrap();
        assert_eq!(t.meta.folder_split(0), (Some(p("a/b")), p("z.bin")));
        assert_eq!(t.meta.content_name(), "a/b");

        // The rename let go of the pieces under the file; the removal below is
        // of a torrent whose data is whole.
        hold_all_pieces(&t);
        // A neighbour's empty folder under `a` is not this torrent's to sweep.
        std::fs::create_dir_all(save.join("a/b/sub")).unwrap();
        std::fs::create_dir_all(save.join("a/other")).unwrap();
        std::fs::write(save.join("a/b/z.bin"), b"x").unwrap();
        mgr.remove_torrent(&ih, false).unwrap();
        assert!(!save.join("a/b").exists(), "its own folder is swept");
        assert!(
            save.join("a/other").exists(),
            "the empty folder next to it is not"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A rename takes back the pieces that touch the file: counted as held
    /// under the old name, they say nothing about the new one.
    #[test]
    fn a_rename_retracts_the_pieces_that_touch_the_file() {
        let (mgr, root) = manager("rename-retract");
        let blob = multi_blob("pack");
        let source = blob.clone();
        mgr.set_blob_source(Arc::new(move |_hash: &str| Some(source.clone())));
        let save = root.join("data");
        let ih = mgr
            .add_torrent_bytes(&blob, &save.to_string_lossy(), true, false)
            .unwrap()
            .0;
        let t = mgr.get(&ih).unwrap();
        t.picker
            .get()
            .expect("a download has a picker")
            .lock()
            .unwrap()
            .import_bitfield(&full_bitfield(1));
        assert!(t.picker.get().unwrap().lock().unwrap().has_piece(0));
        // Two names that differ by the case only are one file on some volumes.
        assert!(matches!(
            mgr.rename_file(&ih, "pack/a.bin", "pack/SUB/B.bin"),
            Err(RenameError::Conflict(_))
        ));
        assert!(
            t.picker.get().unwrap().lock().unwrap().has_piece(0),
            "a refusal changes nothing"
        );
        mgr.rename_file(&ih, "pack/a.bin", "pack/new.bin").unwrap();
        assert!(
            !t.picker.get().unwrap().lock().unwrap().has_piece(0),
            "the piece shared with the file is no longer held"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A file renamed while the torrent is stopped is still renamed after a
    /// restart, the data layer reads and writes the new path, and a running
    /// torrent refuses.
    #[test]
    fn a_renamed_file_survives_a_reload() {
        let (mgr, root) = manager("rename-reload");
        let mut info = b"d5:filesl".to_vec();
        info.extend_from_slice(b"d6:lengthi8192e4:pathl5:a.binee");
        info.extend_from_slice(b"d6:lengthi8192e4:pathl3:sub5:b.binee");
        info.extend_from_slice(b"e4:name4:pack12:piece lengthi16384e6:pieces20:");
        info.extend_from_slice(&[0x5A; 20]);
        info.push(b'e');
        let mut blob = b"d4:info".to_vec();
        blob.extend_from_slice(&info);
        blob.push(b'e');
        let source = blob.clone();
        mgr.set_blob_source(Arc::new(move |_hash: &str| Some(source.clone())));
        let save = root.join("data");
        let ih = mgr
            .add_torrent_bytes(&blob, &save.to_string_lossy(), true, false)
            .unwrap()
            .0;
        let p = std::path::PathBuf::from;

        mgr.start_torrent(&ih).unwrap();
        assert!(
            matches!(
                mgr.rename_file(&ih, "pack/a.bin", "pack/x.bin"),
                Err(RenameError::Conflict(_))
            ),
            "a running torrent"
        );
        mgr.stop_torrent(&ih).unwrap();
        for to in [
            "/x",
            "",
            "../x",
            "pack/../x",
            "p//q",
            "p\\q",
            "./q",
            "pack/x/",
        ] {
            assert!(
                matches!(
                    mgr.rename_file(&ih, "pack/a.bin", to),
                    Err(RenameError::Invalid(_))
                ),
                "{to:?}"
            );
        }
        assert!(
            matches!(
                mgr.rename_file(&ih, "pack/zz", "pack/q"),
                Err(RenameError::Invalid(_))
            ),
            "not a file"
        );
        assert!(
            matches!(
                mgr.rename_file(&ih, "a.bin", "pack/q"),
                Err(RenameError::Invalid(_))
            ),
            "the folder is part of the path"
        );
        assert!(
            matches!(
                mgr.rename_file(&ih, "pack/a.bin", "loose.bin"),
                Err(RenameError::Invalid(_))
            ),
            "a multi-file torrent keeps a folder"
        );
        assert!(
            matches!(
                mgr.rename_file(&ih, "pack/a.bin", "pack/sub/b.bin"),
                Err(RenameError::Conflict(_))
            ),
            "another file's path"
        );
        assert!(
            matches!(
                mgr.rename_file(&ih, "pack/a.bin", "pack/sub"),
                Err(RenameError::Conflict(_))
            ),
            "a folder of another file"
        );
        assert!(matches!(
            mgr.rename_file(&[7; 20], "pack/a.bin", "pack/q"),
            Err(RenameError::NotFound)
        ));

        // File by file into another folder: one of two moved is a coherent state.
        mgr.rename_file(&ih, "pack/a.bin", "Copy/deep/x.bin")
            .unwrap();
        let t = mgr.get(&ih).unwrap();
        assert_eq!(t.meta.disk_rel(0), p("Copy/deep/x.bin"));
        assert_eq!(t.meta.disk_rel(1), p("pack/sub/b.bin"));
        assert_eq!(t.meta.common_root(), None, "split between two folders");
        assert_eq!(
            t.meta.content_name(),
            "pack",
            "the .torrent's name while split"
        );
        assert_eq!(
            t.meta.files[0].path,
            p("a.bin"),
            "the .torrent's own path is untouched"
        );
        let ops = t.meta.map_block(0, 0, 100);
        assert_eq!(
            ops[0].path,
            p("Copy/deep/x.bin"),
            "the disk layer is handed the new path"
        );
        assert_eq!(t.meta.disk_path(&save, 0), save.join("Copy/deep/x.bin"));
        // A file on disk at the old name: nothing is moved, so no rename.
        std::fs::create_dir_all(save.join("pack/sub")).unwrap();
        std::fs::write(save.join("pack/sub/b.bin"), b"x").unwrap();
        assert!(
            matches!(mgr.rename_file(&ih, "pack/sub/b.bin", "Copy/y.bin"), Err(RenameError::Conflict(m)) if m.contains("move"))
        );
        std::fs::remove_file(save.join("pack/sub/b.bin")).unwrap();
        mgr.rename_file(&ih, "pack/sub/b.bin", "Copy/y.bin")
            .unwrap();
        assert_eq!(t.meta.common_root(), Some("Copy".into()));
        assert_eq!(t.meta.content_name(), "Copy", "the folder they now share");

        mgr.save_all_resume();
        mgr.flush_all_resume();
        let again = Arc::new(TorrentManager::new(
            root.join("data").to_string_lossy().into_owned(),
            root.join("resume").to_string_lossy().into_owned(),
            Arc::new(DiskManager::new(16)),
        ));
        let source = blob.clone();
        again.set_blob_source(Arc::new(move |_hash: &str| Some(source.clone())));
        assert_eq!(again.load_resume_data(), 1);
        let t = again.get(&ih).unwrap();
        assert_eq!(
            t.meta.disk_rel(0),
            p("Copy/deep/x.bin"),
            "the rename was persisted"
        );
        assert_eq!(t.meta.disk_rel(1), p("Copy/y.bin"));
        assert_eq!(t.meta.content_name(), "Copy");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐⭐ The lifetime counters survive a restart; what a tracker is told
    /// does not. After a reload the session starts from zero -- a `started`
    /// carrying last month's upload is the signature tracker anti-cheat looks
    /// for, and a tracker crediting a new peer's first report would have
    /// counted it all a second time.
    #[test]
    fn a_reload_keeps_the_lifetime_totals_and_reports_a_fresh_session() {
        let (mgr, root) = manager("resume-session");
        let ih = add(&mgr, "alpha");
        {
            let t = mgr.get(&ih).unwrap();
            t.total_uploaded.store(500_000_000_000, Ordering::Relaxed);
            t.total_downloaded.store(16_384, Ordering::Relaxed);
        }
        mgr.save_all_resume();
        mgr.flush_all_resume();

        let again = Arc::new(TorrentManager::new(
            root.join("data").to_string_lossy().into_owned(),
            root.join("resume").to_string_lossy().into_owned(),
            Arc::new(DiskManager::new(16)),
        ));
        let blob = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        again.set_blob_source(Arc::new(move |_hash: &str| Some(blob.clone())));
        assert_eq!(again.load_resume_data(), 1);

        let t = again.get(&ih).unwrap();
        assert_eq!(
            t.total_uploaded.load(Ordering::Relaxed),
            500_000_000_000,
            "the lifetime total is kept"
        );
        again.update_rates();
        assert_eq!(
            again.moved(),
            (0, 0),
            "a reloaded lifetime is not this process's traffic"
        );
        assert_eq!(t.session_uploaded(), 0, "a new session reports from zero");
        assert_eq!(t.session_downloaded(), 0);
        t.total_uploaded.fetch_add(4096, Ordering::Relaxed);
        assert_eq!(
            t.session_uploaded(),
            4096,
            "and counts what this session moves"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐⭐ A seed whose file went missing is parked in error, and stays parked
    /// across a restart: the record it leaves says "nothing held", and read as
    /// a plain download it fetched the whole torrent again with nobody asking.
    /// Neither a start nor a reload lifts the park; a recheck does.
    #[tokio::test]
    async fn a_seed_whose_files_went_missing_stays_parked_across_a_restart() {
        let (mgr, root) = manager("data-lost-restart");
        let save = root.join("data");
        std::fs::write(save.join("gone"), vec![0u8; 16384]).unwrap();
        let blob = torrent_bytes("gone", &["https://tracker.example/announce"]);
        let ih = mgr
            .add_torrent_bytes(&blob, &save.to_string_lossy(), false, true)
            .unwrap()
            .0;
        std::fs::remove_file(save.join("gone")).unwrap();
        let t = mgr.get(&ih).unwrap();
        t.verify_files_once().await;
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8,
            "the missing file did not park it"
        );
        mgr.save_all_resume();
        mgr.flush_all_resume();

        let again = Arc::new(TorrentManager::new(
            save.to_string_lossy().into_owned(),
            root.join("resume").to_string_lossy().into_owned(),
            Arc::new(DiskManager::new(16)),
        ));
        again.set_blob_source(Arc::new(move |_hash: &str| Some(blob.clone())));
        assert_eq!(again.load_resume_data(), 1);
        let t = again.get(&ih).unwrap();
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8,
            "the restart made it a download again"
        );
        assert!(
            !again.incomplete.contains(&ih),
            "the restart queued it to fetch everything again"
        );
        assert!(
            !t.error_msg.lock().unwrap().is_empty(),
            "the park came back without its reason"
        );
        again.start_torrent(&ih).unwrap();
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8,
            "a start lifted the park"
        );
        // A stop leaves it Stopped, not Error: the start after it must find
        // the park all the same.
        again.stop_torrent(&ih).unwrap();
        again.start_torrent(&ih).unwrap();
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8,
            "a stop then a start lifted the park"
        );
        assert!(!again.incomplete.contains(&ih));
        again.recheck(&ih).unwrap();
        assert_ne!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8,
            "a recheck did not lift the park"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A torrent's own rate caps survive a restart, WITHOUT a sweep: the
    /// setter persists at once, so a crash right after setting one keeps it.
    /// And a torrent with no cap allocates no bucket, before or after.
    #[test]
    fn a_torrent_rate_cap_survives_a_restart() {
        let (mgr, root) = manager("resume-ratecap");
        let ih = add(&mgr, "alpha");
        let other = add(&mgr, "beta");
        assert_eq!(
            mgr.set_torrent_rate_limits(&ih, Some(51_200), Some(8_192)),
            Ok((51_200, 8_192))
        );
        // Lifting a cap that was never set is a no-op, not an allocation.
        assert_eq!(
            mgr.set_torrent_rate_limits(&other, Some(0), Some(0)),
            Ok((0, 0))
        );
        assert!(
            mgr.set_torrent_rate_limits(&[9u8; 20], Some(1), None)
                .is_err(),
            "unknown hash"
        );

        let again = Arc::new(TorrentManager::new(
            root.join("data").to_string_lossy().into_owned(),
            root.join("resume").to_string_lossy().into_owned(),
            Arc::new(DiskManager::new(16)),
        ));
        let blob = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        let blob_b = torrent_bytes("beta", &["https://tracker.example/announce"]);
        let (ha, hb) = (hex_encode(&ih), hex_encode(&other));
        again.set_blob_source(Arc::new(move |hash: &str| {
            if hash == ha {
                Some(blob.clone())
            } else if hash == hb {
                Some(blob_b.clone())
            } else {
                None
            }
        }));
        assert_eq!(again.load_resume_data(), 2);
        let t = again.get(&ih).unwrap();
        assert_eq!(t.rate_limits(), (51_200, 8_192), "the cap came back");
        assert!(
            t.rate_chain(ratelimit::Dir::Up).is_limited(),
            "and it is enforced, not only reported"
        );
        assert_eq!(again.get(&other).unwrap().rate_limits(), (0, 0));
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A record whose metainfo could not be read at startup is refused, not
    /// gone: the store reconcile drops the rows of torrents the engine does
    /// not hold, and that row is the last copy of the metainfo.
    #[test]
    fn a_record_whose_metainfo_cannot_be_read_is_refused() {
        let (mgr, root) = manager("resume-unread");
        let ih = add(&mgr, "alpha");
        let start = |blob: Option<Vec<u8>>| {
            let again = Arc::new(TorrentManager::new(
                root.join("data").to_string_lossy().into_owned(),
                root.join("resume").to_string_lossy().into_owned(),
                Arc::new(DiskManager::new(16)),
            ));
            again.set_blob_source(Arc::new(move |_: &str| blob.clone()));
            again
        };
        for blob in [None, Some(b"not a torrent".to_vec())] {
            let again = start(blob);
            assert_eq!(again.load_resume_data(), 0);
            assert!(again.refused_records().contains(&hex_encode(&ih)));
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A store that answers again before the end of the startup pass costs
    /// no torrent: what could not be read is read once more after the others.
    #[test]
    fn a_metainfo_unread_at_first_is_read_again_after_the_others() {
        let (mgr, root) = manager("resume-reread");
        let ih = add(&mgr, "alpha");
        let blob = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        let again = Arc::new(TorrentManager::new(
            root.join("data").to_string_lossy().into_owned(),
            root.join("resume").to_string_lossy().into_owned(),
            Arc::new(DiskManager::new(16)),
        ));
        let asked = std::sync::atomic::AtomicUsize::new(0);
        again.set_blob_source(Arc::new(move |_: &str| {
            (asked.fetch_add(1, Ordering::SeqCst) >= 2).then(|| blob.clone())
        }));
        assert_eq!(again.load_resume_data(), 1);
        assert!(again.get(&ih).is_some());
        assert!(again.refused_records().is_empty());
        assert_eq!(again.startup_issues().0, 0);
        assert_eq!(again.restore_done.load(Ordering::Relaxed), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A torrent's download order survives a restart without a sweep, and
    /// reaches the picker of the torrent that comes back. The default stays
    /// the default: nothing stored, no order in the picker.
    #[test]
    fn a_download_order_survives_a_restart() {
        let (mgr, root) = manager("resume-order");
        let blob = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        let ih = mgr.add_torrent_bytes(&blob, "/tmp", true, false).unwrap().0;
        let other = add(&mgr, "beta");
        let o = mgr
            .update_download_order(&ih, |o| {
                o.sequential = true;
                o.first_last = true;
                o.set_file_priority(0, 1, piece_picker::PRIO_MAX);
            })
            .unwrap();
        assert!(o.sequential && o.first_last && o.file_prio == vec![piece_picker::PRIO_MAX]);
        assert!(mgr
            .get(&ih)
            .unwrap()
            .picker
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .has_order());
        assert!(
            mgr.update_download_order(&[9u8; 20], |o| o.sequential = true)
                .is_err(),
            "unknown hash"
        );
        // Set on a seed: kept and shown, nothing to act on.
        assert!(
            mgr.update_download_order(&other, |o| o.sequential = true)
                .unwrap()
                .sequential
        );
        mgr.update_download_order(&other, |o| o.sequential = false)
            .unwrap();
        assert_eq!(
            mgr.get(&other).unwrap().stored_download_order(),
            None,
            "off again = nothing stored"
        );

        let again = Arc::new(TorrentManager::new(
            root.join("data").to_string_lossy().into_owned(),
            root.join("resume").to_string_lossy().into_owned(),
            Arc::new(DiskManager::new(16)),
        ));
        let blob_b = torrent_bytes("beta", &["https://tracker.example/announce"]);
        let (ha, hb) = (hex_encode(&ih), hex_encode(&other));
        again.set_blob_source(Arc::new(move |hash: &str| {
            if hash == ha {
                Some(blob.clone())
            } else if hash == hb {
                Some(blob_b.clone())
            } else {
                None
            }
        }));
        assert_eq!(again.load_resume_data(), 2);
        let t = again.get(&ih).unwrap();
        assert_eq!(t.download_order(), o, "the order came back");
        assert!(
            t.picker.get().unwrap().lock().unwrap().has_order(),
            "and the picker follows it"
        );
        assert_eq!(again.get(&other).unwrap().stored_download_order(), None);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A started download of the stopped, seed-only kind: what the peer path
    /// and the tracker see of it.
    fn assert_barred_and_honest(mgr: &Arc<TorrentManager>, t: &Arc<TorrentState>) {
        let mut dl = crate::peer::download::DownloadState::new(t.clone(), mgr.disk().clone());
        assert!(!dl.is_downloading(), "it must not request");
        assert!(!dl.should_be_interested());
        assert_eq!(
            t.bytes_left(),
            t.meta.total_size,
            "and it announces what it really lacks"
        );
        assert_ne!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8
        );
    }

    /// ⭐ Seed only survives a restart, also for a torrent that was stopped
    /// before it ever ran: its first start after the restart is no download.
    /// The default stays the default.
    #[test]
    fn seed_only_survives_a_restart() {
        let (mgr, root) = manager("resume-seedonly");
        let blob = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        let ih = mgr.add_torrent_bytes(&blob, "/tmp", true, false).unwrap().0;
        let other = add(&mgr, "beta");
        assert_eq!(mgr.set_seed_only(&ih, true), Ok(true));
        assert!(mgr.set_seed_only(&[9u8; 20], true).is_err(), "unknown hash");

        let again = Arc::new(TorrentManager::new(
            root.join("data").to_string_lossy().into_owned(),
            root.join("resume").to_string_lossy().into_owned(),
            Arc::new(DiskManager::new(16)),
        ));
        let blob_b = torrent_bytes("beta", &["https://tracker.example/announce"]);
        let (ha, hb) = (hex_encode(&ih), hex_encode(&other));
        again.set_blob_source(Arc::new(move |hash: &str| {
            if hash == ha {
                Some(blob.clone())
            } else if hash == hb {
                Some(blob_b.clone())
            } else {
                None
            }
        }));
        assert_eq!(again.load_resume_data(), 2);
        let t = again.get(&ih).unwrap();
        assert!(t.is_seed_only(), "the flag came back");
        assert!(!again.get(&other).unwrap().is_seed_only());

        again.start_torrent(&ih).unwrap();
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8,
            "incomplete: not a seed"
        );
        assert_barred_and_honest(&again, &t);

        assert_eq!(again.set_seed_only(&ih, false), Ok(false));
        let dl = crate::peer::download::DownloadState::new(t.clone(), again.disk().clone());
        assert!(dl.is_downloading(), "cleared: it may download again");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ The record that crosses between engines carries the flag.
    #[test]
    fn seed_only_travels_with_an_engine_move() {
        let (src, root) = manager("move-seedonly-src");
        let (dst, root2) = manager("move-seedonly-dst");
        let blob = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        let b = blob.clone();
        dst.set_blob_source(Arc::new(move |_hash: &str| Some(b.clone())));
        let ih = src.add_torrent_bytes(&blob, "/tmp", true, false).unwrap().0;
        src.set_seed_only(&ih, true).unwrap();
        let rd = src.export_state(&ih).expect("exported");
        assert!(rd.seed_only, "the record says it");

        dst.import_state(&rd).expect("imported");
        let t = dst.get(&ih).unwrap();
        assert!(t.is_seed_only(), "and the adopting engine honours it");
        dst.start_torrent(&ih).unwrap();
        assert_barred_and_honest(&dst, &t);
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(root2);
    }

    /// A flag the state store could not keep is not acknowledged and is not
    /// left in force.
    #[test]
    fn a_seed_only_flag_the_store_did_not_keep_is_refused() {
        let (mgr, root) = manager("seedonly-store-down");
        let ih = add(&mgr, "alpha");
        let conn = rusqlite::Connection::open(root.join("state.db")).unwrap();
        conn.execute("DROP TABLE torrent_state", []).unwrap();
        drop(conn);

        assert!(mgr.set_seed_only(&ih, true).is_err());
        assert!(!mgr.get(&ih).unwrap().is_seed_only());
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⚠️⚠️ A resume record whose metainfo cannot be found is SKIPPED, and the
    /// skip is silent: `load_resume_data` answers a smaller number and nothing
    /// else says so. This is the shape of the 4 759 torrents that went missing
    /// at load in September -- the count is the only signal there is, so an
    /// operator who does not compare it against the store never finds out.
    #[test]
    fn a_resume_record_with_no_metainfo_is_skipped_silently() {
        let (mgr, root) = manager("resume-noblob");
        add(&mgr, "alpha");
        mgr.save_all_resume();
        mgr.flush_all_resume();

        let data = root.join("data");
        let resume = root.join("resume");
        let again = Arc::new(TorrentManager::new(
            data.to_string_lossy().into_owned(),
            resume.to_string_lossy().into_owned(),
            Arc::new(DiskManager::new(16)),
        ));
        // No blob source: nothing can rebuild the torrent.
        assert_eq!(
            again.load_resume_data(),
            0,
            "the record is skipped rather than restored"
        );
        assert_eq!(again.count(), 0, "and nothing is in the catalogue");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_manager_reports_no_refused_records_on_a_clean_library() {
        let (mgr, root) = manager("refused");
        assert!(mgr.refused_records().is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ The moved counter counts traffic, not history: lifetime bytes a
    /// torrent was loaded with are not this session's, what it moves after is.
    #[test]
    fn moved_counts_traffic_not_the_lifetime_a_torrent_arrives_with() {
        let (mgr, root) = manager("moved-basic");
        let a = add(&mgr, "alpha");
        mgr.get(&a).unwrap().restore_lifetime(9_000_000, 1_000);
        mgr.update_rates();
        assert_eq!(mgr.moved(), (0, 0), "history is not traffic");
        mgr.get(&a)
            .unwrap()
            .total_uploaded
            .fetch_add(500, Ordering::Relaxed);
        mgr.get(&a)
            .unwrap()
            .total_downloaded
            .fetch_add(16_384, Ordering::Relaxed);
        // These bytes are poked in, with no peer or piece behind them to say
        // the torrent is hot, as a source does in production.
        mgr.get(&a).unwrap().mark_hot();
        mgr.update_rates();
        assert_eq!(mgr.moved(), (500, 16_384));
        mgr.update_rates();
        assert_eq!(mgr.moved(), (500, 16_384), "a quiet tick adds nothing");
        // Removal settles what moved since the last tick, and nothing more.
        mgr.get(&a)
            .unwrap()
            .total_uploaded
            .fetch_add(7, Ordering::Relaxed);
        mgr.remove_torrent(&a, true).expect("removed");
        assert_eq!(
            mgr.moved(),
            (507, 16_384),
            "the last 7 bytes are not lost with the torrent"
        );
        mgr.update_rates();
        assert_eq!(
            mgr.moved(),
            (507, 16_384),
            "and the delete itself is not traffic"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐⭐ A tick racing a removal counts the bytes once.
    ///
    /// The tick walks the map holding the same `Arc<TorrentState>` the removal
    /// settles. Whichever reaches the counted mark second must find nothing:
    /// counted twice is the session jumping, counted never is it losing bytes.
    #[test]
    fn a_tick_racing_a_removal_counts_the_bytes_once() {
        // Deterministic first: the tick read the totals, the removal settled,
        // then the tick credits what it read.
        let (mgr, root) = manager("moved-race");
        let a = add(&mgr, "alpha");
        let t = mgr.get(&a).unwrap();
        t.total_uploaded.fetch_add(1_000, Ordering::Relaxed);
        let (ul, dl) = (
            t.total_uploaded.load(Ordering::Relaxed),
            t.total_downloaded.load(Ordering::Relaxed),
        );
        mgr.remove_torrent(&a, true).expect("removed");
        assert_eq!(mgr.moved(), (1_000, 0));
        assert_eq!(
            t.take_uncounted_with(ul, dl),
            (0, 0),
            "the late tick finds it settled"
        );
        // A tick holding an OLDER read than the mark must not drag it back:
        // the next reader would count the gap again.
        t.total_uploaded.fetch_add(50, Ordering::Relaxed);
        assert_eq!(t.take_uncounted_with(900, 0), (0, 0));
        assert_eq!(t.take_uncounted(), (50, 0), "only the 50 new bytes, once");
        let _ = std::fs::remove_dir_all(root);

        // Then for real: a ticker thread walking while every torrent gets
        // traffic and is removed under it.
        let (mgr, root) = manager("moved-race-threads");
        let hashes: Vec<InfoHash> = (0..200).map(|i| add(&mgr, &format!("t{i:03}"))).collect();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ticker = {
            let (mgr, stop) = (mgr.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    mgr.update_rates();
                }
            })
        };
        let mut expected = 0u64;
        for (i, ih) in hashes.iter().enumerate() {
            let t = mgr.get(ih).unwrap();
            for _ in 0..5 {
                t.total_uploaded.fetch_add(i as u64 + 1, Ordering::Relaxed);
                expected += i as u64 + 1;
                std::thread::yield_now();
            }
            mgr.remove_torrent(ih, true).expect("removed");
            // Traffic a peer task delivers after the entry is gone is not
            // counted -- nor is it by the lifetime path, which read the total
            // as it let go. Kept out of `expected` on purpose.
        }
        stop.store(true, Ordering::Relaxed);
        ticker.join().unwrap();
        mgr.update_rates();
        assert_eq!(mgr.moved(), (expected, 0), "every byte exactly once");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ An engine move hands the lifetime over; the receiving engine counts
    /// from there and the source settles what it moved until it let go.
    #[test]
    fn an_engine_move_adds_nothing_to_either_session() {
        let (src, root) = manager("moved-src");
        let (dst, root2) = manager("moved-dst");
        let blob = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        dst.set_blob_source(Arc::new(move |_hash: &str| Some(blob.clone())));
        let ih = add(&src, "alpha");
        src.get(&ih)
            .unwrap()
            .restore_lifetime(4_000_000_000, 16_384);
        src.get(&ih)
            .unwrap()
            .total_uploaded
            .fetch_add(100, Ordering::Relaxed);
        src.update_rates();
        assert_eq!(src.moved(), (100, 0));

        let rd = src.export_state(&ih).expect("exported");
        dst.import_state(&rd).expect("imported");
        src.remove_torrent(&ih, true).expect("source lets go");
        src.update_rates();
        dst.update_rates();
        assert_eq!(
            src.moved(),
            (100, 0),
            "the source keeps what it moved, no more"
        );
        assert_eq!(
            dst.moved(),
            (0, 0),
            "the destination did not move 4 GB by adopting it"
        );
        assert_eq!(
            dst.get(&ih).unwrap().total_uploaded.load(Ordering::Relaxed),
            4_000_000_100
        );
        assert_eq!(
            dst.get(&ih).unwrap().session_uploaded(),
            0,
            "a tracker is not told 4 GB went up just now"
        );

        dst.get(&ih)
            .unwrap()
            .total_uploaded
            .fetch_add(25, Ordering::Relaxed);
        dst.get(&ih).unwrap().mark_hot();
        dst.update_rates();
        assert_eq!(dst.moved(), (25, 0), "and counts what it moves from there");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(root2);
    }

    /// ⭐ An adopted torrent's lifetime is history, not throughput. The engine
    /// rate used to be fed the sum of every torrent's lifetime counter, so a
    /// graduation that carried 4 GB in showed up as 4 GB in one tick -- the
    /// 100+ Gbps peaks in the bench db. It follows what the engine moved.
    #[test]
    fn an_adopted_torrent_s_lifetime_is_not_throughput() {
        let (src, root) = manager("rate-src");
        let (dst, root2) = manager("rate-dst");
        let blob = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        dst.set_blob_source(Arc::new(move |_hash: &str| Some(blob.clone())));
        let ih = add(&src, "alpha");
        src.get(&ih)
            .unwrap()
            .restore_lifetime(4_000_000_000, 8_000_000_000);
        let rd = src.export_state(&ih).expect("exported");

        // Seed the engine trackers while it holds nothing, then adopt.
        dst.update_rates();
        dst.import_state(&rd).expect("imported");
        std::thread::sleep(std::time::Duration::from_millis(650));
        dst.update_rates();
        assert_eq!(dst.moved(), (0, 0));
        assert_eq!(
            dst.upload_rate.get(),
            0,
            "adopting 4 GB of history is not upload"
        );
        assert_eq!(
            dst.download_rate.get(),
            0,
            "adopting 8 GB of history is not download"
        );

        // Real traffic after the adoption still shows.
        let t = dst.get(&ih).unwrap();
        t.total_uploaded.fetch_add(6_000_000, Ordering::Relaxed);
        t.total_downloaded.fetch_add(3_000_000, Ordering::Relaxed);
        t.mark_hot();
        std::thread::sleep(std::time::Duration::from_millis(650));
        dst.update_rates();
        assert_eq!(dst.moved(), (6_000_000, 3_000_000));
        assert!(dst.upload_rate.get() > 0, "real upload still registers");
        assert!(
            dst.upload_rate.get() < 100_000_000,
            "and is the traffic, not the history"
        );
        assert!(dst.download_rate.get() > 0, "real download still registers");
        assert!(dst.download_rate.get() < 100_000_000);
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(root2);
    }

    /// ⭐ A torrent handed over with a bitfield that cannot be used is not
    /// "nothing downloaded": as at startup it is adopted and checked against
    /// the disk, and the issue is listed. It used to start as an empty
    /// download over data that may be complete.
    #[tokio::test]
    async fn an_adopted_torrent_with_an_unusable_bitfield_is_rechecked() {
        let (src, root) = manager("import-badbits-src");
        let (dst, root2) = manager("import-badbits-dst");
        let blob = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        dst.set_blob_source(Arc::new(move |_hash: &str| Some(blob.clone())));
        let ih = add(&src, "alpha");
        let mut rd = src.export_state(&ih).expect("exported");
        rd.seed_mode = false;
        rd.paused = false;
        rd.bitfield = fastresume::BITFIELD_DISCARDED.to_string();

        dst.import_state(&rd).expect("imported");
        assert_eq!(
            dst.get(&ih).unwrap().status.load(Ordering::Relaxed),
            TorrentStatus::Checking as u8,
            "the disk is asked, the torrent does not start empty"
        );
        let (_, issues) = dst.startup_issues();
        assert!(
            issues
                .iter()
                .any(|i| i.info_hash == rd.info_hash && i.kind == "bitfield_discarded"),
            "{issues:?}"
        );
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(root2);
    }

    /// A usable bitfield, or none at all, is taken as it was: no recheck.
    #[tokio::test]
    async fn an_adopted_torrent_with_a_usable_bitfield_is_not_rechecked() {
        let (src, root) = manager("import-goodbits-src");
        let (dst, root2) = manager("import-goodbits-dst");
        let blob = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        dst.set_blob_source(Arc::new(move |_hash: &str| Some(blob.clone())));
        let ih = add(&src, "alpha");
        let mut rd = src.export_state(&ih).expect("exported");
        rd.seed_mode = false;
        rd.paused = false;
        rd.bitfield = String::new();

        dst.import_state(&rd).expect("imported");
        assert_ne!(
            dst.get(&ih).unwrap().status.load(Ordering::Relaxed),
            TorrentStatus::Checking as u8
        );
        assert!(dst.startup_issues().1.is_empty());
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(root2);
    }

    /// ⭐ A download order the state store could not keep is not acknowledged.
    /// The write failed and fell back to a JSON file the next start does not
    /// read, while the caller was told it had worked; now the change is
    /// refused and the engine goes on with the order it had.
    #[test]
    fn a_download_order_the_store_did_not_keep_is_refused() {
        let (mgr, root) = manager("order-store-down");
        let ih = add(&mgr, "alpha");
        let conn = rusqlite::Connection::open(root.join("state.db")).unwrap();
        conn.execute("DROP TABLE torrent_state", []).unwrap();
        drop(conn);

        let r = mgr.update_download_order(&ih, |o| o.sequential = true);
        assert!(
            r.is_err(),
            "the store refused the write, so the answer is no: {r:?}"
        );
        assert!(
            !mgr.get(&ih).unwrap().download_order().sequential,
            "and the engine does not follow what the disk lacks"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A file rename the state store could not keep is refused, and the file
    /// keeps the path the next start will read.
    #[test]
    fn a_file_rename_the_store_did_not_keep_is_refused() {
        let (mgr, root) = manager("rename-store-down");
        let ih = add(&mgr, "alpha");
        let t = mgr.get(&ih).unwrap();
        t.is_paused.store(true, Ordering::Relaxed);
        let from = t.meta.disk_rel(0).to_string_lossy().into_owned();
        let conn = rusqlite::Connection::open(root.join("state.db")).unwrap();
        conn.execute("DROP TABLE torrent_state", []).unwrap();
        drop(conn);

        let r = mgr.rename_file(&ih, &from, "renamed.bin");
        assert!(
            r.is_err(),
            "the store refused the write, so the answer is no: {r:?}"
        );
        assert_eq!(
            t.meta.disk_rel(0).to_string_lossy(),
            from,
            "and the file is where the disk record says"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// An adoption the state store refused is refused: nothing is in the
    /// catalogue, so the caller puts its files back and the source keeps the
    /// torrent, instead of a torrent held in memory that a restart loses.
    #[test]
    fn an_adoption_the_store_did_not_keep_is_refused() {
        let (src, root) = manager("adopt-src");
        let (dst, root2) = manager("adopt-store-down");
        let blob = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        dst.set_blob_source(Arc::new(move |_hash: &str| Some(blob.clone())));
        let ih = add(&src, "alpha");
        let rd = src.export_state(&ih).expect("exported");
        let conn = rusqlite::Connection::open(root2.join("state.db")).unwrap();
        conn.execute("DROP TABLE torrent_state", []).unwrap();
        drop(conn);

        let r = dst.import_state(&rd);
        assert!(
            r.is_err(),
            "the store refused the record, so the answer is no: {r:?}"
        );
        assert!(dst.get(&ih).is_none(), "and nothing is in the catalogue");
        assert!(dst.save_paths().is_empty(), "nor counted under a folder");
        assert!(
            !root2
                .join("resume")
                .join(format!("{}.json", hex_encode(&ih)))
                .exists(),
            "nor left as a file a later start would read"
        );
        assert!(src.get(&ih).is_some(), "the source still holds it");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(root2);
    }

    /// An add the state store refused is refused: the torrent is in no
    /// catalogue, counted under no folder and left as no file, instead of
    /// running in memory until a restart forgets it.
    #[test]
    fn an_add_the_store_did_not_keep_is_refused() {
        let (mgr, root) = manager("add-store-down");
        let conn = rusqlite::Connection::open(root.join("state.db")).unwrap();
        conn.execute("DROP TABLE torrent_state", []).unwrap();
        drop(conn);

        let bytes = torrent_bytes("alpha", &["https://tracker.example/announce"]);
        let ih = metainfo::parse_torrent_bytes(&bytes).unwrap().info_hash;
        let r = mgr.add_torrent_bytes(&bytes, &root.join("data").to_string_lossy(), true, false);
        assert!(
            r.is_err(),
            "the store refused the record, so the answer is no: {r:?}"
        );
        assert!(mgr.get(&ih).is_none(), "and no torrent is in the catalogue");
        assert!(mgr.save_paths().is_empty(), "nor counted under a folder");
        assert!(
            !root
                .join("resume")
                .join(format!("{}.json", hex_encode(&ih)))
                .exists(),
            "nor left as a file a later start would read"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A tracker list the state store could not keep is not acknowledged: the
    /// engine announces to the list it had, which is the one the next start reads.
    #[test]
    fn a_tracker_list_the_store_did_not_keep_is_refused() {
        let (mgr, root) = manager("trackers-store-down");
        let ih = add(&mgr, "alpha");
        let before = mgr.get(&ih).unwrap().live_trackers.read().clone();
        let conn = rusqlite::Connection::open(root.join("state.db")).unwrap();
        conn.execute("DROP TABLE torrent_state", []).unwrap();
        drop(conn);

        let r = mgr.set_trackers(&ih, vec![vec!["https://edited.example/announce".into()]]);
        assert!(
            r.is_err(),
            "the store refused the write, so the answer is no: {r:?}"
        );
        assert_eq!(
            *mgr.get(&ih).unwrap().live_trackers.read(),
            before,
            "and the engine keeps the list it had"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A speed cap the state store could not keep is not acknowledged: the
    /// torrent stays under the cap it had.
    #[test]
    fn a_rate_cap_the_store_did_not_keep_is_refused() {
        let (mgr, root) = manager("limits-store-down");
        let ih = add(&mgr, "alpha");
        let conn = rusqlite::Connection::open(root.join("state.db")).unwrap();
        conn.execute("DROP TABLE torrent_state", []).unwrap();
        drop(conn);

        let r = mgr.set_torrent_rate_limits(&ih, Some(51_200), Some(8_192));
        assert!(
            r.is_err(),
            "the store refused the write, so the answer is no: {r:?}"
        );
        assert_eq!(
            mgr.get(&ih).unwrap().rate_limits(),
            (0, 0),
            "and the torrent keeps the cap it had"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A save path the state store could not keep is not acknowledged: the
    /// torrent stays where the record says it is, folder counts included.
    #[test]
    fn a_save_path_the_store_did_not_keep_is_refused() {
        let (mgr, root) = manager("savepath-store-down");
        let ih = add(&mgr, "alpha");
        let before = mgr.get(&ih).unwrap().save_path.read().clone();
        let conn = rusqlite::Connection::open(root.join("state.db")).unwrap();
        conn.execute("DROP TABLE torrent_state", []).unwrap();
        drop(conn);

        let r = mgr.set_save_path(&ih, "/somewhere/else");
        assert!(
            r.is_err(),
            "the store refused the write, so the answer is no: {r:?}"
        );
        assert_eq!(
            *mgr.get(&ih).unwrap().save_path.read(),
            before,
            "and the engine does not look where the disk does not"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A whole seed on disk under its own folder, for the volume pass.
    fn seed_on_disk(tag: &str) -> (Arc<TorrentManager>, std::path::PathBuf, Arc<TorrentState>) {
        let (mgr, root) = manager(tag);
        let save = root.join("disk");
        std::fs::create_dir_all(&save).unwrap();
        std::fs::write(save.join("vol"), vec![0u8; 16384]).unwrap();
        let (ih, _) = mgr
            .add_torrent_bytes(
                &torrent_bytes("vol", &["https://tracker.example/announce"]),
                &save.to_string_lossy(),
                false,
                true,
            )
            .unwrap();
        let t = mgr.get(&ih).unwrap();
        t.status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        (mgr, root, t)
    }

    /// A park with no filesystem recorded is lifted by the pass once the
    /// torrent's files are back, and the torrent seeds again.
    #[test]
    fn the_volume_pass_lifts_a_park_whose_files_are_back() {
        let (mgr, root, t) = seed_on_disk("vol-lift");
        t.park_absent("test");
        assert_eq!(t.status.load(Ordering::Relaxed), TorrentStatus::Error as u8);
        let done = mgr.check_volumes(false);
        assert_eq!(done.lifted, 1);
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8
        );
        assert!(!t.files_absent.load(Ordering::Relaxed));
        std::fs::remove_dir_all(&root).ok();
    }

    /// The pass leaves a park alone while the files are still not there.
    #[test]
    fn the_volume_pass_keeps_a_park_while_the_files_are_gone() {
        let (mgr, root, t) = seed_on_disk("vol-keep");
        t.park_absent("test");
        std::fs::remove_file(t.save_path.read().join("vol")).unwrap();
        assert_eq!(mgr.check_volumes(false).lifted, 0);
        assert!(t.files_absent.load(Ordering::Relaxed));
        std::fs::remove_dir_all(&root).ok();
    }

    /// The filesystem the disk recorded is not where its path is now.
    fn another_volume(t: &TorrentState) -> u64 {
        volume::volume_id(&t.save_path.read())
            .unwrap_or(0)
            .wrapping_add(1)
    }

    /// At startup, a disk whose path is on another filesystem than the one
    /// recorded, with its files not there, parks its torrents in one go,
    /// pieces kept; once the files are back, the next pass lifts them.
    #[test]
    fn the_startup_pass_parks_a_disk_that_is_not_mounted_and_lifts_it_back() {
        let (mgr, root, t) = seed_on_disk("vol-startup");
        t.data_vol.store(another_volume(&t), Ordering::Relaxed);
        let file = t.save_path.read().join("vol");
        std::fs::remove_file(&file).unwrap();
        let done = mgr.check_volumes(true);
        assert_eq!(done.parked, 1);
        assert!(t.files_absent.load(Ordering::Relaxed));
        assert_eq!(t.status.load(Ordering::Relaxed), TorrentStatus::Error as u8);

        std::fs::write(&file, vec![0u8; 16384]).unwrap();
        assert_eq!(mgr.check_volumes(false).lifted, 1);
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A filesystem whose id changed (an NFS remount) with its files there
    /// is mounted: nothing is parked.
    #[test]
    fn the_startup_pass_keeps_a_disk_whose_id_changed_but_whose_files_are_there() {
        let (mgr, root, t) = seed_on_disk("vol-new-id");
        t.data_vol.store(another_volume(&t), Ordering::Relaxed);
        assert_eq!(mgr.check_volumes(true).parked, 0);
        assert!(!t.files_absent.load(Ordering::Relaxed));
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A pass with nothing parked does nothing.
    #[test]
    fn a_pass_with_nothing_parked_does_nothing() {
        let (mgr, root, t) = seed_on_disk("vol-idle");
        t.data_vol.store(another_volume(&t), Ordering::Relaxed);
        std::fs::remove_file(t.save_path.read().join("vol")).unwrap();
        // Not at startup: a torrent not parked is not looked at.
        assert_eq!(mgr.check_volumes(false), VolumeCheck::default());
        assert!(!t.files_absent.load(Ordering::Relaxed));
        std::fs::remove_dir_all(&root).ok();
    }

    /// A start on a torrent parked for absent files looks again, and starts
    /// it when the files are back.
    #[test]
    fn a_start_lifts_an_absent_park_whose_files_are_back() {
        let (mgr, root, t) = seed_on_disk("vol-start");
        t.park_absent("test");
        mgr.start_torrent(&t.meta.info_hash).unwrap();
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8
        );
        assert!(!t.data_lost.load(Ordering::Relaxed));
        std::fs::remove_dir_all(&root).ok();
    }

    /// A parked torrent that is removed no longer counts as parked, so the
    /// minute pass stops running for it. The count is process-wide and other
    /// tests park torrents meanwhile: the torrent's own mark is what is
    /// checked, the count only moves with it (`set_files_absent`).
    #[test]
    fn removing_a_parked_torrent_releases_its_park() {
        let (mgr, root, t) = seed_on_disk("vol-remove");
        t.park_absent("test");
        assert!(t.files_absent.load(Ordering::Relaxed));
        assert!(meta::ABSENT_PARKED.load(Ordering::Relaxed) >= 1);
        mgr.remove_torrent(&t.meta.info_hash, true).unwrap();
        assert!(
            !t.files_absent.load(Ordering::Relaxed),
            "a removed torrent still counts as parked"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A start whose lift outlives the probe still leaves the download in
    /// the queue's index and asks for its announce once the lift ends on the
    /// probe's thread. Holds the lift for longer than `PROBE_TIMEOUT`.
    #[test]
    fn a_start_whose_lift_outlives_the_probe_still_queues_the_download() {
        let (mgr, root) = manager("vol-start-slow");
        let save = root.join("disk");
        std::fs::create_dir_all(&save).unwrap();
        std::fs::write(save.join("vol"), vec![0u8; 16384]).unwrap();
        let (ih, _) = mgr
            .add_torrent_bytes(
                &torrent_bytes("vol", &["https://tracker.example/announce"]),
                &save.to_string_lossy(),
                false,
                false,
            )
            .unwrap();
        let t = mgr.get(&ih).unwrap();
        assert!(t.picker.get().is_some(), "a download, with a picker");
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        t.park_absent("test");
        mgr.incomplete.remove(&ih);
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let a = asked.clone();
        mgr.set_announce_hook(Arc::new(move |_ih| {
            a.fetch_add(1, Ordering::Relaxed);
        }));

        // The lift waits on this lock once the files are judged back.
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let holder_t = t.clone();
        let holder = std::thread::spawn(move || {
            let _g = holder_t.error_msg.lock().unwrap();
            held_tx.send(()).unwrap();
            std::thread::sleep(volume::PROBE_TIMEOUT + std::time::Duration::from_millis(700));
        });
        held_rx.recv().unwrap();
        mgr.start_torrent(&ih).unwrap();
        assert!(
            t.files_absent.load(Ordering::Relaxed),
            "the lift was meant to outlive the probe"
        );
        let before = asked.load(Ordering::Relaxed);
        holder.join().unwrap();
        for _ in 0..300 {
            // The absent mark is cleared before lift_absent_park publishes
            // its restored status, and the announce hook runs after that.
            // Wait for the complete asynchronous result, not its first flag.
            if !t.files_absent.load(Ordering::Relaxed)
                && t.status.load(Ordering::Relaxed) == TorrentStatus::Downloading as u8
                && mgr.incomplete.contains(&ih)
                && asked.load(Ordering::Relaxed) > before
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!t.files_absent.load(Ordering::Relaxed), "lifted in the end");
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8
        );
        assert!(
            mgr.incomplete.contains(&ih),
            "the lifted download is not in the queue's index"
        );
        assert!(
            asked.load(Ordering::Relaxed) > before,
            "the lift asked for no announce"
        );
        std::fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod unreadable_state_tests {
    use super::*;

    /// ⭐ A state row that cannot be read is not a torrent that was removed.
    /// It used to be skipped with a warning, so the torrent came up missing
    /// and the store's own reconcile, finding a row with no torrent behind
    /// it, deleted that row and the only metainfo it had. Refused records
    /// keep their row: an unreadable one is refused.
    #[test]
    fn an_unreadable_state_row_is_refused_not_forgotten() {
        let root = std::env::temp_dir().join(format!("typhon-unreadable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (data, resume) = (root.join("data"), root.join("resume"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&resume).unwrap();
        let hash = "ab".repeat(20);
        {
            let db = statedb::StateDb::open(&root.join("state.db")).unwrap();
            drop(db);
            let conn = rusqlite::Connection::open(root.join("state.db")).unwrap();
            conn.execute(
                "INSERT INTO torrent_state (info_hash, total_uploaded) VALUES (?1, 'not a number')",
                [&hash],
            )
            .unwrap();
        }

        let mgr = Arc::new(TorrentManager::new(
            data.to_string_lossy().into_owned(),
            resume.to_string_lossy().into_owned(),
            Arc::new(crate::disk::DiskManager::new(16)),
        ));
        mgr.load_resume_data();
        assert!(
            mgr.refused_records().contains(&hash),
            "its row must be kept"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    fn unreadable_json_root(
        tag: &str,
    ) -> (
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
        String,
    ) {
        let root =
            std::env::temp_dir().join(format!("typhon-unreadable-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (data, resume) = (root.join("data"), root.join("resume"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&resume).unwrap();
        let hash = "cd".repeat(20);
        std::fs::write(resume.join(format!("{hash}.json")), "{ \"info_hash\": ").unwrap();
        (root, data, resume, hash)
    }

    fn assert_reported(mgr: &TorrentManager, hash: &str) {
        assert!(
            mgr.refused_records().contains(hash),
            "its record must be kept, not forgotten"
        );
        let (n, issues) = mgr.startup_issues();
        assert!(n >= 1);
        assert!(
            issues
                .iter()
                .any(|i| i.info_hash == hash && i.kind == "resume_unreadable"),
            "and listed among the startup issues: {issues:?}"
        );
    }

    /// ⭐ A resume JSON that cannot be read is listed and refused, as a damaged
    /// state row is -- here on the first start on the state database, which
    /// imports the directory. It used to be a warn line and nothing else.
    #[test]
    fn an_unreadable_resume_file_is_listed_on_the_first_start_on_the_database() {
        let (root, data, resume, hash) = unreadable_json_root("import");
        let mgr = Arc::new(TorrentManager::new(
            data.to_string_lossy().into_owned(),
            resume.to_string_lossy().into_owned(),
            Arc::new(crate::disk::DiskManager::new(16)),
        ));
        mgr.load_resume_data();
        assert_reported(&mgr, &hash);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// ⭐ Same, on an engine running on the JSON files alone (its state
    /// database could not be opened).
    #[test]
    fn an_unreadable_resume_file_is_listed_when_the_engine_runs_on_json() {
        let (root, data, resume, hash) = unreadable_json_root("json-only");
        // A directory where the database should be: it cannot be opened.
        std::fs::create_dir_all(root.join("state.db")).unwrap();
        let mgr = Arc::new(TorrentManager::new(
            data.to_string_lossy().into_owned(),
            resume.to_string_lossy().into_owned(),
            Arc::new(crate::disk::DiskManager::new(16)),
        ));
        mgr.load_resume_data();
        assert_reported(&mgr, &hash);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// What `TorrentManager::placed_since` answers from: the last
/// `PlacedLog::KEPT` placements. `seq` counts every one, `dropped` how many fell
/// off the front, so the entry after mark `m` is at `m - dropped`.
#[derive(Default)]
struct PlacedLog {
    seq: u64,
    dropped: u64,
    ring: std::collections::VecDeque<InfoHash>,
}

impl PlacedLog {
    const KEPT: usize = 65_536;

    fn push(&mut self, ih: InfoHash) {
        self.seq += 1;
        self.ring.push_back(ih);
        if self.ring.len() > Self::KEPT {
            self.ring.pop_front();
            self.dropped += 1;
        }
    }
}

/// The arrivals a reader has not taken yet. Bounded: a bulk add of 86 000
/// torrents keeps the newest `cap` and says it dropped the rest.
struct ArrivalQueue {
    q: std::collections::VecDeque<InfoHash>,
    cap: usize,
    overflowed: bool,
}

impl ArrivalQueue {
    fn new(cap: usize) -> Self {
        ArrivalQueue {
            q: std::collections::VecDeque::new(),
            cap,
            overflowed: false,
        }
    }

    fn push(&mut self, ih: InfoHash) {
        // Twice is harmless: the second look finds a valid row and passes.
        if self.q.len() >= self.cap {
            self.q.pop_front();
            self.overflowed = true;
        }
        self.q.push_back(ih);
    }

    fn take(&mut self, max: usize) -> Vec<InfoHash> {
        let n = max.min(self.q.len());
        self.q.drain(..n).collect()
    }

    fn take_overflow(&mut self) -> bool {
        std::mem::take(&mut self.overflowed)
    }
}

#[cfg(test)]
mod arrival_queue_tests {
    use super::*;

    /// A bulk add past the bound keeps the newest and reports the loss, once.
    #[test]
    fn a_queue_past_its_bound_says_it_dropped_some() {
        let mut q = ArrivalQueue::new(3);
        for i in 0..3u8 {
            q.push([i; 20]);
        }
        assert!(!q.take_overflow(), "full is not overflowed");
        q.push([3; 20]);
        q.push([4; 20]);
        assert!(q.take_overflow());
        assert!(!q.take_overflow(), "and it says so once");
        assert_eq!(
            q.take(10),
            vec![[2; 20], [3; 20], [4; 20]],
            "the newest stay"
        );
        assert!(q.take(10).is_empty());
    }
}

#[cfg(test)]
mod own_peer_id_tests {
    use super::*;

    const ENGINE: [u8; 20] = *b"-HY4P00-engine000003";

    fn manager(tag: &str) -> (Arc<TorrentManager>, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "typhon-ownpid-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::create_dir_all(root.join("resume")).unwrap();
        (again(&root), root)
    }

    fn again(root: &std::path::Path) -> Arc<TorrentManager> {
        Arc::new(TorrentManager::new(
            root.join("data").to_string_lossy().into_owned(),
            root.join("resume").to_string_lossy().into_owned(),
            Arc::new(DiskManager::new(16)),
        ))
    }

    fn torrent_bytes(name: &str) -> Vec<u8> {
        let mut info = Vec::new();
        info.extend_from_slice(format!("d6:lengthi16384e4:name{}:{name}", name.len()).as_bytes());
        info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
        let mut piece = [0xCDu8; 20];
        piece[0] = name.as_bytes()[0];
        piece[1] = name.len() as u8;
        info.extend_from_slice(&piece);
        info.push(b'e');
        let announce = "https://tracker.example/announce";
        let mut out = format!("d8:announce{}:{announce}4:info", announce.len()).into_bytes();
        out.extend_from_slice(&info);
        out.push(b'e');
        out
    }

    /// Every blob by its info hash, as the store serves them.
    fn serve(mgr: &Arc<TorrentManager>, blobs: &[Vec<u8>]) {
        let by_hash: std::collections::HashMap<String, Vec<u8>> = blobs
            .iter()
            .map(|b| {
                let m = metainfo::parse_torrent_bytes(b).unwrap();
                (hex_encode(&m.info_hash), b.clone())
            })
            .collect();
        mgr.set_blob_source(Arc::new(move |h: &str| by_hash.get(h).cloned()));
    }

    /// ⭐ Two torrents, two peer ids; each keeps the client's fingerprint (the
    /// engine's first eight bytes) and is not the engine's own id.
    #[test]
    fn each_torrent_has_its_own_peer_id_under_the_clients_fingerprint() {
        let (mgr, root) = manager("two");
        let blobs = [torrent_bytes("alpha"), torrent_bytes("bravo")];
        serve(&mgr, &blobs);
        let ids: Vec<[u8; 20]> = blobs
            .iter()
            .map(|b| {
                let (ih, _) = mgr.add_torrent_bytes(b, "/tmp", true, true).unwrap();
                mgr.get(&ih).unwrap().peer_id_or(ENGINE)
            })
            .collect();
        assert_ne!(ids[0], ids[1], "one id per torrent");
        for id in &ids {
            assert_eq!(&id[..8], &ENGINE[..8], "{:?}", String::from_utf8_lossy(id));
            assert_ne!(*id, ENGINE);
            assert!(id[8..].iter().all(u8::is_ascii_alphanumeric));
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ The id survives a restart: saved in the record, read back by the
    /// next process, identical.
    #[test]
    fn a_torrent_keeps_its_peer_id_across_a_restart() {
        let (mgr, root) = manager("restart");
        let blobs = [torrent_bytes("charlie")];
        serve(&mgr, &blobs);
        let (ih, _) = mgr
            .add_torrent_bytes(&blobs[0], "/tmp", true, true)
            .unwrap();
        let before = mgr.get(&ih).unwrap().peer_id_or(ENGINE);
        assert_ne!(before, ENGINE);
        mgr.save_all_resume();
        mgr.flush_all_resume();
        drop(mgr);

        let next = again(&root);
        serve(&next, &blobs);
        assert_eq!(next.load_resume_data(), 1);
        let t = next.get(&ih).unwrap();
        assert_eq!(
            t.peer_id_or(ENGINE),
            before,
            "the same peer after a restart"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A record from before per-torrent ids is loaded as it is (nothing is
    /// drawn at load, so loading a million of them writes nothing), and the
    /// torrent presents its own id the first time it is asked: under the
    /// client's fingerprint, never the engine's, the same every time after,
    /// and carried by its record from then on.
    #[test]
    fn an_old_record_presents_its_own_id_from_its_first_use() {
        let (mgr, root) = manager("old");
        let blob = torrent_bytes("delta");
        serve(&mgr, std::slice::from_ref(&blob));
        let (ih, _) = mgr.add_torrent_bytes(&blob, "/tmp", true, true).unwrap();
        let mut rd = mgr.export_state(&ih).unwrap();
        rd.peer_id_tail.clear();
        let (other, root2) = manager("old-b");
        other.import_state_bytes(&rd, &blob).unwrap();
        let t = other.get(&ih).unwrap();
        assert!(!t.has_own_peer_id(), "nothing drawn at load");
        assert!(other.export_state(&ih).unwrap().peer_id_tail.is_empty());
        let first = t.peer_id_or(ENGINE);
        assert_ne!(first, ENGINE, "its own id from its first use");
        assert_eq!(first[..8], ENGINE[..8], "under the client's fingerprint");
        assert!(t.has_own_peer_id());
        assert_eq!(t.peer_id_or(ENGINE), first, "the same every time");
        assert!(!t.draw_own_peer_id(), "never a second draw");
        assert_eq!(
            other.export_state(&ih).unwrap().peer_id_tail.as_bytes(),
            &first[8..],
            "and the record carries it"
        );
        // The ordinary sweep saves it: the next restart presents the same id.
        other.save_all_resume();
        other.flush_all_resume();
        drop(t);
        drop(other);
        let next = again(&root2);
        serve(&next, std::slice::from_ref(&blob));
        assert_eq!(next.load_resume_data(), 1);
        let t = next.get(&ih).unwrap();
        assert!(t.has_own_peer_id(), "read back from the store");
        assert_eq!(t.peer_id_or(ENGINE), first, "the same peer after a restart");
        for r in [root, root2] {
            let _ = std::fs::remove_dir_all(r);
        }
    }
}
