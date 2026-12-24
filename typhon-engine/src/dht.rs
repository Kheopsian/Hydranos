//! BEP 5 DHT integration via `librqbit-dht`.
//!
//! We bootstrap a DHT node at startup and, for every non-`private` torrent,
//! spawn a task that streams peers via `get_peers()` and funnels them into
//! the existing dial queue (`crate::tracker::enqueue_dial`).
//!
//! Each lookup carries the engine's announced port, so the nodes closest to
//! the info hash are sent `announce_peer` and the swarm learns our address.
//! Without a port `librqbit-dht` only searches, and nobody who relied on the
//! DHT could find us, seeds included. A stream keeps the port it was opened
//! with, so a search whose port to announce changed (a forwarded port that
//! arrives or moves, a rebind, the startup hold released) is reopened.
//!
//! A finished torrent whose seeds are not followed (`dht_follow_seeds =
//! false`) drops the endless search but is still announced: one short lookup
//! every `ANNOUNCE_INTERVAL`, the first one spread over that interval, its
//! peers left to dial us.
//!
//! Private-tracker torrents (`TorrentMeta.private == true`) are skipped — BEP 27
//! forbids DHT for those and many trackers ban clients that announce them.
//!
//! Every spawned task is registered in `TRACKED` so it can be cancelled. Without
//! that, the only way out of the stream loop was the `is_removed` flag, and it is
//! only observed when the stream happens to yield a peer — so a *stopped* torrent
//! kept its `get_peers` recursion running forever, and a *removed* one could too
//! if its stream went quiet. Upstream's `request_peers_forever` pushes into an
//! unbounded `FuturesUnordered`, so an orphaned task is not merely idle: it grows
//! the heap for as long as the process lives.

use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use futures::StreamExt;
pub use librqbit_dht::SwarmEstimate;
use librqbit_dht::{Dht, DhtBuilder, Id20, SCRAPE_INTERVAL};
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tracing::{info, warn};

use crate::torrent::meta::{InfoHash, TorrentState, TorrentStatus};

/// Whether a scrape of this torrent's swarm is worth its packets: only while no
/// tracker has answered with a count, the one case where the estimate is shown.
/// False once the torrent is gone.
fn scrape_wanted_by(torrent: std::sync::Weak<TorrentState>) -> impl Fn() -> bool + Send + Sync {
    move || {
        torrent
            .upgrade()
            .is_some_and(|t| !t.scrape_known.load(Ordering::Relaxed))
    }
}

/// How long an estimate of a swarm stays readable: two scrape cycles. A torrent
/// that stopped, or whose scrape nobody answered, reads as unmeasured after it
/// rather than keeping a number nobody refreshes.
pub const SWARM_ESTIMATE_TTL: Duration = Duration::from_secs(2 * SCRAPE_INTERVAL.as_secs());

/// The latest BEP 33 estimate of each swarm an engine's DHT scraped, with the
/// moment it was made. One entry per torrent, replaced by each scrape, so it
/// holds at most one per tracked torrent. Display only: the panel and the list
/// read it, nothing decides on it. The clock is passed in.
#[derive(Default)]
pub struct SwarmCache {
    map: DashMap<InfoHash, (SwarmEstimate, Instant)>,
}

impl SwarmCache {
    pub fn put(&self, info_hash: InfoHash, estimate: SwarmEstimate, now: Instant) {
        self.map.insert(info_hash, (estimate, now));
    }

    /// The estimate, unless it is older than `SWARM_ESTIMATE_TTL`; a stale one
    /// is dropped on the way.
    pub fn get(&self, info_hash: &InfoHash, now: Instant) -> Option<SwarmEstimate> {
        // Hoard has no DHT: its cache is empty, and a list of a million rows
        // must not pay a hash and a shard lock each to learn it.
        if self.map.is_empty() {
            return None;
        }
        let (estimate, at) = *self.map.get(info_hash)?;
        if now.saturating_duration_since(at) > SWARM_ESTIMATE_TTL {
            self.map.remove_if(info_hash, |_, (_, seen)| *seen == at);
            return None;
        }
        Some(estimate)
    }

    pub fn remove(&self, info_hash: &InfoHash) {
        self.map.remove(info_hash);
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Whether an engine may run a DHT node, and why not when it may not.
///
/// Decided in one place for the two discovery mechanisms that speak plain UDP
/// to strangers -- the DHT and Local Service Discovery --
/// because they share the reason to be off: the SOCKS5 proxy here has no UDP
/// ASSOCIATE, so neither can go through it. A DHT node behind the proxy would
/// leave by the host's route and hand its real address to every node in the
/// routing table, which is exactly what the proxy was set up to hide. qBittorrent
/// does the same: with a proxy for peers, DHT and LSD are off.
///
/// PEX is NOT covered: it rides the peer connections, which are proxied.
///
/// A tunnel is not a proxy. An engine pinned to a WireGuard device keeps its
/// DHT, pinned to the same device (`DhtSession::start`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Discovery {
    On,
    /// Off, with the sentence the log and the API say it with.
    Off(&'static str),
}

pub const OFF_BY_CONFIG: &str = "disabled by config";
pub const OFF_BEHIND_PROXY: &str =
    "off behind the SOCKS5 proxy: the DHT is plain UDP, the proxy carries no UDP, and DHT nodes would see this host's address";
pub const LSD_OFF_BEHIND_PROXY: &str =
    "off behind the SOCKS5 proxy: LSD is UDP multicast, which no proxy carries, and it would announce this host's own address";

impl Discovery {
    pub fn is_on(&self) -> bool {
        matches!(self, Discovery::On)
    }
}

/// The DHT decision for one engine.
pub fn dht_policy(config: &crate::config::EngineConfig) -> Discovery {
    if !config.dht_enabled {
        Discovery::Off(OFF_BY_CONFIG)
    } else if !config.socks5_outbound_host.trim().is_empty() {
        Discovery::Off(OFF_BEHIND_PROXY)
    } else {
        Discovery::On
    }
}

/// The Local Service Discovery (BEP 14) decision (`lsd::start`).
///
/// Multicast on the LAN, never through a proxy, so it is off behind one for
/// the same reason as the DHT. Its own switch, `lsd_enabled`, rather than the
/// DHT's: a hoard can want one without the other.
pub fn lsd_policy(config: &crate::config::EngineConfig) -> Discovery {
    if !config.lsd_enabled {
        Discovery::Off(OFF_BY_CONFIG)
    } else if !config.socks5_outbound_host.trim().is_empty() {
        Discovery::Off(LSD_OFF_BEHIND_PROXY)
    } else {
        Discovery::On
    }
}

/// The bootstrap routers to hand the DHT of a node on `device`. None leaves it
/// to resolve their names itself, with the host's resolver, retrying until the
/// network answers.
///
/// Not for a managed tunnel, whose names go to its own server, nor for any
/// other pinned device while the host's resolver is refused
/// (`dns_no_host_fallback`).
async fn bootstrap_addrs(device: Option<&str>, refuse_host: bool) -> Option<Vec<String>> {
    let device = device.map(str::trim).filter(|d| !d.is_empty())?;
    if !refuse_host && !crate::tunneldns::is_tunnel(device) {
        return None;
    }
    Some(tunnel_bootstrap(device, refuse_host).await)
}

/// The bootstrap routers as addresses, resolved by the tunnel's DNS server.
///
/// The DHT resolves its routers itself with the host's resolver, which for an
/// engine in a managed tunnel tells the host's DNS provider that this machine
/// runs a DHT node. Handing it literal addresses leaves it nothing to resolve.
/// A router the tunnel cannot resolve is dropped, never asked of the host: no
/// router at all is a DHT that does not bootstrap, the trackers carry on.
async fn tunnel_bootstrap(device: &str, refuse_host: bool) -> Vec<String> {
    let mut out = Vec::new();
    for router in librqbit_dht::DHT_BOOTSTRAP {
        let Some((host, port)) = router.rsplit_once(':') else {
            continue;
        };
        match crate::tunneldns::resolve_with(device, host, refuse_host).await {
            Ok(ips) => {
                out.extend(ips.into_iter().map(|ip| {
                    std::net::SocketAddr::new(ip, port.parse().unwrap_or(6881)).to_string()
                }))
            }
            Err(e) => warn!(
                "[dht] bootstrap router {} not resolved through the tunnel: {}",
                host, e
            ),
        }
    }
    out
}

/// One DHT node, owned by one engine.
///
/// This used to be a set of `OnceLock` statics, which was sound while one
/// engine meant one process. Hydra 4 carries race and hoard in the same
/// process: a shared node would have given both engines one identity and one
/// UDP port, merged their tracked-torrent tables, and -- because the counters
/// were global too -- reported the sum of both under whichever engine was
/// asked. It would also have quietly undone `enable_dht = false` on hoard,
/// which is what keeps 240k idle torrents from paying for a DHT they never use.
pub struct DhtSession {
    dht: Dht,
    /// Live tasks, keyed by info hash. One entry per tracked torrent.
    tracked: DashMap<InfoHash, Tracked>,
    torrents_tracked: AtomicU64,
    peers_discovered: AtomicU64,
    peers_dialed: AtomicU64,
    /// `dht_follow_seeds`: keep `get_peers` running for finished torrents.
    /// Starts true, the behaviour so far; `session.rs` sets it from the config.
    follow_seeds: AtomicBool,
    /// The port to announce, asked again for every lookup. Unset, or None
    /// (`engine_port`), a lookup only searches.
    announce_port: OnceLock<PortSource>,
}

/// Where the port to announce comes from (`set_announce_port`).
type PortSource = Box<dyn Fn() -> Option<u16> + Send + Sync>;

/// How often a finished torrent whose seeds are not followed is announced:
/// libtorrent's `dht_announce_interval`. Nodes keep a peer about 30 minutes.
const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(15 * 60);

/// How long one announce-only lookup runs: the recursion reaches the nodes
/// closest to the hash, and announces to them, well within it.
const ANNOUNCE_WINDOW: Duration = Duration::from_secs(30);

/// How often a search looks again at the port it announces when no peer
/// comes. The tracker runner looks as often at a held announce.
const PORT_CHECK: Duration = Duration::from_secs(15);

/// The wait before a torrent's first announce-only lookup: somewhere in
/// `[0, ANNOUNCE_INTERVAL)`, from its info hash, which is uniform. Without
/// it every seed that is not followed would look up at boot together and
/// stay in step every interval after. Fixed per torrent, so a restart does
/// not bunch them either.
fn announce_jitter(info_hash: &InfoHash) -> Duration {
    let mut head = [0u8; 8];
    head.copy_from_slice(&info_hash[..8]);
    let span = ANNOUNCE_INTERVAL.as_secs() * 1000;
    Duration::from_millis(u64::from_le_bytes(head) % span)
}

/// One tracked torrent: its task, and the bell `track_torrent` rings so a
/// waiting task looks again at whether it should search.
struct Tracked {
    abort: AbortHandle,
    wake: Arc<Notify>,
}

/// Whether a torrent has nothing left to download: seed mode, or no picker
/// (it seeds), or one that lacks no wanted piece.
pub(crate) fn is_finished(t: &TorrentState) -> bool {
    t.seed_mode
        || t.picker
            .get()
            .is_none_or(|p| !p.lock().unwrap_or_else(|e| e.into_inner()).wants_any())
}

/// Whether the DHT should keep searching peers for this torrent: never a
/// private one (BEP 27), and a finished one only when `follow_seeds` is on.
/// A public torrent that does not search is still announced.
pub fn searches_in_dht(t: &TorrentState, follow_seeds: bool) -> bool {
    t.meta.allows_peer_discovery() && (follow_seeds || !is_finished(t))
}

/// The port an engine's DHT lookups announce, None when they must not
/// announce at all: the same holds as the tracker runner's. Held at startup
/// (`start_paused`: no dial, no announce until released), and while a
/// forwarded port is not known yet (a lookup would hand out a port nothing
/// listens on).
pub fn engine_port(mgr: &crate::torrent::TorrentManager, configured: u16) -> Option<u16> {
    if mgr.limiter().dials_paused() || mgr.port_pending() {
        return None;
    }
    Some(mgr.announced_port(configured))
}

impl DhtSession {
    /// Bootstrap a node. None when bootstrap fails, which is not fatal: the
    /// engine keeps announcing to its trackers.
    ///
    /// `device` pins the node's socket like every other socket of the engine.
    /// It was built on the default route whatever `bind_interface` said, so an
    /// engine behind a tunnel ran its DHT from the host's own address. A pin
    /// that fails is a DHT that does not start, never one that runs unpinned.
    pub async fn start(device: Option<&str>) -> Option<Arc<Self>> {
        let config = librqbit_dht::DhtConfig {
            bind_device: device.map(str::to_string),
            bootstrap_addrs: bootstrap_addrs(device, crate::tunneldns::refuses_host_fallback())
                .await,
            ..Default::default()
        };
        match DhtBuilder::with_config(config).await {
            Ok(dht) => {
                match device {
                    Some(d) => info!("[dht] bootstrapped, pinned to device {}", d),
                    None => info!("[dht] bootstrapped"),
                }
                Some(Arc::new(Self {
                    dht,
                    tracked: DashMap::new(),
                    torrents_tracked: AtomicU64::new(0),
                    peers_discovered: AtomicU64::new(0),
                    peers_dialed: AtomicU64::new(0),
                    follow_seeds: AtomicBool::new(true),
                    announce_port: OnceLock::new(),
                }))
            }
            Err(e) => {
                warn!("[dht] bootstrap failed: {:#}", e);
                None
            }
        }
    }

    /// Set `dht_follow_seeds` (default true) for the torrents tracked from now on.
    pub fn set_follow_seeds(&self, follow: bool) {
        self.follow_seeds.store(follow, Ordering::Relaxed);
    }

    /// Where the port to announce comes from: the engine's announced port
    /// (the external one behind NAT-PMP), None while lookups must not
    /// announce (`engine_port`). Set once, before any torrent is tracked;
    /// asked again at every lookup and, during a search, every `PORT_CHECK`.
    pub fn set_announce_port(&self, port: impl Fn() -> Option<u16> + Send + Sync + 'static) {
        let _ = self.announce_port.set(Box::new(port));
    }

    fn port_to_announce(&self) -> Option<u16> {
        self.announce_port
            .get()
            .and_then(|port| port())
            .filter(|p| *p != 0)
    }

    /// Handle to the node. Magnet resolution needs peers for an info hash that
    /// has no TorrentState behind it yet.
    pub fn handle(&self) -> Dht {
        self.dht.clone()
    }

    /// Nodes in this engine's routing table: qBittorrent's `dht_nodes`.
    pub fn node_count(&self) -> usize {
        self.dht.stats().routing_table_size
    }

    /// Number of torrents currently streaming peers from the DHT.
    pub fn tracked_count(&self) -> usize {
        self.tracked.len()
    }

    pub fn torrents_tracked(&self) -> u64 {
        self.torrents_tracked.load(Ordering::Relaxed)
    }

    pub fn peers_discovered(&self) -> u64 {
        self.peers_discovered.load(Ordering::Relaxed)
    }

    pub fn peers_dialed(&self) -> u64 {
        self.peers_dialed.load(Ordering::Relaxed)
    }

    /// Register a torrent with the DHT. Skips `private` torrents (BEP 27),
    /// and stopped ones: a torrent added `stopped` or adopted paused (an
    /// engine move) is silent on the DHT as on its trackers, until
    /// `start_torrent` clears `is_paused` and tracks it.
    /// Spawns a task that streams peers, enqueues them for dialing, and
    /// announces the torrent on every lookup.
    ///
    /// Idempotent: a torrent already tracked keeps its existing task rather
    /// than gaining a second one. `start_torrent` calls this on every resume,
    /// and the boot loop calls it for every loaded torrent. The existing task
    /// is woken, so a finished torrent that needs pieces again searches now
    /// rather than at its next announce.
    pub fn track_torrent(self: &Arc<Self>, torrent: Arc<TorrentState>) {
        if !torrent.meta.allows_peer_discovery() || torrent.is_paused.load(Ordering::Relaxed) {
            return;
        }
        let ih = torrent.info_hash;
        if let Some(entry) = self.tracked.get(&ih) {
            entry.wake.notify_one();
            return;
        }
        let dht = self.dht.clone();
        let weak = Arc::downgrade(&torrent);
        self.track_with(torrent, move |port| {
            // The estimate goes to the cache of the engine that holds the
            // torrent; a torrent gone by then takes nothing with it.
            let weak = weak.clone();
            let sink = weak.clone();
            dht.get_peers_scrape(
                Id20::new(ih),
                port,
                scrape_wanted_by(weak),
                move |estimate| {
                    if let Some(t) = sink.upgrade() {
                        t.record_dht_swarm(estimate, Instant::now());
                    }
                },
            )
        });
    }

    /// The body of `track_torrent`, over any lookup: `lookup(port)` opens a
    /// stream of peers that announces `port` when it is Some.
    ///
    /// The task searches while `searches_in_dht` says so, and reopens the
    /// search when the port to announce changes (`search`). Once it does not
    /// search (finished, seeds not followed) it announces every
    /// `ANNOUNCE_INTERVAL` instead, the first time after `announce_jitter`,
    /// and searches again when woken for a torrent that needs pieces again.
    /// When the task ends (the torrent was removed, or a search stream ended)
    /// the entry leaves `tracked` and `torrents_tracked` with it, so a later
    /// `track_torrent` tracks it afresh and the count stays true.
    fn track_with<L, S>(self: &Arc<Self>, torrent: Arc<TorrentState>, mut lookup: L)
    where
        L: FnMut(Option<u16>) -> S + Send + 'static,
        S: futures::Stream<Item = std::net::SocketAddr> + Send + 'static,
    {
        let ih = torrent.info_hash;
        let session = self.clone();
        let wake = Arc::new(Notify::new());
        let woken = wake.clone();
        let handle = tokio::spawn(async move {
            // A deadline, not a delay: a wake (`track_torrent`) that leaves
            // the torrent announce-only does not push its announce back.
            let mut announce_at = tokio::time::Instant::now() + announce_jitter(&ih);
            while !torrent.is_removed.load(Ordering::Relaxed) {
                if session.searches(&torrent) {
                    let port = session.port_for(&torrent);
                    if session
                        .search(&torrent, lookup(port), port)
                        .await
                        .is_break()
                    {
                        break;
                    }
                    continue;
                }
                tokio::select! {
                    _ = tokio::time::sleep_until(announce_at) => {
                        announce_at = tokio::time::Instant::now() + ANNOUNCE_INTERVAL;
                        if let Some(port) = session.port_for(&torrent) {
                            announce_once(lookup(Some(port))).await;
                        }
                    }
                    _ = woken.notified() => {}
                }
            }
            session.untrack_torrent(&ih);
        });
        // Race: two concurrent track_torrent calls for the same hash both pass
        // the `tracked.get` check. The loser's task is aborted so we never
        // leak one.
        let entry = Tracked {
            abort: handle.abort_handle(),
            wake,
        };
        if let Some(previous) = self.tracked.insert(ih, entry) {
            previous.abort.abort();
        } else {
            self.torrents_tracked.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn searches(&self, torrent: &TorrentState) -> bool {
        searches_in_dht(torrent, self.follow_seeds.load(Ordering::Relaxed))
    }

    /// The port this torrent's lookups announce: the engine's, unless the
    /// tracker runner is silent for it too. A torrent whose data is gone
    /// (`mark_data_lost`, `park_absent`) is in error and cannot serve a piece;
    /// a stopped one is not tracked (`track_torrent`), and is held here as
    /// well for the moment between `is_paused` and `untrack_torrent`.
    fn port_for(&self, torrent: &TorrentState) -> Option<u16> {
        if torrent.is_paused.load(Ordering::Relaxed)
            || torrent.status.load(Ordering::Relaxed) == TorrentStatus::Error as u8
        {
            return None;
        }
        self.port_to_announce()
    }

    /// Dial what a search stream, opened announcing `opened`, finds.
    /// Continue: the torrent stopped searching (finished, seeds not followed)
    /// or the port to announce is no longer `opened`, which a stream cannot
    /// change: the caller opens another. Break: it was removed or the stream
    /// ended, and the task is over.
    ///
    /// Checked every `PORT_CHECK` as well as at each peer, so a quiet stream
    /// does not keep announcing a port the engine left (a forwarded port that
    /// was still pending when the search opened, or that moved since).
    async fn search<S>(
        &self,
        torrent: &Arc<TorrentState>,
        stream: S,
        opened: Option<u16>,
    ) -> ControlFlow<()>
    where
        S: futures::Stream<Item = std::net::SocketAddr>,
    {
        let mut stream = std::pin::pin!(stream);
        let mut check =
            tokio::time::interval_at(tokio::time::Instant::now() + PORT_CHECK, PORT_CHECK);
        check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            // None: the check is due, no peer came.
            let peer = tokio::select! {
                peer = stream.next() => match peer {
                    Some(addr) => Some(addr),
                    None => return ControlFlow::Break(()),
                },
                _ = check.tick() => None,
            };
            if torrent.is_removed.load(Ordering::Relaxed) {
                return ControlFlow::Break(());
            }
            // Finished since it was tracked and seeds are not followed, or
            // the port moved.
            if !self.searches(torrent) || self.port_for(torrent) != opened {
                return ControlFlow::Continue(());
            }
            let Some(peer_addr) = peer else {
                continue;
            };
            self.peers_discovered.fetch_add(1, Ordering::Relaxed);
            // Anyone can put an address in the DHT.
            if !crate::tracker::may_dial_discovered(peer_addr)
                || torrent.peers.contains_key(&peer_addr)
            {
                continue;
            }
            self.peers_dialed.fetch_add(1, Ordering::Relaxed);
            crate::tracker::enqueue_swarm_dial(peer_addr, torrent.clone());
        }
    }

    /// Cancel a torrent's DHT task. Safe to call for a torrent that was
    /// never tracked (private, or added before the DHT bootstrapped).
    pub fn untrack_torrent(&self, info_hash: &InfoHash) {
        if let Some((_, entry)) = self.tracked.remove(info_hash) {
            entry.abort.abort();
            self.torrents_tracked.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Run one lookup long enough to announce, then drop it. What it finds is
/// left alone: a seed that is not followed waits for peers to dial it.
async fn announce_once<S>(stream: S)
where
    S: futures::Stream<Item = std::net::SocketAddr>,
{
    let _ = tokio::time::timeout(ANNOUNCE_WINDOW, stream.for_each(|_| async {})).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(json: &str) -> crate::config::EngineConfig {
        serde_json::from_str(json).expect("engine config")
    }

    /// A device the operator built by hand is no managed tunnel, but with the
    /// host's resolver refused the DHT must not be left to ask it for the
    /// router names: it gets an empty list, nothing to resolve.
    #[tokio::test]
    async fn a_pinned_device_never_leaves_the_dht_to_resolve_when_the_host_is_refused() {
        assert_eq!(
            bootstrap_addrs(Some("wg-handbuilt"), true).await,
            Some(Vec::new())
        );
        // Without the refusal, and on no device, the DHT resolves as before.
        assert_eq!(bootstrap_addrs(Some("wg-handbuilt"), false).await, None);
        assert_eq!(bootstrap_addrs(None, true).await, None);
    }

    /// ⭐ Behind the SOCKS5 proxy the DHT is off whatever `dht_enabled` says,
    /// and LSD with it; without a proxy the switch is the operator's.
    #[test]
    fn a_proxied_engine_runs_no_dht_and_no_lsd() {
        let proxied =
            config(r#"{"socks5_outbound_host":"10.0.0.1","dht_enabled":true,"lsd_enabled":true}"#);
        assert_eq!(dht_policy(&proxied), Discovery::Off(OFF_BEHIND_PROXY));
        assert_eq!(lsd_policy(&proxied), Discovery::Off(LSD_OFF_BEHIND_PROXY));

        let direct = config(r#"{"dht_enabled":true,"lsd_enabled":true}"#);
        assert!(dht_policy(&direct).is_on());
        assert!(lsd_policy(&direct).is_on());
        let off = config(r#"{"dht_enabled":false}"#);
        assert_eq!(dht_policy(&off), Discovery::Off(OFF_BY_CONFIG));
        // LSD is off unless asked for: the engine has no role to pick a
        // default from, Hydra decides it per role (`Session::lsd_on`).
        assert_eq!(lsd_policy(&off), Discovery::Off(OFF_BY_CONFIG));
    }

    /// A tunnel is not a proxy: an engine pinned to a device keeps its DHT.
    #[test]
    fn a_pinned_engine_keeps_its_dht() {
        let pinned = config(r#"{"bind_device":"wg-race","dht_enabled":true}"#);
        assert!(dht_policy(&pinned).is_on());
    }

    /// A device that does not exist is a DHT that does not start, never one
    /// that falls back to the default route.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_dht_pinned_to_a_missing_device_does_not_start() {
        assert!(DhtSession::start(Some("hy-nodev0")).await.is_none());
    }

    fn manager(tag: &str) -> (Arc<crate::torrent::TorrentManager>, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("typhon-dht-{tag}-{}", std::process::id()));
        let (data, resume) = (root.join("data"), root.join("resume"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&resume).unwrap();
        let mgr = Arc::new(crate::torrent::TorrentManager::new(
            data.to_string_lossy().into_owned(),
            resume.to_string_lossy().into_owned(),
            Arc::new(crate::disk::DiskManager::new(16)),
        ));
        (mgr, root)
    }

    fn torrent_bytes(name: &str, private: bool) -> Vec<u8> {
        let mut info = format!(
            "d6:lengthi16384e4:name{}:{name}12:piece lengthi16384e6:pieces20:",
            name.len()
        )
        .into_bytes();
        let mut piece = [0xCDu8; 20];
        piece[..name.len().min(20)].copy_from_slice(&name.as_bytes()[..name.len().min(20)]);
        info.extend_from_slice(&piece);
        if private {
            info.extend_from_slice(b"7:privatei1e");
        }
        info.push(b'e');
        let mut out = b"d4:info".to_vec();
        out.extend_from_slice(&info);
        out.push(b'e');
        out
    }

    /// Default unchanged, as far as it can be said without a DHT node (no new
    /// symbol, so it also compiles on the parent): a finished public torrent
    /// and a download both allow peer discovery; a private one does not.
    #[test]
    fn peer_discovery_is_allowed_for_public_torrents_finished_or_not() {
        let (mgr, root) = manager("allows");
        let add = |name: &str, private: bool, seed: bool| {
            let (ih, _) = mgr
                .add_torrent_bytes(&torrent_bytes(name, private), "/tmp", false, seed)
                .unwrap();
            mgr.get(&ih).unwrap()
        };
        assert!(add("down", false, false).meta.allows_peer_discovery());
        assert!(add("seed", false, true).meta.allows_peer_discovery());
        assert!(!add("priv", true, false).meta.allows_peer_discovery());
        let _ = std::fs::remove_dir_all(root);
    }

    /// `dht_follow_seeds = false` stops the search for finished torrents; a
    /// download searches either way, and a private torrent never does.
    #[test]
    fn finished_torrents_search_the_dht_only_when_the_option_says_so() {
        let (mgr, root) = manager("follow");
        let add = |name: &str, private: bool, seed: bool| {
            let (ih, _) = mgr
                .add_torrent_bytes(&torrent_bytes(name, private), "/tmp", false, seed)
                .unwrap();
            mgr.get(&ih).unwrap()
        };
        let down = add("down", false, false);
        let seed = add("seed", false, true);
        let private = add("priv", true, false);
        assert!(private.meta.private);
        for follow in [true, false] {
            assert!(
                searches_in_dht(&down, follow),
                "a download searches (follow={follow})"
            );
            assert!(
                !searches_in_dht(&private, follow),
                "a private torrent never does (follow={follow})"
            );
        }
        assert!(searches_in_dht(&seed, true), "default: a seed searches");
        assert!(
            !searches_in_dht(&seed, false),
            "option off: a seed does not"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A node with no bootstrap peers: enough to own a `tracked` table.
    async fn offline_session(
        follow_seeds: bool,
        port: impl Fn() -> Option<u16> + Send + Sync + 'static,
    ) -> Arc<DhtSession> {
        let config = librqbit_dht::DhtConfig {
            bootstrap_addrs: Some(Vec::new()),
            ..Default::default()
        };
        let dht = DhtBuilder::with_config(config)
            .await
            .expect("offline dht node");
        let session = Arc::new(DhtSession {
            dht,
            tracked: DashMap::new(),
            torrents_tracked: AtomicU64::new(0),
            peers_discovered: AtomicU64::new(0),
            peers_dialed: AtomicU64::new(0),
            follow_seeds: AtomicBool::new(follow_seeds),
            announce_port: OnceLock::new(),
        });
        session.set_announce_port(port);
        session
    }

    type SocketAddr = std::net::SocketAddr;
    /// One lookup the task opened: the port it announces, and the sender
    /// behind its stream of peers (dropped, the stream ends).
    type Lookup = (Option<u16>, tokio::sync::mpsc::UnboundedSender<SocketAddr>);

    /// A lookup that reports every stream it opens instead of asking the DHT.
    fn fake_lookups() -> (
        impl Fn(Option<u16>) -> futures::stream::BoxStream<'static, SocketAddr> + Send + 'static,
        tokio::sync::mpsc::UnboundedReceiver<Lookup>,
    ) {
        let (opened_tx, opened_rx) = tokio::sync::mpsc::unbounded_channel();
        let lookup = move |port| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let _ = opened_tx.send((port, tx));
            futures::stream::poll_fn(move |cx| rx.poll_recv(cx)).boxed()
        };
        (lookup, opened_rx)
    }

    async fn next_lookup(opened: &mut tokio::sync::mpsc::UnboundedReceiver<Lookup>) -> Lookup {
        tokio::time::timeout(Duration::from_secs(5), opened.recv())
            .await
            .expect("no lookup was opened")
            .expect("the task is gone")
    }

    const PORT: u16 = 51413;

    /// A public seed that can serve. Added in seed mode with no files on
    /// disk it is in error (data gone), which announces nothing: set it to
    /// Seeding, as a seed whose data is there.
    fn healthy_seed(mgr: &crate::torrent::TorrentManager) -> InfoHash {
        let (ih, _) = mgr
            .add_torrent_bytes(&torrent_bytes("seed", false), "/tmp", false, true)
            .unwrap();
        mgr.get(&ih)
            .unwrap()
            .status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        ih
    }

    /// ⭐ The lookup of a public torrent announces the engine's port, so the
    /// DHT nodes closest to the hash learn where to find us.
    #[tokio::test]
    async fn a_public_torrent_is_announced_with_the_engine_port() {
        let (mgr, root) = manager("announce");
        let (ih, _) = mgr
            .add_torrent_bytes(&torrent_bytes("down", false), "/tmp", false, false)
            .unwrap();
        let session = offline_session(true, || Some(PORT)).await;
        let (lookup, mut opened) = fake_lookups();
        session.track_with(mgr.get(&ih).unwrap(), lookup);
        assert_eq!(next_lookup(&mut opened).await.0, Some(PORT));
        let _ = std::fs::remove_dir_all(root);
    }

    /// A private torrent never reaches the DHT, announce or search (BEP 27).
    #[tokio::test]
    async fn a_private_torrent_is_never_announced() {
        let (mgr, root) = manager("private");
        let (ih, _) = mgr
            .add_torrent_bytes(&torrent_bytes("priv", true), "/tmp", false, false)
            .unwrap();
        let session = offline_session(true, || Some(PORT)).await;
        session.track_torrent(mgr.get(&ih).unwrap());
        assert_eq!(session.tracked_count(), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ `dht_follow_seeds = false`: a seed does not search, but is announced
    /// once per `ANNOUNCE_INTERVAL` by a lookup that lasts `ANNOUNCE_WINDOW`
    /// and dials nothing it finds.
    #[tokio::test(start_paused = true)]
    async fn a_seed_not_followed_is_announced_every_interval_and_dials_nothing() {
        let (mgr, root) = manager("seed-announce");
        let ih = healthy_seed(&mgr);
        let session = offline_session(false, || Some(PORT)).await;
        let (lookup, mut opened) = fake_lookups();
        session.track_with(mgr.get(&ih).unwrap(), lookup);

        let started = tokio::time::Instant::now();
        let (port, peers) = next_lookup_after(&mut opened, ANNOUNCE_INTERVAL).await;
        assert_eq!(port, Some(PORT));
        assert!(
            started.elapsed() >= announce_jitter(&ih),
            "the first announce did not wait for its jitter"
        );
        let first = tokio::time::Instant::now();
        peers.send("192.168.99.7:6881".parse().unwrap()).unwrap();
        tokio::time::sleep(ANNOUNCE_WINDOW + Duration::from_secs(1)).await;
        assert!(peers.is_closed(), "the announce lookup outlived its window");
        assert_eq!(
            (session.peers_discovered(), session.peers_dialed()),
            (0, 0),
            "an announce-only lookup dialed what it found"
        );
        assert_eq!(
            (session.tracked_count(), session.torrents_tracked()),
            (1, 1),
            "the seed left the DHT"
        );

        let (port, _peers) = next_lookup_after(&mut opened, ANNOUNCE_INTERVAL).await;
        assert_eq!(port, Some(PORT));
        assert!(first.elapsed() >= ANNOUNCE_INTERVAL);
        let _ = std::fs::remove_dir_all(root);
    }

    /// An address no peer could be at is not dialled, whatever the DHT says;
    /// a neighbour on the LAN still is.
    #[tokio::test]
    async fn a_dht_address_no_peer_could_be_at_is_not_dialled() {
        let (mgr, root) = manager("implausible");
        let ih = healthy_seed(&mgr);
        let session = offline_session(true, || Some(PORT)).await;
        let torrent = mgr.get(&ih).unwrap();
        let found: Vec<SocketAddr> = [
            "127.0.0.1:631",
            "[::1]:631",
            "[::ffff:127.0.0.1]:631",
            "169.254.1.1:80",
            "224.0.0.1:6881",
            "0.0.0.0:6881",
            "192.168.99.8:0",
            "192.168.99.7:6881",
        ]
        .iter()
        .map(|a| a.parse().unwrap())
        .collect();
        let opened = session.port_for(&torrent);
        let _ = session
            .search(&torrent, futures::stream::iter(found), opened)
            .await;
        assert_eq!(session.peers_dialed(), 1, "only the LAN peer is dialled");
        let _ = std::fs::remove_dir_all(root);
    }

    /// No port known yet (a forwarded port still pending): a seed that is not
    /// followed opens no lookup at all, rather than one that announces
    /// nothing.
    #[tokio::test(start_paused = true)]
    async fn a_seed_not_followed_is_not_looked_up_while_the_port_is_unknown() {
        let (mgr, root) = manager("seed-noport");
        let ih = healthy_seed(&mgr);
        let session = offline_session(false, || None).await;
        let (lookup, mut opened) = fake_lookups();
        session.track_with(mgr.get(&ih).unwrap(), lookup);
        let none = tokio::time::timeout(ANNOUNCE_INTERVAL * 2, opened.recv()).await;
        assert!(
            none.is_err(),
            "a lookup was opened with no port to announce"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// `dht_follow_seeds = false`: a download that finishes drops its search
    /// at the next peer found and is announced instead, still tracked. Once it
    /// needs pieces again, `track_torrent` (a start) wakes it into a search at
    /// once rather than at its next announce.
    #[tokio::test(start_paused = true)]
    async fn a_finished_download_stops_searching_and_searches_again_when_started() {
        let (mgr, root) = manager("finish");
        let (ih, _) = mgr
            .add_torrent_bytes(&torrent_bytes("fin", false), "/tmp", false, false)
            .unwrap();
        let torrent = mgr.get(&ih).unwrap();
        let session = offline_session(false, || Some(PORT)).await;
        let (lookup, mut opened) = fake_lookups();
        session.track_with(torrent.clone(), lookup);
        let (_, search) = next_lookup(&mut opened).await;

        let picker = || torrent.picker.get().expect("picker").lock().unwrap();
        picker().set_have(0);
        assert!(!searches_in_dht(&torrent, false));
        search.send("192.168.99.7:6881".parse().unwrap()).unwrap();
        let (port, announce) = next_lookup_after(&mut opened, ANNOUNCE_INTERVAL).await;
        assert_eq!(port, Some(PORT), "the finished torrent is not announced");
        assert!(search.is_closed(), "the search outlived the download");
        assert_eq!(
            (session.tracked_count(), session.torrents_tracked()),
            (1, 1)
        );
        tokio::time::sleep(ANNOUNCE_WINDOW + Duration::from_secs(1)).await;
        assert!(announce.is_closed());

        // Needs a piece again; started, it searches now.
        picker().clear_have(0);
        let woken = tokio::time::Instant::now();
        session.track_torrent(torrent.clone());
        let (port, search) = next_lookup(&mut opened).await;
        assert_eq!(port, Some(PORT));
        assert!(
            woken.elapsed() < ANNOUNCE_INTERVAL,
            "waited for the next announce"
        );
        tokio::time::sleep(ANNOUNCE_WINDOW * 2).await;
        assert!(
            !search.is_closed(),
            "a search is not an announce: it stays open"
        );
        assert_eq!(session.torrents_tracked(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A search stream that ends takes its entry with it, so a later
    /// `track_torrent` tracks the torrent afresh and the count stays true.
    #[tokio::test]
    async fn a_search_that_ends_is_forgotten() {
        let (mgr, root) = manager("forget");
        let (ih, _) = mgr
            .add_torrent_bytes(&torrent_bytes("fin", false), "/tmp", false, false)
            .unwrap();
        let session = offline_session(true, || Some(PORT)).await;
        let (lookup, mut opened) = fake_lookups();
        session.track_with(mgr.get(&ih).unwrap(), lookup);
        drop(next_lookup(&mut opened).await);
        for _ in 0..100 {
            if session.tracked_count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            (session.tracked_count(), session.torrents_tracked()),
            (0, 0),
            "the ended search left its entry behind"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A stream announces the port it was opened with, so a search whose
    /// port changes is reopened: none yet (a forwarded port pending, the
    /// startup hold) -> the forwarded one -> the one it moved to. A search
    /// whose port holds still is left alone.
    #[tokio::test(start_paused = true)]
    async fn a_search_reopens_when_the_port_to_announce_changes() {
        let (mgr, root) = manager("reopen");
        let (ih, _) = mgr
            .add_torrent_bytes(&torrent_bytes("down", false), "/tmp", false, false)
            .unwrap();
        let port = Arc::new(std::sync::Mutex::new(None::<u16>));
        let source = port.clone();
        let session = offline_session(true, move || *source.lock().unwrap()).await;
        let (lookup, mut opened) = fake_lookups();
        session.track_with(mgr.get(&ih).unwrap(), lookup);

        let (first, unknown) = next_lookup(&mut opened).await;
        assert_eq!(first, None);
        // Senders held, so a stream ends only when the task drops it.
        let mut held = Vec::new();
        for now in [40001, 40002] {
            *port.lock().unwrap() = Some(now);
            let (announced, peers) = next_lookup_after(&mut opened, PORT_CHECK).await;
            assert_eq!(announced, Some(now), "the search kept its old port");
            held.push(peers);
        }
        assert!(held[0].is_closed(), "the search on the old port lives on");
        assert!(
            unknown.is_closed(),
            "the search opened without a port lives on"
        );
        let quiet = tokio::time::timeout(PORT_CHECK * 4, opened.recv()).await;
        assert!(
            quiet.is_err(),
            "a search was reopened for an unchanged port"
        );
        assert_eq!(session.torrents_tracked(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A torrent whose data is gone (status Error, as `mark_data_lost` and
    /// `park_absent` leave it) stops announcing, as the tracker runner does.
    #[tokio::test(start_paused = true)]
    async fn a_torrent_whose_data_is_gone_stops_announcing() {
        let (mgr, root) = manager("gone");
        let (ih, _) = mgr
            .add_torrent_bytes(&torrent_bytes("down", false), "/tmp", false, false)
            .unwrap();
        let torrent = mgr.get(&ih).unwrap();
        let session = offline_session(true, || Some(PORT)).await;
        let (lookup, mut opened) = fake_lookups();
        session.track_with(torrent.clone(), lookup);
        let (port, _search) = next_lookup(&mut opened).await;
        assert_eq!(port, Some(PORT));

        torrent.mark_data_lost("test: the files are gone");
        assert_eq!(
            torrent.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8
        );
        let (port, _held) = next_lookup_after(&mut opened, PORT_CHECK).await;
        assert_eq!(port, None, "a torrent with no data is still announced");
        let _ = std::fs::remove_dir_all(root);
    }

    /// The engine's lookups announce nothing while dials and announces are
    /// held at startup (`start_paused`) or the forwarded port is pending, and
    /// the external port behind NAT-PMP otherwise.
    #[test]
    fn the_engine_port_is_held_while_dials_are_paused_or_the_port_is_pending() {
        let (mgr, root) = manager("engine-port");
        assert_eq!(engine_port(&mgr, 6881), Some(6881));
        mgr.set_external_port(41000);
        assert_eq!(engine_port(&mgr, 6881), Some(41000), "not the NAT's port");

        mgr.limiter().set_dials_paused(true);
        assert_eq!(
            engine_port(&mgr, 6881),
            None,
            "announced during start_paused"
        );
        mgr.limiter().set_dials_paused(false);

        mgr.set_port_pending(true);
        assert_eq!(engine_port(&mgr, 6881), None, "announced a pending port");
        mgr.set_port_pending(false);
        assert_eq!(engine_port(&mgr, 6881), Some(41000));
        let _ = std::fs::remove_dir_all(root);
    }

    /// Seeds that are not followed do not all make their first announce at
    /// once: the wait is spread over the interval by info hash.
    #[test]
    fn first_announces_are_spread_over_the_interval() {
        let waits: std::collections::HashSet<Duration> = (0..=255u8)
            .map(|b| {
                let mut ih = [0u8; 20];
                ih[0] = b;
                ih[5] = b.wrapping_mul(31);
                announce_jitter(&ih)
            })
            .collect();
        assert!(waits.iter().all(|w| *w < ANNOUNCE_INTERVAL));
        assert!(
            waits.len() > 200,
            "first announces bunch up: {}",
            waits.len()
        );
    }

    /// ⭐ A public torrent added `stopped` (or adopted paused by an engine
    /// move) is silent on the DHT, as on its trackers: the add's own
    /// `track_in_dht` starts no task, so nothing announces our port. The
    /// same add, not stopped, is tracked.
    #[tokio::test]
    async fn a_stopped_add_opens_no_lookup() {
        let (mgr, root) = manager("stopped-add");
        let session = offline_session(true, || Some(PORT)).await;
        mgr.set_dht(session.clone());
        let (ih, _) = mgr
            .add_torrent_bytes(&torrent_bytes("stopped", false), "/tmp", true, false)
            .unwrap();
        assert!(mgr.get(&ih).unwrap().is_paused.load(Ordering::Relaxed));
        assert_eq!(session.tracked_count(), 0, "a stopped add is on the DHT");

        mgr.add_torrent_bytes(&torrent_bytes("running", false), "/tmp", false, false)
            .unwrap();
        assert_eq!(session.tracked_count(), 1, "a running add is not tracked");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A torrent stopped while it searches stops announcing at once, in the
    /// moment before `stop_torrent` untracks it.
    #[tokio::test(start_paused = true)]
    async fn a_torrent_stopped_while_searching_announces_nothing() {
        let (mgr, root) = manager("stop-search");
        let (ih, _) = mgr
            .add_torrent_bytes(&torrent_bytes("down", false), "/tmp", false, false)
            .unwrap();
        let torrent = mgr.get(&ih).unwrap();
        let session = offline_session(true, || Some(PORT)).await;
        let (lookup, mut opened) = fake_lookups();
        session.track_with(torrent.clone(), lookup);
        let (port, _search) = next_lookup(&mut opened).await;
        assert_eq!(port, Some(PORT));

        torrent.is_paused.store(true, Ordering::Relaxed);
        let (port, _held) = next_lookup_after(&mut opened, PORT_CHECK).await;
        assert_eq!(port, None, "a stopped torrent is still announced");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A wake that leaves a seed announce-only (`track_torrent` on a start
    /// or at boot) does not push its announce back: the wait is a deadline.
    #[tokio::test(start_paused = true)]
    async fn a_wake_does_not_push_an_announce_back() {
        let (mgr, root) = manager("wake-keep");
        let ih = healthy_seed(&mgr);
        let jitter = announce_jitter(&ih);
        assert!(jitter > Duration::from_secs(2), "pick a seed with a wait");
        let session = offline_session(false, || Some(PORT)).await;
        let (lookup, mut opened) = fake_lookups();
        let started = tokio::time::Instant::now();
        session.track_with(mgr.get(&ih).unwrap(), lookup);

        tokio::time::sleep(jitter / 2).await;
        session.track_torrent(mgr.get(&ih).unwrap());
        let (port, _peers) = next_lookup_after(&mut opened, ANNOUNCE_INTERVAL).await;
        assert_eq!(port, Some(PORT));
        assert!(
            started.elapsed() <= jitter + Duration::from_secs(1),
            "the wake pushed the announce back: {:?} for a wait of {:?}",
            started.elapsed(),
            jitter
        );
        let _ = std::fs::remove_dir_all(root);
    }

    async fn next_lookup_after(
        opened: &mut tokio::sync::mpsc::UnboundedReceiver<Lookup>,
        wait: Duration,
    ) -> Lookup {
        tokio::time::timeout(wait * 2, opened.recv())
            .await
            .expect("no lookup was opened")
            .expect("the task is gone")
    }

    // The DHT is asked about a swarm only while no tracker has counted it, and
    // not any more once one does.
    #[test]
    fn a_swarm_a_tracker_has_counted_is_not_scraped() {
        let (mgr, root) = manager("scrape-wanted");
        let ih = healthy_seed(&mgr);
        let t = mgr.get(&ih).unwrap();
        let wanted = scrape_wanted_by(Arc::downgrade(&t));
        assert!(wanted(), "no tracker has answered");
        t.scrape_known.store(true, Ordering::Relaxed);
        assert!(!wanted(), "a tracker gave a count (a 0 is one)");
        t.scrape_known.store(false, Ordering::Relaxed);
        assert!(wanted());
        drop(t);
        mgr.remove_torrent(&ih, true).unwrap();
        assert!(!wanted(), "a torrent that is gone is not scraped");
        let _ = std::fs::remove_dir_all(root);
    }

    fn estimate(seeds: u64, leechers: u64, saturated: bool) -> SwarmEstimate {
        SwarmEstimate {
            seeds,
            leechers,
            saturated,
        }
    }

    // An estimate is read while it is fresh and is gone after two scrape
    // cycles. The clock is the test's.
    #[test]
    fn an_estimate_is_exposed_while_fresh_and_gone_when_too_old() {
        let cache = SwarmCache::default();
        let t0 = Instant::now();
        let ih = [1u8; 20];
        assert_eq!(cache.get(&ih, t0), None, "nothing scraped yet");
        cache.put(ih, estimate(1225, 40, false), t0);
        assert_eq!(cache.get(&ih, t0), Some(estimate(1225, 40, false)));
        assert_eq!(
            cache.get(&ih, t0 + SWARM_ESTIMATE_TTL),
            Some(estimate(1225, 40, false)),
            "exactly two cycles old is still fresh"
        );
        assert_eq!(
            cache.get(&ih, t0 + SWARM_ESTIMATE_TTL + Duration::from_secs(1)),
            None
        );
        assert!(cache.is_empty(), "a stale entry does not stay");
        assert_eq!(SWARM_ESTIMATE_TTL, SCRAPE_INTERVAL * 2);
    }

    // One estimate per torrent: a new scrape replaces it, it does not add one.
    #[test]
    fn a_new_scrape_replaces_the_estimate() {
        let cache = SwarmCache::default();
        let t0 = Instant::now();
        cache.put([1; 20], estimate(10, 1, false), t0);
        cache.put(
            [1; 20],
            estimate(20, 2, true),
            t0 + Duration::from_secs(600),
        );
        cache.put([2; 20], estimate(5, 5, false), t0);
        assert_eq!(cache.len(), 2);
        assert_eq!(
            cache.get(&[1; 20], t0 + Duration::from_secs(601)),
            Some(estimate(20, 2, true))
        );
    }

    // ⭐ The torrent's row carries the estimate under keys of its own. The
    // tracker's figures stay the tracker's, a 0 from a tracker included, and a
    // torrent without an estimate carries none of the new keys at all.
    #[test]
    fn the_estimate_is_in_its_own_keys_and_the_tracker_figures_do_not_move() {
        let (mgr, root) = manager("estimate-row");
        let ih = healthy_seed(&mgr);
        let t = mgr.get(&ih).unwrap();
        t.scrape_seeders.store(3, Ordering::Relaxed);
        t.scrape_leechers.store(5, Ordering::Relaxed);
        t.scrape_known.store(true, Ordering::Relaxed);

        let before = crate::rpc::dispatch::torrent_to_json(&t);
        for key in [
            "dht_swarm_seeds",
            "dht_swarm_leechers",
            "dht_swarm_saturated",
            "swarm_counted",
        ] {
            assert!(before.get(key).is_none(), "{key} without an estimate");
        }

        let link = t
            .live_trackers
            .link()
            .expect("a torrent in a manager has its link");
        let now = Instant::now();
        link.dht_swarm
            .put(t.info_hash, estimate(1225, 40, true), now);
        let after = crate::rpc::dispatch::torrent_to_json(&t);
        assert_eq!(after["dht_swarm_seeds"], 1225);
        assert_eq!(after["dht_swarm_leechers"], 40);
        assert_eq!(after["dht_swarm_saturated"], true);
        assert_eq!(after["swarm_counted"], true);
        // The tracker's figures are what they were.
        for key in ["list_seeds", "num_seeds", "list_peers"] {
            assert_eq!(after[key], before[key], "{key} moved");
        }
        assert_eq!(
            (after["list_seeds"].as_u64(), after["list_peers"].as_u64()),
            (Some(3), Some(5))
        );

        // Too old, it is not in the row.
        let mut row = before.clone();
        crate::rpc::dispatch::dht_swarm_into(&mut row, &t, now + SWARM_ESTIMATE_TTL * 2);
        assert!(row.get("dht_swarm_seeds").is_none());

        // (The stale read dropped it: a scrape brings it back.)
        t.record_dht_swarm(estimate(1225, 40, true), Instant::now());
        // The tracker said 0: a real zero (counted), whatever the DHT thinks.
        t.scrape_seeders.store(0, Ordering::Relaxed);
        let zero = crate::rpc::dispatch::torrent_to_json(&t);
        assert_eq!(zero["list_seeds"], 0);
        assert_eq!(zero["swarm_counted"], true);
        // No tracker has answered: the row says so.
        t.scrape_known.store(false, Ordering::Relaxed);
        assert_eq!(
            crate::rpc::dispatch::torrent_to_json(&t)["swarm_counted"],
            false
        );
        let _ = std::fs::remove_dir_all(root);
    }

    // A scrape that ends after the torrent was removed puts nothing back.
    #[test]
    fn a_scrape_that_ends_after_the_removal_leaves_no_entry() {
        let (mgr, root) = manager("estimate-late");
        let ih = healthy_seed(&mgr);
        let t = mgr.get(&ih).unwrap();
        mgr.remove_torrent(&ih, true).unwrap();
        // The search's task still holds the torrent (a Weak that resolves).
        t.record_dht_swarm(estimate(9, 9, false), Instant::now());
        assert!(t.live_trackers.link().unwrap().dht_swarm.is_empty());
        assert_eq!(t.dht_swarm(Instant::now()), None);
        let _ = std::fs::remove_dir_all(root);
    }

    // A torrent that is removed takes its estimate with it.
    #[test]
    fn a_removed_torrent_leaves_no_estimate_behind() {
        let (mgr, root) = manager("estimate-removed");
        let ih = healthy_seed(&mgr);
        let t = mgr.get(&ih).unwrap();
        let link = t.live_trackers.link().unwrap();
        link.dht_swarm
            .put(t.info_hash, estimate(7, 7, false), Instant::now());
        assert_eq!(link.dht_swarm.len(), 1);
        mgr.remove_torrent(&ih, true).unwrap();
        assert!(link.dht_swarm.is_empty(), "the entry outlived its torrent");
        let _ = std::fs::remove_dir_all(root);
    }
}
