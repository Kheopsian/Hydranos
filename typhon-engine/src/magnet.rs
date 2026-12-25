//! Magnet resolution: info hash in, raw info dict out.
//!
//! Runs as a background job rather than an RPC call. Resolution takes seconds
//! to minutes (announce, DHT lookup, then BEP 9 against whichever peer answers
//! first) and the RPC dispatch loop is shared by every call on the socket, so
//! blocking in it would stall the whole control plane. Callers kick off a job
//! and poll it.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt;
use librqbit_dht::Id20;
use tracing::{debug, info, warn};

use crate::config::EngineConfig;
use crate::torrent::meta::{draw_peer_id_tail, PEER_ID_TAIL};

/// How long we spend collecting peers before giving up on discovery.
pub const DISCOVERY_BUDGET: Duration = Duration::from_secs(20);

/// Enough peers to have a good chance one carries the dict; past this, more
/// candidates just cost dials.
pub const MAX_PEERS: usize = 100;

/// Whole-job ceiling, so a job cannot sit in `Resolving` forever.
pub const JOB_TIMEOUT: Duration = Duration::from_secs(180);

/// How long a job keeps starting new rounds. Under `JOB_TIMEOUT`, so the last
/// round (discovery plus a fetch wave) ends before the job is declared dead.
pub const RESOLVE_BUDGET: Duration = Duration::from_secs(120);

/// Between two rounds.
const ROUND_PAUSE: Duration = Duration::from_secs(3);

/// Between two asks to the trackers and the DHT within one job.
const DISCOVERY_EVERY: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(30)
};

/// We cannot know the torrent's size before we have the dict, which is the
/// point of the exercise. Trackers only read `left` to tell a leecher from a
/// seeder, and a magnet is always a leecher.
const UNKNOWN_LEFT: u64 = 16384;

#[derive(Clone, Debug)]
pub enum JobState {
    Resolving,
    Done(Vec<u8>),
    Failed(String),
}

struct Job {
    state: JobState,
    started: Instant,
    /// Which `start` this is: a task writes only to its own job.
    id: u64,
    /// The resolving task, stopped when its job is forgotten or replaced.
    task: Option<tokio::task::AbortHandle>,
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// The random part of the peer id one magnet presents, and whether the torrent
/// it becomes may take it over.
struct Identity {
    tail: [u8; PEER_ID_TAIL],
    /// The last resolution got the dict, and so has already sent its `stopped`.
    resolved: bool,
}

/// The magnet resolutions in flight for ONE engine.
///
/// Keyed by info hash, which was unambiguous while one engine meant one
/// process. With two engines sharing a process, the same magnet added to both
/// collided: the second `start` saw a live job and returned false, so that
/// engine never resolved the magnet and never reported a failure either.
#[derive(Default)]
pub struct MagnetJobs {
    map: Mutex<HashMap<[u8; 20], Job>>,
    /// The peer id tail of each magnet, kept from one attempt to the next and
    /// until its torrent takes it (`take_resolved_tail`), so the trackers and
    /// peers see one client from the first announce of the magnet on. Locked
    /// after `map` when both are held.
    identities: Mutex<HashMap<[u8; 20], Identity>>,
    /// The engine's peer policy, so the peers a resolution dials follow
    /// `peer_encryption` like the torrent's own dials do.
    policy: Arc<crate::peer::extension::PeerPolicy>,
    next_id: AtomicU64,
}

impl MagnetJobs {
    /// Jobs whose peer dials follow `policy` (the engine's).
    pub fn with_policy(policy: Arc<crate::peer::extension::PeerPolicy>) -> Self {
        Self {
            policy,
            ..Default::default()
        }
    }

    fn set_state(&self, info_hash: [u8; 20], id: u64, state: JobState) {
        if let Ok(mut map) = self.map.lock() {
            if let Some(job) = map.get_mut(&info_hash).filter(|j| j.id == id) {
                if matches!(state, JobState::Done(_)) {
                    if let Some(i) = self.identities().get_mut(&info_hash) {
                        i.resolved = true;
                    }
                }
                job.state = state;
            }
        }
    }

    /// Current state of a resolution, if we know about one.
    pub fn state_of(&self, info_hash: &[u8; 20]) -> Option<JobState> {
        let map = self.map.lock().ok()?;
        let job = map.get(info_hash)?;
        // A job that blew its ceiling reports as failed rather than resolving
        // forever; the caller can start a fresh one.
        if matches!(job.state, JobState::Resolving) && job.started.elapsed() > JOB_TIMEOUT {
            return Some(JobState::Failed("resolution timed out".into()));
        }
        Some(job.state.clone())
    }

    fn identities(&self) -> std::sync::MutexGuard<'_, HashMap<[u8; 20], Identity>> {
        self.identities.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The peer id tail a new resolution of `info_hash` presents: the one its
    /// earlier attempts did, or a new one.
    fn tail_for(&self, info_hash: [u8; 20]) -> [u8; PEER_ID_TAIL] {
        let mut identities = self.identities();
        let identity = identities.entry(info_hash).or_insert_with(|| Identity {
            tail: draw_peer_id_tail(),
            resolved: false,
        });
        identity.resolved = false;
        identity.tail
    }

    /// The peer id tail for the torrent being added under `info_hash`, if a
    /// magnet for it has resolved. None while one is still resolving (the
    /// .torrent was added by hand meanwhile): that job has yet to send its
    /// `stopped`, which under a shared id would end the torrent's own session.
    pub fn take_resolved_tail(&self, info_hash: &[u8; 20]) -> Option<[u8; PEER_ID_TAIL]> {
        let mut identities = self.identities();
        if !identities.get(info_hash)?.resolved {
            return None;
        }
        identities.remove(info_hash).map(|i| i.tail)
    }

    /// `forget`, and the magnet's peer id with it: the request itself is gone.
    pub fn discard(&self, info_hash: &[u8; 20]) {
        self.forget(info_hash);
        self.identities().remove(info_hash);
    }

    /// Forget a job, so its dict stops occupying memory once collected. The
    /// magnet's peer id stays, for its next attempt or its torrent.
    pub fn forget(&self, info_hash: &[u8; 20]) {
        if let Ok(mut map) = self.map.lock() {
            map.remove(info_hash);
        }
    }

    /// Start resolving, unless a job for this info hash is already alive.
    /// Returns false when one was already running (or finished and uncollected).
    pub fn start(
        self: &Arc<Self>,
        info_hash: [u8; 20],
        trackers: Vec<String>,
        seed_peers: Vec<SocketAddr>,
        config: &EngineConfig,
        binding_id: Option<u32>,
        // The engine's DHT node, if it has one. Passed in rather than read from a
        // global: with two engines in one process, a magnet must be resolved
        // through the node of the engine it was added to.
        dht: Option<librqbit_dht::Dht>,
    ) -> bool {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut map = match self.map.lock() {
                Ok(m) => m,
                Err(_) => return false,
            };
            if let Some(existing) = map.get(&info_hash) {
                if !matches!(existing.state, JobState::Resolving)
                    || existing.started.elapsed() <= JOB_TIMEOUT
                {
                    return false;
                }
            }
            map.insert(
                info_hash,
                Job {
                    state: JobState::Resolving,
                    started: Instant::now(),
                    id,
                    task: None,
                },
            );
        }

        let refusal = if !config.i2p_sam.is_empty() {
            Some("I2P magnets are unsupported; add a .torrent file".to_string())
        } else {
            None
        };
        if let Some(error) = refusal {
            if let Ok(mut map) = self.map.lock() {
                if let Some(job) = map.get_mut(&info_hash) {
                    job.state = JobState::Failed(error);
                }
            }
            return true;
        }

        // Pick the binding this resolution goes out on, so its peer dials carry
        // the engine's egress -- `bind_device` and the outbound SOCKS5 -- like the
        // torrent's own: dialling with none would leave by the default route and
        // show our real address to the whole swarm. By default the same binding
        // the torrent will land on. (Its fwmark is not applied to peer dials, and
        // Hydranos never sets one: see `Binding::fwmark`.)
        let bindings = config.resolved_bindings();
        let binding = match binding_id {
            Some(want) => bindings
                .iter()
                .find(|b| b.id == want)
                .or_else(|| bindings.first()),
            None => bindings.first(),
        };
        let (mut peer_id, egress, port) = match binding {
            Some(b) => (b.peer_id, b.egress.clone(), b.advertised_port),
            None => {
                self.set_state(
                    info_hash,
                    id,
                    JobState::Failed("no usable network binding".into()),
                );
                return true;
            }
        };

        // The magnet's own id under the client's fingerprint, not the engine's:
        // the torrent it becomes keeps it (`take_resolved_tail`).
        peer_id[20 - PEER_ID_TAIL..].copy_from_slice(&self.tail_for(info_hash));

        // The magnet's announces go where the engine's do: through its proxy
        // when it has one. A magnet announced directly would hand the tracker
        // this host's address before the torrent even exists.
        let http_proxy = config.http_proxy();
        let ip_mode = announce_ip_mode(config.enable_ipv6);
        let refuse_cleartext_key = config
            .announce_cleartext_passkey
            .trim()
            .eq_ignore_ascii_case("refuse");
        let refuse_internal = config.tracker_refuse_internal;
        let jobs = self.clone();
        let policy = self.policy.clone();
        let departure = Arc::new(Departure::new(
            info_hash,
            peer_id,
            port,
            egress.device.clone(),
            http_proxy.clone(),
            ip_mode,
        ));
        let resolve = async move {
            // Rounds until the budget runs out, not one. A peer that is still
            // checking the torrent refuses the connection (libtorrent does, for
            // seconds after an add), a tracker answers late, the DHT fills in
            // slowly: one round made each of those a failure, and the magnet
            // waited a minute for its next chance.
            let started = Instant::now();
            let mut last = String::from("no peers found");
            let mut round = 0u32;
            // Peers found so far. Asked again every round; the DHT only every
            // DISCOVERY_EVERY, and each tracker once for the whole job -- each
            // tracker ask is an announce, and a tracker watches how often a
            // peer says `started`.
            let mut peers: Vec<SocketAddr> = seed_peers.clone();
            let mut discovered_at: Option<Instant> = None;
            while started.elapsed() < RESOLVE_BUDGET {
                round += 1;
                if discovered_at.is_none_or(|t| t.elapsed() >= DISCOVERY_EVERY) {
                    discovered_at = Some(Instant::now());
                    for p in discover(
                        info_hash,
                        &trackers,
                        seed_peers.clone(),
                        &peer_id,
                        port,
                        dht.clone(),
                        &egress.device,
                        &http_proxy,
                        ip_mode,
                        refuse_cleartext_key,
                        refuse_internal,
                        &departure,
                    )
                    .await
                    {
                        if !peers.contains(&p) {
                            peers.push(p);
                        }
                    }
                }
                if peers.is_empty() {
                    last = "no peers found".into();
                } else {
                    debug!(
                        "[magnet] round {} for {}: {} candidate peers",
                        round,
                        hex(&info_hash),
                        peers.len()
                    );
                    match crate::peer::metadata::fetch(
                        &peers,
                        info_hash,
                        peer_id,
                        // uTP is skipped for resolution: it is a short, one-shot
                        // exchange and the TCP legs cover it.
                        None,
                        port,
                        egress.clone(),
                        policy.clone(),
                        crate::peer::metadata::DEFAULT_CONCURRENCY,
                    )
                    .await
                    {
                        Ok(dict) => {
                            info!(
                                "[magnet] resolved {} ({} bytes, round {})",
                                hex(&info_hash),
                                dict.len(),
                                round
                            );
                            // `stopped` first: the torrent made from this dict
                            // announces `started` as soon as it is added, and
                            // ours must not arrive after it.
                            departure.finish().await;
                            jobs.set_state(info_hash, id, JobState::Done(dict));
                            return;
                        }
                        Err(e) => last = e,
                    }
                }
                tokio::time::sleep(ROUND_PAUSE).await;
            }
            warn!(
                "[magnet] {} failed after {} rounds: {}",
                hex(&info_hash),
                round,
                last
            );
            departure.finish().await;
            jobs.set_state(info_hash, id, JobState::Failed(last));
        };
        let jobs = self.clone();
        // RESOLVE_BUDGET only stops new rounds from starting; a round with many
        // slow trackers or peers is cut here.
        let task = tokio::spawn(async move {
            if tokio::time::timeout(JOB_TIMEOUT, resolve).await.is_err() {
                let timed_out = JobState::Failed("resolution timed out".into());
                jobs.set_state(info_hash, id, timed_out);
            }
        })
        .abort_handle();
        match self.map.lock() {
            Ok(mut map) => match map.get_mut(&info_hash).filter(|j| j.id == id) {
                Some(job) => job.task = Some(task),
                // Forgotten while it was being spawned.
                None => task.abort(),
            },
            Err(_) => task.abort(),
        }
        true
    }
}

/// The address family a magnet's announces use: both only when the engine
/// listens on IPv6, v4 alone otherwise -- as its torrents' announces do.
fn announce_ip_mode(enable_ipv6: bool) -> crate::tracker::http::IpMode {
    if enable_ipv6 {
        crate::tracker::http::IpMode::Auto
    } else {
        crate::tracker::http::IpMode::V4
    }
}

/// Collect peer candidates from the magnet's trackers and the DHT.
// Every argument is a distinct input the caller already holds; a parameter struct would only move the list.
#[allow(clippy::too_many_arguments)]
async fn discover(
    info_hash: [u8; 20],
    trackers: &[String],
    seed_peers: Vec<SocketAddr>,
    peer_id: &[u8; 20],
    port: u16,
    dht: Option<librqbit_dht::Dht>,
    // The engine's interface: the magnet's announces leave by it, as its
    // metadata dials already did. 4.3 announced magnets by the default route.
    device: &str,
    // The engine's announce proxy (`EngineConfig::http_proxy`).
    proxy: &str,
    // The family the announces keep to: the engine's own announces are v4
    // only unless `enable_ipv6`, and a magnet's must not be the exception.
    ip_mode: crate::tracker::http::IpMode,
    // `announce_cleartext_passkey = "refuse"`: an http:// or udp:// tracker whose
    // URL carries a key is not contacted.
    refuse_cleartext_key: bool,
    // `tracker_refuse_internal`: a tracker whose URL writes an internal address
    // is not contacted.
    refuse_internal: bool,
    // Which trackers this job already announced to, and what to tell them at
    // the end: a tracker already asked is not asked again.
    departure: &Departure,
) -> Vec<SocketAddr> {
    let mut out: Vec<SocketAddr> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for p in seed_peers {
        if seen.insert(p) {
            out.push(p);
        }
    }

    for url in trackers {
        if refuse_internal && crate::tracker::names_internal_address(url) {
            debug!(
                "[magnet] tracker {} skipped: tracker_refuse_internal",
                log_host(url)
            );
            continue;
        }
        if refuse_cleartext_key && crate::tracker::carries_key_in_clear(url) {
            debug!(
                "[magnet] tracker {} skipped: its URL carries a key unencrypted",
                log_host(url)
            );
            continue;
        }
        let udp = crate::tracker::udp::is_udp(url);
        if !(udp || url.starts_with("http://") || url.starts_with("https://")) {
            continue;
        }
        // Once per tracker for the whole job: the peers it gave are already in
        // the job's list, and a second `started` would only be counted.
        if !departure.note(url) {
            continue;
        }
        let asked = if udp {
            // Most public magnets list only UDP trackers.
            let a = crate::tracker::udp::UdpAnnounce {
                tracker: url.clone(),
                info_hash,
                peer_id: *peer_id,
                downloaded: 0,
                left: UNKNOWN_LEFT,
                uploaded: 0,
                event: crate::tracker::udp::event_code("started"),
                ip: 0,
                key: u32::from_str_radix(
                    &crate::tracker::http::announce_key(peer_id, &info_hash),
                    16,
                )
                .unwrap_or(0),
                num_want: 200,
                port,
            };
            crate::tracker::udp::send_announce_on(&a, ip_mode, device, proxy).await
        } else {
            crate::tracker::http::announce_on_mode(
                url,
                &info_hash,
                peer_id,
                port,
                0,
                0,
                UNKNOWN_LEFT,
                "started",
                device,
                proxy,
                ip_mode,
            )
            .await
        };
        match asked {
            Ok(resp) => {
                if let Some(f) = resp.failure {
                    debug!("[magnet] tracker {} refused: {}", log_host(url), f);
                    continue;
                }
                for p in resp.peers {
                    if crate::tracker::may_dial_discovered(p) && seen.insert(p) {
                        out.push(p);
                    }
                }
            }
            Err(e) => debug!("[magnet] tracker {} failed: {}", log_host(url), e),
        }
        if out.len() >= MAX_PEERS {
            return out;
        }
    }

    if out.len() < MAX_PEERS && may_ask_dht(trackers) {
        dht_peers(info_hash, &mut out, &mut seen, dht).await;
    }
    out
}

/// What a resolution job owes the trackers it announced to: the list of them,
/// and the `stopped` that closes each announce once the job is over -- done,
/// failed, timed out or forgotten.
struct Departure {
    asked: Mutex<Vec<String>>,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    port: u16,
    device: String,
    proxy: String,
    ip_mode: crate::tracker::http::IpMode,
}

impl Departure {
    /// The longest the end of a job waits for the trackers to take its `stopped`.
    const STOP_WAIT: Duration = Duration::from_secs(5);

    fn new(
        info_hash: [u8; 20],
        peer_id: [u8; 20],
        port: u16,
        device: String,
        proxy: String,
        ip_mode: crate::tracker::http::IpMode,
    ) -> Self {
        Self {
            asked: Mutex::new(Vec::new()),
            info_hash,
            peer_id,
            port,
            device,
            proxy,
            ip_mode,
        }
    }

    /// Records that `url` is about to be announced to; false if it already was.
    fn note(&self, url: &str) -> bool {
        let Ok(mut asked) = self.asked.lock() else {
            return false;
        };
        if asked.iter().any(|u| u == url) {
            return false;
        }
        asked.push(url.to_string());
        true
    }

    fn take(&self) -> Vec<String> {
        self.asked
            .lock()
            .map(|mut a| std::mem::take(&mut *a))
            .unwrap_or_default()
    }

    /// `stopped` to every tracker announced to, once, at most `STOP_WAIT`.
    async fn finish(&self) {
        let urls = self.take();
        let _ = tokio::time::timeout(Self::STOP_WAIT, self.stop_all(urls)).await;
    }

    async fn stop_all(&self, urls: Vec<String>) {
        futures::future::join_all(urls.iter().map(|u| self.stop(u))).await;
    }

    /// The `started` of `discover`, closed: same peer, same `left`.
    async fn stop(&self, url: &str) {
        let res = if crate::tracker::udp::is_udp(url) {
            let a = crate::tracker::udp::UdpAnnounce {
                tracker: url.to_string(),
                info_hash: self.info_hash,
                peer_id: self.peer_id,
                downloaded: 0,
                left: UNKNOWN_LEFT,
                uploaded: 0,
                event: crate::tracker::udp::event_code("stopped"),
                ip: 0,
                key: u32::from_str_radix(
                    &crate::tracker::http::announce_key(&self.peer_id, &self.info_hash),
                    16,
                )
                .unwrap_or(0),
                num_want: 0,
                port: self.port,
            };
            crate::tracker::udp::send_announce_on(&a, self.ip_mode, &self.device, &self.proxy).await
        } else {
            crate::tracker::http::announce_on_mode(
                url,
                &self.info_hash,
                &self.peer_id,
                self.port,
                0,
                0,
                UNKNOWN_LEFT,
                "stopped",
                &self.device,
                &self.proxy,
                self.ip_mode,
            )
            .await
        };
        if let Err(e) = res {
            debug!("[magnet] tracker {} stopped failed: {}", log_host(url), e);
        }
    }
}

/// A job that ends without `finish` (forgotten, replaced, cut by the job
/// ceiling) still tells its trackers `stopped`, from a task of its own.
impl Drop for Departure {
    fn drop(&mut self) {
        let urls = self.take();
        if urls.is_empty() {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let gone = Departure::new(
            self.info_hash,
            self.peer_id,
            self.port,
            std::mem::take(&mut self.device),
            std::mem::take(&mut self.proxy),
            self.ip_mode,
        );
        rt.spawn(async move {
            let _ = tokio::time::timeout(Departure::STOP_WAIT, gone.stop_all(urls)).await;
        });
    }
}

/// Whether a magnet's info hash may be looked up in the DHT. Not when one of
/// its trackers carries a key: that is a private tracker's link, and BEP 27
/// keeps such a torrent off the DHT. The `private` flag that says so is in the
/// info dict, which is what we do not have yet.
fn may_ask_dht(trackers: &[String]) -> bool {
    !trackers.iter().any(|t| crate::tracker::carries_key(t))
}

/// Ask the DHT for peers, bounded by the discovery budget.
async fn dht_peers(
    info_hash: [u8; 20],
    out: &mut Vec<SocketAddr>,
    seen: &mut std::collections::HashSet<SocketAddr>,
    dht: Option<librqbit_dht::Dht>,
) {
    let Some(dht) = dht else { return };
    let mut stream = dht.get_peers(Id20::new(info_hash), None);
    let deadline = tokio::time::sleep(DISCOVERY_BUDGET);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            next = stream.next() => match next {
                Some(addr) => {
                    if crate::tracker::may_dial_discovered(addr) && seen.insert(addr) {
                        out.push(addr);
                        if out.len() >= MAX_PEERS { break; }
                    }
                }
                None => break,
            },
        }
    }
}

/// The tracker's host, for a log line: the URL itself carries the passkey.
fn log_host(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "<tracker>".into())
}

/// Hex for arbitrary byte slices (the torrent one is fixed at 20 bytes).
pub fn hex(bytes: &[u8]) -> String {
    crate::torrent::hex_encode_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// EngineConfig has no Default; every field carries a serde default, so an
    /// empty document is the configuration a fresh install runs with.
    fn test_config() -> crate::config::EngineConfig {
        toml::from_str("").expect("every EngineConfig field has a serde default")
    }

    /// A magnet follows the engine's family policy: with IPv6 off its announces
    /// are v4 only, like every other announce of the engine.
    #[test]
    fn a_magnet_announces_v4_only_while_ipv6_is_off() {
        use crate::tracker::http::IpMode;
        assert!(!test_config().enable_ipv6, "the default engine is v4 only");
        assert_eq!(announce_ip_mode(test_config().enable_ipv6), IpMode::V4);
        assert_eq!(announce_ip_mode(true), IpMode::Auto);
    }

    /// A magnet naming a tracker with a key stays off the DHT, whatever the
    /// scheme and whatever other trackers it lists; a public magnet does not.
    #[test]
    fn a_magnet_with_a_private_tracker_is_not_looked_up_in_the_dht() {
        let public = "udp://tracker.example:1337/announce".to_string();
        assert!(may_ask_dht(&[]));
        assert!(may_ask_dht(std::slice::from_ref(&public)));
        for private in [
            "https://tracker.example/0123456789abcdef0123/announce",
            "http://tracker.example/announce.php?passkey=0123456789abcdef0123",
            "udp://tracker.example:1337/0123456789abcdef0123/announce",
        ] {
            assert!(
                !may_ask_dht(&[public.clone(), private.to_string()]),
                "{private}"
            );
        }
    }

    fn ih(n: u8) -> [u8; 20] {
        [n; 20]
    }

    fn jobs_with(state: JobState, age: Duration) -> Arc<MagnetJobs> {
        let jobs = Arc::new(MagnetJobs::default());
        jobs.map.lock().unwrap().insert(
            ih(1),
            Job {
                state,
                started: Instant::now() - age,
                id: 0,
                task: None,
            },
        );
        jobs
    }

    #[test]
    fn hex_pads_every_byte_to_two_digits() {
        assert_eq!(hex(&[0x00, 0x0f, 0xff]), "000fff");
        assert_eq!(hex(&[]), "");
        assert_eq!(hex(&ih(0xab)).len(), 40, "a 20-byte hash is 40 hex digits");
    }

    #[test]
    fn an_unknown_hash_has_no_state() {
        let jobs = Arc::new(MagnetJobs::default());
        assert!(jobs.state_of(&ih(9)).is_none());
    }

    #[test]
    fn a_live_job_reports_resolving() {
        let jobs = jobs_with(JobState::Resolving, Duration::from_secs(1));
        assert!(matches!(jobs.state_of(&ih(1)), Some(JobState::Resolving)));
    }

    /// A job that blew its ceiling must report failed rather than resolve
    /// forever: `Resolving` is what the UI spins on, and nothing else would
    /// ever stop it.
    #[test]
    fn a_job_past_its_ceiling_reports_failed_not_resolving() {
        let jobs = jobs_with(JobState::Resolving, JOB_TIMEOUT + Duration::from_secs(1));
        match jobs.state_of(&ih(1)) {
            Some(JobState::Failed(msg)) => assert!(msg.contains("timed out"), "{msg}"),
            other => panic!("expected a timeout failure, got {other:?}"),
        }
    }

    /// The ceiling applies to `Resolving` only. A dict that took longer than
    /// the ceiling to arrive is still a dict, and reporting it as a timeout
    /// would throw away work that succeeded.
    #[test]
    fn a_finished_job_is_not_retroactively_timed_out() {
        let jobs = jobs_with(JobState::Done(vec![1, 2, 3]), JOB_TIMEOUT * 2);
        match jobs.state_of(&ih(1)) {
            Some(JobState::Done(d)) => assert_eq!(d, vec![1, 2, 3]),
            other => panic!("expected the resolved dict, got {other:?}"),
        }
    }

    #[test]
    fn forgetting_a_job_releases_its_dict() {
        let jobs = jobs_with(JobState::Done(vec![0u8; 64]), Duration::from_secs(0));
        assert!(jobs.state_of(&ih(1)).is_some());
        jobs.forget(&ih(1));
        assert!(
            jobs.state_of(&ih(1)).is_none(),
            "a collected job stops occupying memory"
        );
    }

    #[test]
    fn forgetting_a_job_that_never_existed_is_not_an_error() {
        let jobs = Arc::new(MagnetJobs::default());
        jobs.forget(&ih(7));
    }

    /// The id outlives a failed attempt, is handed over only once the dict is
    /// in (and only once), and goes with the request.
    #[tokio::test]
    async fn a_magnets_peer_id_lasts_until_its_torrent_takes_it() {
        let jobs = Arc::new(MagnetJobs::default());
        let begin = || {
            assert!(jobs.start(ih(4), vec![], vec![], &test_config(), None, None));
            let id = jobs.map.lock().unwrap()[&ih(4)].id;
            (id, jobs.identities()[&ih(4)].tail)
        };
        let (id, first) = begin();
        assert_eq!(jobs.take_resolved_tail(&ih(4)), None, "still resolving");
        jobs.set_state(ih(4), id, JobState::Failed("no peers found".into()));
        assert_eq!(jobs.take_resolved_tail(&ih(4)), None, "it failed");
        jobs.forget(&ih(4));

        let (id, second) = begin();
        assert_eq!(second, first, "the next attempt is the same peer");
        jobs.set_state(ih(4), id, JobState::Done(vec![1]));
        jobs.forget(&ih(4));
        assert_eq!(jobs.take_resolved_tail(&ih(4)), Some(first));
        assert_eq!(jobs.take_resolved_tail(&ih(4)), None, "taken once");

        let (_, third) = begin();
        assert_ne!(third, first, "a new request is a new peer");
        jobs.discard(&ih(4));
        assert!(jobs.state_of(&ih(4)).is_none());
        assert!(jobs.identities().is_empty(), "nothing is left of it");
    }

    /// `set_state` addresses a job by hash; with no such job there is nothing
    /// to write, and inventing one would resurrect a resolution the caller
    /// already collected.
    #[test]
    fn setting_the_state_of_a_forgotten_job_does_not_recreate_it() {
        let jobs = jobs_with(JobState::Resolving, Duration::from_secs(0));
        jobs.forget(&ih(1));
        jobs.set_state(ih(1), 0, JobState::Done(vec![9]));
        assert!(jobs.state_of(&ih(1)).is_none());
    }

    /// A task whose job was replaced must not write over the new one.
    #[test]
    fn a_superseded_task_cannot_write_to_the_new_job() {
        let jobs = jobs_with(JobState::Resolving, Duration::from_secs(0));
        jobs.set_state(ih(1), 7, JobState::Failed("stale".into()));
        assert!(matches!(jobs.state_of(&ih(1)), Some(JobState::Resolving)));
    }

    /// Forgetting a job stops its task, so nothing keeps dialling for it.
    #[tokio::test]
    async fn forgetting_a_job_stops_its_task() {
        let jobs = Arc::new(MagnetJobs::default());
        let peer = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = peer.local_addr().unwrap();
        assert!(jobs.start(ih(3), vec![], vec![addr], &test_config(), None, None));
        let task = jobs.map.lock().unwrap()[&ih(3)]
            .task
            .clone()
            .expect("the job holds its task");
        jobs.forget(&ih(3));
        for _ in 0..100 {
            if task.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(task.is_finished(), "the forgotten task is still running");
    }

    /// Two engines in one process share no job map, but within ONE engine a
    /// second start on a live hash must not displace the first.
    #[test]
    fn a_second_start_on_a_live_job_is_refused() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _g = rt.enter();
        let jobs = jobs_with(JobState::Resolving, Duration::from_secs(1));
        let cfg = test_config();
        assert!(
            !jobs.start(ih(1), vec![], vec![], &cfg, None, None),
            "a resolution already in flight is not restarted"
        );
        assert!(matches!(jobs.state_of(&ih(1)), Some(JobState::Resolving)));
    }

    /// A finished-but-uncollected job also refuses a restart: its dict is
    /// still owed to whoever asked for it.
    #[test]
    fn a_finished_uncollected_job_is_not_restarted() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _g = rt.enter();
        let jobs = jobs_with(JobState::Done(vec![4]), JOB_TIMEOUT * 2);
        let cfg = test_config();
        assert!(!jobs.start(ih(1), vec![], vec![], &cfg, None, None));
    }

    /// Resolving always goes out on a binding: without one we would dial the
    /// swarm over the default route and show our real address. That is a
    /// reported failure, never a silent fallback.
    #[test]
    fn with_no_binding_the_job_fails_rather_than_dialling_in_the_clear() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _g = rt.enter();
        let jobs = Arc::new(MagnetJobs::default());
        let cfg = test_config();
        if !cfg.resolved_bindings().is_empty() {
            return; // a default config that has a binding cannot exercise this
        }
        assert!(
            jobs.start(ih(2), vec![], vec![], &cfg, None, None),
            "the job was accepted"
        );
        match jobs.state_of(&ih(2)) {
            Some(JobState::Failed(msg)) => {
                assert!(
                    msg.contains("binding"),
                    "the reason names the binding: {msg}"
                )
            }
            other => panic!("expected a binding failure, got {other:?}"),
        }
    }

    /// A tracker that answers every announce with a refusal and notes it was
    /// asked: (its port, whether anything connected).
    async fn tracker() -> (u16, Arc<std::sync::atomic::AtomicBool>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = asked.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut c, _)) = l.accept().await else {
                    return;
                };
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let _ = c.read(&mut buf).await;
                let body = "d14:failure reason4:nopee";
                let _ = c.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
            }
        });
        (port, asked)
    }

    /// A tracker that answers every announce with a refusal and records the
    /// `event` of each.
    async fn recording_tracker() -> (u16, Arc<Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let events = Arc::new(Mutex::new(Vec::new()));
        let log = events.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut c, _)) = l.accept().await else {
                    return;
                };
                let mut buf = [0u8; 4096];
                let n = c.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                let event = head
                    .split(['?', '&', ' '])
                    .find_map(|p| p.strip_prefix("event="))
                    .unwrap_or("none")
                    .to_string();
                log.lock().unwrap().push(event);
                let body = "d14:failure reason4:nopee";
                let _ = c.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
            }
        });
        (port, events)
    }

    /// A magnet that keeps looking for peers asks each of its trackers once:
    /// an announce is a `started` the tracker counts, and a tracker watches
    /// how often it gets them. Forgotten, the job says `stopped` to the
    /// trackers it announced to, so none is left holding a phantom leecher.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_magnet_announces_started_once_per_tracker_and_stopped_when_it_ends() {
        let (port, events) = recording_tracker().await;
        let trackers = vec![format!("http://127.0.0.1:{port}/announce")];
        let jobs = Arc::new(MagnetJobs::default());
        // The tracker is on loopback: `tracker_refuse_internal` (on by
        // default) is off for this one.
        let cfg: crate::config::EngineConfig =
            toml::from_str("tracker_refuse_internal = false").expect("config");
        assert!(jobs.start(ih(8), trackers, vec![], &cfg, None, None));
        // Several rounds: each would ask the trackers again, DISCOVERY_EVERY
        // being a fraction of a second under test.
        tokio::time::sleep(Duration::from_secs(8)).await;
        jobs.forget(&ih(8));
        for _ in 0..50 {
            if events.lock().unwrap().iter().any(|e| e == "stopped") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let seen = events.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec!["started".to_string(), "stopped".to_string()],
            "what the tracker was told"
        );
    }

    /// `announce_cleartext_passkey = "refuse"`: a plain http:// `tr=` that
    /// carries a key is not contacted; the other trackers of the magnet still
    /// are. Left at its default the same tracker is contacted as before.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refuse_keeps_a_magnet_from_announcing_to_a_plain_http_tracker_with_a_key() {
        for (mode, keyed_is_contacted) in [("", true), ("refuse", false)] {
            let (keyed_port, keyed) = tracker().await;
            let (plain_port, plain) = tracker().await;
            let trackers = vec![
                format!("http://127.0.0.1:{keyed_port}/announce?passkey=0123456789abcdef0123"),
                format!("http://127.0.0.1:{plain_port}/announce"),
            ];
            let cfg: crate::config::EngineConfig = toml::from_str(&format!(
                "announce_cleartext_passkey = \"{mode}\"\ntracker_refuse_internal = false"
            ))
            .expect("config");
            assert!(
                !cfg.resolved_bindings().is_empty(),
                "the job needs a binding to run"
            );
            let jobs = Arc::new(MagnetJobs::default());
            assert!(jobs.start(ih(7), trackers, vec![], &cfg, None, None));
            let seen =
                |f: &std::sync::atomic::AtomicBool| f.load(std::sync::atomic::Ordering::SeqCst);
            for _ in 0..50 {
                if seen(&plain) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert!(
                seen(&plain),
                "mode {mode:?}: a tracker without a key is announced to"
            );
            assert_eq!(
                seen(&keyed),
                keyed_is_contacted,
                "mode {mode:?}: the keyed http:// tracker"
            );
            jobs.forget(&ih(7));
        }
    }

    /// What a fake peer sees as the opening of each connection a magnet
    /// resolution makes to it: true = a plaintext BitTorrent handshake.
    async fn magnet_openings(mode: &str) -> Vec<bool> {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = tcp.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = tcp.accept().await else {
                    return;
                };
                let log = log.clone();
                tokio::spawn(async move {
                    use tokio::io::AsyncReadExt;
                    let mut buf = [0u8; 20];
                    let n = tokio::time::timeout(Duration::from_secs(2), s.read(&mut buf)).await;
                    log.lock()
                        .unwrap()
                        .push(matches!(n, Ok(Ok(20))) && buf == *b"\x13BitTorrent protocol");
                });
            }
        });
        let root =
            std::env::temp_dir().join(format!("typhon-magnet-enc-{mode}-{}", std::process::id()));
        let (data, resume) = (root.join("data"), root.join("resume"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&resume).unwrap();
        let mgr = Arc::new(crate::torrent::TorrentManager::new(
            data.to_string_lossy().into_owned(),
            resume.to_string_lossy().into_owned(),
            Arc::new(crate::disk::DiskManager::new(16)),
        ));
        mgr.policy().set_encryption(mode);
        assert!(mgr
            .magnet()
            .start(ih(9), vec![], vec![peer], &test_config(), None, None));
        // The first round dials at once; the fake peer drops every connection
        // after reading it, so the legs follow one another quickly.
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if seen.lock().unwrap().len() >= 2 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let v = seen.lock().unwrap().clone();
        let _ = std::fs::remove_dir_all(&root);
        v
    }

    /// A magnet resolution follows the engine's `peer_encryption`: under
    /// `require` the BEP 9 fetch never opens in the clear.
    #[tokio::test]
    async fn magnet_metadata_fetch_never_dials_plaintext_under_require() {
        let seen = magnet_openings("require").await;
        assert!(!seen.is_empty(), "the fetch dialled the peer");
        assert!(
            !seen.contains(&true),
            "a plaintext handshake went out: {seen:?}"
        );
    }

    /// Control: the default mode still opens in the clear first.
    #[tokio::test]
    async fn magnet_metadata_fetch_dials_plaintext_under_allow() {
        let seen = magnet_openings("allow").await;
        assert_eq!(seen.first(), Some(&true), "{seen:?}");
    }

    /// The budget exists so a resolution cannot sit forever; a ceiling below
    /// the discovery budget would cut discovery off before it ever reported.
    #[test]
    fn the_job_ceiling_is_wider_than_the_discovery_budget() {
        assert!(JOB_TIMEOUT > DISCOVERY_BUDGET);
        const { assert!(MAX_PEERS > 0) };
    }
}

#[cfg(test)]
mod i2p_boundary_tests {
    #[test]
    fn i2p_magnets_are_rejected_before_starting_any_discovery() {
        let jobs = std::sync::Arc::new(super::MagnetJobs::default());
        let config =
            serde_json::from_value(serde_json::json!({"i2p_sam": "127.0.0.1:7656"})).unwrap();
        assert!(jobs.start([9; 20], vec![], vec![], &config, None, None));
        assert!(matches!(
            jobs.state_of(&[9; 20]),
            Some(super::JobState::Failed(_))
        ));
    }
}

#[cfg(test)]
mod standard_compat_tests {
    #[tokio::test]
    async fn standard_magnets_skip_unusable_trackers_without_immediate_refusal() {
        let jobs = std::sync::Arc::new(super::MagnetJobs::default());
        let config = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(jobs.start(
            [31; 20],
            vec![
                "not a URL".into(),
                "http://private.i2p/announce".into(),
                "http://127.0.0.1:9/announce".into()
            ],
            vec![],
            &config,
            None,
            None
        ));
        assert!(matches!(
            jobs.state_of(&[31; 20]),
            Some(super::JobState::Resolving)
        ));
    }
}
