//! Wiring the announcer to an engine.
//!
//! The scheduler decides *when*, the policy decides *what*, the engine's
//! tracker module puts it on the wire. This is the part that knows all three.

use std::sync::Arc;
use std::time::Duration;

use typhon_engine::torrent::meta::{TorrentStatus, ANNOUNCE_EVENT_NONE, ANNOUNCE_EVENT_STOPPED};
use typhon_engine::torrent::TorrentManager;

use super::book;
use super::breaker::{url_key, Breaker};
use super::cache::{Cache, Entry, Verify};
use super::overrides::override_host;
use super::policy::{self, Policy};
use super::scheduler::{self, Catalogue, Job, Outcome};
use typhon_engine::torrent::meta::{tracker_family_key, LeavingTracker};
use typhon_engine::tracker::http::Family;

/// Which bucket an announce failure belongs in.
///
/// Matched on the REDACTED message, so no passkey can reach the counter. The
/// classes are the ones an operator acts on differently: back off, fix the
/// account, remove the torrent, or look at the network.
fn classify(err: &str) -> &'static str {
    // Only the IPv4 leg is classified when both families failed.
    //
    // `merge_announce` reports "v4: <e4> | v6: <e6>", and on an A-only tracker
    // the v6 leg ALWAYS fails with "Network unreachable" -- classifying the
    // concatenation lets that noise win over the real cause. Measured on the
    // bench: a tracker answering 429 on v4 was filed under `connect`.
    let primary = match err.find(" | v6: ") {
        Some(i) => &err[..i],
        None => err,
    };
    // Not a fault of the tracker or of the network: our own refusal to send a
    // UDP announce around the engine's proxy. Its own class, so the Trackers
    // tab says that instead of filing it under "other".
    if primary == typhon_engine::tracker::udp::UDP_PROXIED_REFUSAL {
        return "udp_proxied";
    }
    let e = primary.to_ascii_lowercase();
    if e.contains("429") || e.contains("too many requests") {
        "rate_limited"
    } else if e.contains("timed out") || e.contains("timeout") {
        "timeout"
    } else if e.contains("passkey") {
        "invalid_passkey"
    } else if e.contains("unregistered")
        || e.contains("not registered")
        || e.contains("introuvable")
    {
        "unknown_torrent"
    } else if e.contains("dns") {
        "dns"
    } else if e.contains("connect") || e.contains("refused") || e.contains("unreachable") {
        "connect"
    } else if e.contains("http ") {
        "http_error"
    } else {
        "other"
    }
}

/// One announce in this many is a self-check.
///
/// Cheap on purpose: the point is a trickle of evidence per tracker per hour,
/// not a measurement campaign. A check costs one `numwant` a tracker would have
/// answered anyway. Counted per engine (`Cache::next_verify_tick`).
const VERIFY_EVERY: u64 = 64;

/// Whether a failed announce still shows the tracker is up, for the breaker.
/// A 429 is the tracker answering, and asking us to slow down.
fn proves_alive(kind: &str) -> bool {
    kind == "rate_limited"
}

/// Whether an HTTP announce that failed got as far as an answer of the server:
/// an error status, or a body that is no announce. On either family. What the
/// request itself met (connect, DNS, timeout) is not one, nor is what kept it
/// from leaving (proxy, interface, I2P router).
fn server_answered(err: &str) -> bool {
    err.split(" | v6: ").any(|leg| {
        let leg = leg.strip_prefix("v4: ").unwrap_or(leg);
        ![
            "http request:",
            "http client:",
            "announce client",
            "announce proxy",
            "bind_interface",
            "I2P SAM disconnected",
        ]
        .iter()
        .any(|p| leg.starts_with(p))
    })
}

/// Whether that answer is a gateway's, saying the server behind it is down:
/// the standard ones, and 520 to 524, which a CDN gives for its origin.
fn server_down(err: &str) -> bool {
    err.split(" | v6: ").any(|leg| {
        let leg = leg.strip_prefix("v4: ").unwrap_or(leg);
        [
            "http 502 ",
            "http 503 ",
            "http 504 ",
            "http 520 ",
            "http 521 ",
            "http 522 ",
            "http 523 ",
            "http 524 ",
        ]
        .iter()
        .any(|p| leg.starts_with(p))
    })
}

/// Whether the breaker lets an announce to this URL go out: neither its
/// endpoint nor the URL itself is set aside.
fn breaker_allows(breaker: &Breaker, endpoint: &str, tracker_url: &str) -> bool {
    let now = std::time::Instant::now();
    breaker.allows(endpoint, now) && breaker.allows(&url_key(tracker_url), now)
}

/// Tell the breaker what an announce to this URL, for the torrent `info_hash`,
/// met. `failed` is the class and the message of a failure.
fn breaker_record(
    breaker: &Breaker,
    endpoint: &str,
    tracker_url: &str,
    info_hash: &str,
    failed: Option<(&str, &str)>,
) {
    let now = std::time::Instant::now();
    match failed {
        Some((kind, e)) if !proves_alive(kind) && !book::is_refusal(e) => {
            // An answer is about the URL asked. Counted against the endpoint,
            // five wrong paths listed by one torrent would pause the tracker
            // for all the others. A UDP tracker has no path.
            if !typhon_engine::tracker::udp::is_udp(tracker_url) && server_answered(e) {
                breaker.record(&url_key(tracker_url), false, now);
                if server_down(e) {
                    breaker.record_down(endpoint, tracker_url, info_hash, now);
                }
            } else {
                breaker.record(endpoint, false, now);
            }
        }
        _ => {
            breaker.record(endpoint, true, now);
            breaker.record(&url_key(tracker_url), true, now);
        }
    }
}

/// How soon to look again at a torrent whose data is being checked.
const CHECKING_RETRY: Duration = Duration::from_secs(60);
/// How many peers a self-check asks for. Small enough that a tracker returning
/// fewer than this proves the list was not truncated.
const VERIFY_NUMWANT: u32 = 50;
/// What a seeding torrent asks for once we know we are not reachable.
///
/// Not the 200 a leecher asks for: an unreachable node has to dial everything
/// itself, and two hundred per torrent across a catalogue is the connection
/// storm that made seeding passive in the first place. Fifty finds the leechers
/// that are themselves reachable, which is most of them.
const UNREACHABLE_SEED_NUMWANT: u32 = 50;

/// How an engine announces.
///
/// The two are not a tuning difference, they are different jobs. A hoard holds
/// a quarter of a million complete torrents and wants to be known cheaply: the
/// first tracker that answers is enough. A race is downloading something now,
/// against other people downloading the same thing, and wants every swarm it
/// belongs to -- so it announces to all of its trackers and dials what they
/// return.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Hoard,
    Race,
}

/// The engine's live torrent list, seen by the scheduler.
struct EngineCatalogue {
    manager: Arc<TorrentManager>,
    sort: Arc<crate::config::LiveAnnounceSort>,
}

impl Catalogue for EngineCatalogue {
    fn hashes(&self) -> Vec<typhon_engine::torrent::meta::InfoHash> {
        self.manager
            .all()
            .iter()
            // A paused torrent is not announced. Telling a tracker we are a
            // peer for something we will not serve earns a connection attempt
            // from every leecher and answers none of them.
            // ... except one that still owes its trackers a departure. It
            // leaves the catalogue again as soon as that announce has gone
            // out, because the runner clears the flag when it sends it.
            .filter(|t| {
                !t.is_paused.load(std::sync::atomic::Ordering::Relaxed)
                    || t.pending_announce_event
                        .load(std::sync::atomic::Ordering::Relaxed)
                        & typhon_engine::torrent::meta::ANNOUNCE_EVENT_STOPPED
                        != 0
            })
            .map(|t| t.info_hash)
            .collect()
    }

    fn host_of(&self, info_hash: &typhon_engine::torrent::meta::InfoHash) -> String {
        let Some(t) = self.manager.get(info_hash) else {
            return String::new();
        };
        let tiers = t.live_trackers.read();
        tiers
            .iter()
            .flatten()
            .next()
            .map(|u| super::cache::host_of(u).to_string())
            .unwrap_or_default()
    }

    fn admission_sort(&self) -> crate::config::AnnounceSort {
        self.sort.get()
    }

    fn rank_key(
        &self,
        info_hash: &typhon_engine::torrent::meta::InfoHash,
        sort: crate::config::AnnounceSort,
    ) -> u64 {
        use crate::config::AnnounceSort;
        let Some(t) = self.manager.get(info_hash) else {
            return 0;
        };
        match sort {
            AnnounceSort::Default => 0,
            AnnounceSort::Size => t.meta.total_size,
            AnnounceSort::Ratio => ratio_key(crate::row::torrent_ratio(&t)),
        }
    }

    fn reopens_in(&self, info_hash: &typhon_engine::torrent::meta::InfoHash) -> Duration {
        let Some(t) = self.manager.get(info_hash) else {
            return Duration::ZERO;
        };
        let book = t.announce_book.lock().unwrap_or_else(|e| e.into_inner());
        book::all_open(&book, typhon_engine::torrent::meta::now_secs())
    }
}

/// A share ratio as a key that sorts the same way: the bits of a float that is
/// not negative grow with it. A ratio is never negative; one that somehow is,
/// or is not a number, ranks with the zeros.
fn ratio_key(ratio: f64) -> u64 {
    if ratio > 0.0 {
        ratio.to_bits()
    } else {
        0
    }
}

/// Tell every tracker that heard `started` that this torrent is leaving.
///
/// For a torrent about to be removed, or a daemon about to stop: neither goes
/// back through the scheduler, so 4.3 sent no `stopped` at all and every
/// tracker kept listing us as a peer until its own timeout, sending leechers
/// to a client that no longer had the torrent. Same request as a periodic
/// announce -- passkey, IP family, interface, tracker id -- with the session's
/// counters, once per tracker, never retried (as every client does). Returns
/// how many trackers acknowledged it.
///
/// A tracker the engine's breaker has set aside, or that asked us to wait
/// (`Retry-After`, `retry in`) and has not yet let that time pass, is not
/// sent a `stopped`: it would time our entry out by itself, and a mass removal
/// must not be a burst to a host that is down or asked for quiet. At most
/// `DEPARTURES_PER_TRACKER` are in flight to one tracker at a time, and every
/// wait here is inside the caller's budget, so a stop is never held up past it.
pub async fn depart(
    torrent: Arc<typhon_engine::torrent::meta::TorrentState>,
    policy: Arc<Policy>,
    port: u16,
    breaker: &Breaker,
) -> usize {
    // Every family slot that heard `started`: each one is a peer the tracker
    // lists, and each is told it is leaving.
    let mut owed: Vec<LeavingTracker> = {
        let book = torrent
            .announce_book
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut owed = Vec::new();
        for url in torrent.live_trackers.read().iter().flatten() {
            for family in [Family::V4, Family::V6] {
                let key = tracker_family_key(url, family);
                if let Some(slot) = book
                    .iter()
                    .find(|s| s.key == key && s.started && !s.disabled)
                {
                    let id = slot.tracker_id.as_deref().map(String::from);
                    owed.push((url.clone(), family, id));
                }
            }
        }
        owed
    };
    // Trackers an edit of the list dropped while they held our session.
    owed.extend(torrent.take_leaving());
    {
        // Asked to wait: a floor nothing crosses, owed event or not.
        let now = typhon_engine::torrent::meta::now_secs();
        let book = torrent
            .announce_book
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        owed.retain(|(url, family, _)| {
            let key = tracker_family_key(url, *family);
            !book.iter().any(|s| s.key == key && now < s.hint_until)
        });
    }
    let pid = torrent_peer_id(&torrent, &policy);
    let acknowledged = send_stopped(&torrent, &policy, &pid, port, breaker, owed).await;
    let mut book = torrent
        .announce_book
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for slot in book.iter_mut() {
        slot.started = false;
        slot.stopped_owed = false;
        slot.completed_owed = false;
        slot.tracker_id = None;
    }
    acknowledged
}

/// The peer id this torrent announces as: its own (`peer_id_or`) under the
/// engine's fingerprint.
pub(crate) fn torrent_peer_id(
    torrent: &typhon_engine::torrent::meta::TorrentState,
    policy: &Policy,
) -> String {
    let engine = policy::announced_peer_id(policy, &[]);
    String::from_utf8_lossy(&torrent.peer_id_or(engine)).into_owned()
}

/// One `stopped` to each of these trackers, once, with the session's counters,
/// as `peer_id`: the id these sessions were opened with. The families of one
/// tracker go out together, in one turn on it: one after the other, a dead
/// IPv6 route would add its timeout to a budget a shutdown shares between every
/// torrent. Returns how many trackers answered, over either family.
async fn send_stopped(
    torrent: &typhon_engine::torrent::meta::TorrentState,
    policy: &Policy,
    peer_id: &str,
    port: u16,
    breaker: &Breaker,
    owed: Vec<LeavingTracker>,
) -> usize {
    let ih = typhon_engine::torrent::hex_encode(&torrent.info_hash);
    let uploaded = torrent.session_uploaded() as i64;
    let downloaded = torrent.session_downloaded() as i64;
    let left = torrent.bytes_left() as i64;
    let mut trackers: Vec<(String, Vec<DueFamily>)> = Vec::new();
    for (url, family, tracker_id) in owed {
        let due = (family, "stopped", tracker_id);
        match trackers.last_mut() {
            Some((last, families)) if *last == url => families.push(due),
            _ => trackers.push((url, vec![due])),
        }
    }
    let mut acknowledged = 0;
    for (url, families) in trackers {
        if policy.skip_udp && typhon_engine::tracker::udp::is_udp(&url) {
            continue;
        }
        let requests: Vec<policy::Request> = families
            .iter()
            .filter_map(|(family, event, tracker_id)| {
                policy::prepare_as(
                    policy,
                    peer_id,
                    &url,
                    &ih,
                    port,
                    uploaded,
                    downloaded,
                    left,
                    event,
                    None,
                    tracker_id.as_deref(),
                    *family,
                )
            })
            .collect();
        let Some(first) = requests.first() else {
            continue;
        };
        let endpoint = super::breaker::endpoint(&url);
        // Waits for its turn on this tracker, then looks at the breaker: what
        // the departures ahead of this one learnt about the host counts.
        let _turn = TrackerTurn::take(&endpoint).await;
        if !breaker_allows(breaker, &endpoint, &url) {
            continue;
        }
        let answers = futures::future::join_all(requests.iter().map(send_request)).await;
        match merge_family_answers(answers) {
            Ok(_) => {
                breaker_record(breaker, &endpoint, &url, &ih, None);
                acknowledged += 1;
            }
            Err(e) => {
                let e = scrub_url_secrets(&e, &first.url);
                let kind = classify(&redact(e.split(" | v6: ").next().unwrap_or(&e)));
                breaker_record(breaker, &endpoint, &url, &ih, Some((kind, e.as_str())));
            }
        }
    }
    acknowledged
}

/// How many `stopped` announces may be in flight to one tracker at once, all
/// the torrents leaving together.
const DEPARTURES_PER_TRACKER: usize = 8;

type Gates = std::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Semaphore>>>;

fn tracker_gates() -> &'static Gates {
    static GATES: std::sync::OnceLock<Gates> = std::sync::OnceLock::new();
    GATES.get_or_init(Default::default)
}

/// A place among the departures to one tracker, given back (and the gate
/// forgotten once nobody uses it) on drop, a cancelled budget included.
struct TrackerTurn {
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
    gate: Option<(String, Arc<tokio::sync::Semaphore>)>,
}

impl TrackerTurn {
    async fn take(endpoint: &str) -> Self {
        // No host: nothing to count it under.
        if endpoint.is_empty() {
            return Self {
                permit: None,
                gate: None,
            };
        }
        let gate = tracker_gates()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(endpoint.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(DEPARTURES_PER_TRACKER)))
            .clone();
        // Built before the wait, so a cancelled wait still cleans up.
        let mut turn = Self {
            permit: None,
            gate: Some((endpoint.to_string(), gate.clone())),
        };
        turn.permit = gate.acquire_owned().await.ok();
        turn
    }
}

impl Drop for TrackerTurn {
    fn drop(&mut self) {
        self.permit = None;
        if let Some((endpoint, gate)) = self.gate.take() {
            let mut gates = tracker_gates().lock().unwrap_or_else(|e| e.into_inner());
            // The map's own handle and ours: nobody else waits or sends.
            if Arc::strong_count(&gate) == 2 {
                gates.remove(&endpoint);
            }
        }
    }
}

/// Start announcing this engine's torrents. Returns immediately; the scheduler
/// and its workers outlive the call.
/// Returns the handle the API uses to jump the queue for one torrent.
///
/// The scheduler owns its heap and never shares it; a bump is a message like
/// any other, which is why this is a channel and not a lock.
pub fn start(
    manager: Arc<TorrentManager>,
    policy: super::PolicyHandle,
    port: u16,
    mode: Mode,
    cache: Arc<Cache>,
    admission: Arc<scheduler::Admission>,
    sort: Arc<crate::config::LiveAnnounceSort>,
) -> tokio::sync::mpsc::Sender<scheduler::BumpReq> {
    let catalogue = Arc::new(EngineCatalogue {
        manager: manager.clone(),
        sort,
    });
    let hook_manager = manager.clone();
    // One breaker for the engine, not one per torrent: an outage belongs to the
    // host, and every torrent listing it has to learn from the same evidence.
    // The cache's own, so a departure reads the same evidence (`depart`).
    let breaker = cache.breaker().clone();
    // Swarm counts for what has not been announced yet: same policy, same
    // breaker, never the announce cache (`scrape`).
    super::scrape::spawn(
        manager.clone(),
        policy.clone(),
        cache.clone(),
        breaker.clone(),
    );

    let announce = Arc::new(move |job: Job| {
        let manager = manager.clone();
        // Read per job, not captured once: this is the whole reason an override
        // added while the daemon runs reaches the next announce.
        let policy = policy
            .read()
            .map(|p| p.clone())
            .unwrap_or_else(|e| e.into_inner().clone());
        let breaker = breaker.clone();
        let cache = cache.clone();
        async move { announce_one(&manager, &policy, &breaker, &cache, port, mode, job).await }
    });

    // Small on purpose: this carries hand-pressed buttons, not traffic. A full
    // queue means something is looping and must be refused, not buffered.
    let (bump_tx, bump_rx) = tokio::sync::mpsc::channel::<scheduler::BumpReq>(64);
    // An owed event -- `completed`, `stopped`, a resumed torrent's `started`
    // -- goes out now, not at the next scheduled announce, which for a seed
    // is half an hour away. Through the bump queue, and `try_send`: a bulk
    // stop of fifty thousand torrents must not become fifty thousand queued
    // announces; what does not fit goes out with the catalogue refill.
    {
        let tx = bump_tx.clone();
        hook_manager.set_announce_hook(Arc::new(move |ih: [u8; 20]| {
            let _ = tx.try_send(scheduler::BumpReq {
                info_hash: ih,
                reply: None,
                forced: false,
            });
        }));
    }
    // A torrent just added announces now, not when a reconcile finds it. Its
    // own queue, so a bulk add takes no room from the events above; what does
    // not fit joins with the catalogue.
    let (added_tx, added_rx) = tokio::sync::mpsc::channel(64);
    hook_manager.set_added_hook(Arc::new(move |ih: [u8; 20]| {
        let _ = added_tx.try_send(ih);
    }));
    // A new forwarded port (NAT-PMP renewal, gluetun, the API) reaches every
    // tracker now, spread out, not at each torrent's next interval (#116).
    let port_changed = Arc::new(tokio::sync::Notify::new());
    {
        let port_changed = port_changed.clone();
        hook_manager.set_port_change_hook(Arc::new(move || port_changed.notify_one()));
    }
    tokio::spawn(async move {
        scheduler::run(
            catalogue,
            announce,
            bump_rx,
            added_rx,
            port_changed,
            admission,
        )
        .await;
    });
    bump_tx
}

/// The event written in the request. BEP 21: a partial seed says `paused` in
/// its periodic announces, so the tracker does not count it as downloading.
/// `started` and `stopped` still open and close its session, as in libtorrent.
/// UDP has no such event (BEP 15): `udp::event_code` sends none.
fn wire_event(event: &'static str, partial_seed: bool) -> &'static str {
    match event {
        "" if partial_seed => "paused",
        other => other,
    }
}

/// One torrent, every tracker it carries, in tier order.
///
/// Stops at the first tier that answers: that is what a tier is for. Walking
/// all of them would announce the same torrent several times over and count
/// the upload twice on trackers that share a swarm.
/// What a seeding torrent asks a tracker for.
///
/// A complete torrent normally asks for no peers: it is reachable, so leechers
/// open the connection and there is nothing for us to dial. That assumption is
/// the whole of it, and when it is false the torrent uploads *nothing* -- not
/// less, nothing -- because it never learns a single address. Every other
/// client dials out instead.
///
/// The self-check already measures the assumption, per tracker, by asking for a
/// short peer list and looking for our own address in it. Until now nothing
/// read the answer.
///
/// - no answer yet: ask, so the question gets settled on the first announce to
///   a tracker rather than whenever the sampling tick comes round -- which on a
///   small catalogue is an announce interval away, and that is exactly the user
///   this is for.
/// - a conclusive answer that did not find us: we are invisible, so dial.
/// - anything else: the ordinary sampled behaviour.
///
/// `None` is not the last word: a seed the tracker says is wanted, with few
/// peers connected, still asks for a few (`seedreach`).
fn seed_numwant(verify: Option<&Verify>, sampled: bool) -> Option<u32> {
    match verify {
        None => Some(VERIFY_NUMWANT),
        Some(v) if v.conclusive && !v.v4 && !v.v6 => Some(UNREACHABLE_SEED_NUMWANT),
        _ if sampled => Some(VERIFY_NUMWANT),
        _ => None,
    }
}

/// When to announce again after a pass that went through.
///
/// The tracker's interval, for a race as for the hoard: a race comes back
/// sooner only while a tracker still refuses an unregistered torrent (see
/// `book::REGISTRATION_RETRY`). That is what qBittorrent with autobrr and
/// Deluge with libtorrent do -- autobrr stops retrying once the tracker
/// answers OK, and neither re-announces faster than the interval after that.
/// 4.3 meant to announce every 5 s for a minute then every 30 s, but the
/// scheduler turned any wait under a minute into 30 minutes, so what it did
/// was announce once and come back half an hour later.
fn next_announce_in(interval: Duration) -> Duration {
    interval
}

/// The wait when no tracker answered, or one answered without an `interval`.
const DEFAULT_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// How long one tracker asks us to wait: its `interval` (the default when it
/// states none), raised to its `min interval`.
fn tracker_wait(interval: u32, min_interval: u32) -> Duration {
    let stated = match interval {
        0 => DEFAULT_INTERVAL,
        s => Duration::from_secs(u64::from(s)),
    };
    stated.max(Duration::from_secs(u64::from(min_interval)))
}

/// Whether an answer's `complete` and `incomplete` describe the swarm. A
/// tracker that holds an announce back for coming too soon answers with a
/// `warning message`, no peers and both counts at zero: a remark on our pace,
/// not a swarm that emptied. Read as counts, it showed a populated torrent with
/// no seeder and no leecher until the next answer.
fn carries_swarm_counts(resp: &typhon_engine::tracker::http::AnnounceResponse) -> bool {
    let withheld_with_a_remark = resp.warning.is_some()
        && resp.peers.is_empty()
        && resp.complete == 0
        && resp.incomplete == 0;
    // An answer without `complete` nor `incomplete` has not measured an empty
    // swarm either.
    resp.swarm_known && !withheld_with_a_remark
}

/// One family of a tracker to send to now: its event and its `trackerid`.
type DueFamily = (Family, &'static str, Option<String>);

/// Which families of a tracker go out on this pass, each with its own event:
/// the tracker paces, registers and throttles the v4 and v6 halves as two
/// peers.
struct FamilyPlan {
    due: Vec<DueFamily>,
    /// The soonest a family left alone for its own floor is due again.
    waits: Option<Duration>,
    /// A family held by its floor has us (hoard: the tier has us).
    holds_us: bool,
}

/// Plan one tracker. `tier_done` is what the trackers BEFORE this one settled:
/// a family held here must not make a due family of the same tracker skip.
fn plan_families(
    book: &mut Vec<typhon_engine::torrent::meta::TrackerSlot>,
    tracker_url: &str,
    families: &[Family],
    now: i64,
    tier_done: bool,
    silent: bool,
    forced: bool,
) -> FamilyPlan {
    book::forget_other_families(book, tracker_url, families);
    let mut plan = FamilyPlan {
        due: Vec::with_capacity(families.len()),
        waits: None,
        holds_us: false,
    };
    let (mut held, mut retired) = (false, false);
    for &family in families {
        let slot = book::slot_mut_family(book, tracker_url, family);
        match book::step(slot, now, tier_done, silent, forced) {
            book::Step::Send(event) => {
                let id = slot.tracker_id.as_deref().map(String::from);
                plan.due.push((family, event, id));
            }
            book::Step::Skip(why) => {
                held |= why == book::Why::Floor;
                retired |= why == book::Why::Disabled;
                plan.holds_us |= book::holds_us(slot, why, now);
                // Left alone for its own pace: due again at its own time, not
                // one interval of another family or tracker later.
                if why == book::Why::Floor {
                    plan.waits = sooner(plan.waits, book::due_in(slot, now));
                }
            }
        }
    }
    // A departure goes out whatever the other family does; anything else, an
    // owed `completed` included, may have to go with it.
    plan.due.retain(|(family, event, _)| {
        let slot = book::slot_mut_family(book, tracker_url, *family);
        *event == "stopped" || book::goes_alone(slot, held, retired)
    });
    plan
}

/// The shorter of two waits, either of which may be unknown.
fn sooner(a: Option<Duration>, b: Option<Duration>) -> Option<Duration> {
    a.into_iter().chain(b).min()
}

/// File each family's answer on its own slot.
fn record_families(
    book: &mut Vec<typhon_engine::torrent::meta::TrackerSlot>,
    tracker_url: &str,
    requests: &[(Family, &'static str, policy::Request)],
    answers: &[Result<typhon_engine::tracker::http::AnnounceResponse, String>],
    now: i64,
) {
    for ((family, event, _), answer) in requests.iter().zip(answers) {
        let slot = book::slot_mut_family(book, tracker_url, *family);
        book::record(slot, event, answer, now);
    }
}

/// The families of this send that the tracker itself answered no to, each
/// judged on its own answer: one that never got through was told nothing, and
/// a departure asks for nothing.
fn families_refusing(
    tracker_url: &str,
    requests: &[(Family, &'static str, policy::Request)],
    answers: &[Result<typhon_engine::tracker::http::AnnounceResponse, String>],
) -> Vec<u64> {
    requests
        .iter()
        .zip(answers)
        .filter(|((_, event, req), answer)| {
            let Err(e) = answer else { return false };
            let e = scrub_url_secrets(e, &req.url);
            *event != "stopped"
                && (proves_alive(classify(&redact(&e)))
                    || book::is_refusal(&e)
                    || (req.udp.is_none() && server_answered(&e)))
        })
        .map(|((family, _, _), _)| tracker_family_key(tracker_url, *family))
        .collect()
}

/// Whether a family of this tracker that was not in `requests` holds our
/// session, its last announce answered.
fn has_us_over_another_family(
    book: &[typhon_engine::torrent::meta::TrackerSlot],
    tracker_url: &str,
    requests: &[(Family, &'static str, policy::Request)],
) -> bool {
    [Family::V4, Family::V6]
        .into_iter()
        .filter(|family| !requests.iter().any(|(sent, _, _)| sent == family))
        .map(|family| tracker_family_key(tracker_url, family))
        .any(|key| {
            book.iter()
                .any(|s| s.key == key && s.started && !s.disabled && s.last_class == 0)
        })
}

/// One announce request, over the transport its URL names.
async fn send_request(
    req: &policy::Request,
) -> Result<typhon_engine::tracker::http::AnnounceResponse, String> {
    match &req.udp {
        Some(u) => {
            typhon_engine::tracker::udp::send_announce_on(u, req.ip_mode, &req.device, &req.proxy)
                .await
        }
        None => {
            typhon_engine::tracker::http::send_announce_on(
                &req.url,
                &req.user_agent,
                req.ip_mode,
                &req.device,
                &req.proxy,
            )
            .await
        }
    }
}

/// The answers of one tracker's families read as one: the peers of both, and
/// an error only when no family answered. The v4 answer
/// comes first, as `policy::families` lists it.
fn merge_family_answers(
    answers: Vec<Result<typhon_engine::tracker::http::AnnounceResponse, String>>,
) -> Result<typhon_engine::tracker::http::AnnounceResponse, String> {
    let mut answers = answers.into_iter();
    let first = answers
        .next()
        .unwrap_or_else(|| Err("no family to announce over".to_string()));
    match answers.next() {
        Some(second) => typhon_engine::tracker::http::merge_announce(first, second),
        None => first,
    }
}

pub(super) async fn announce_one(
    manager: &Arc<TorrentManager>,
    policy: &Policy,
    breaker: &Breaker,
    cache: &Cache,
    port: u16,
    mode: Mode,
    job: Job,
) -> Outcome {
    let gone = Outcome {
        info_hash: job.info_hash.clone(),
        next_in: Duration::ZERO,
        gone: true,
        throttled: false,
        timed_out: false,
        registration_retry: false,
        hosts: Vec::new(),
    };

    let Some(hash) = typhon_engine::torrent::hex_decode(&job.info_hash).ok() else {
        return gone;
    };
    let Some(torrent) = manager.get(&hash) else {
        cache.forget(&hash);
        return gone;
    };

    use std::sync::atomic::Ordering;
    let status = torrent.status.load(Ordering::Relaxed);
    // Nothing is said while the data is being checked: `left` is not known
    // until the check ends, and every client stays quiet until then. Back in a
    // minute; an event raised meanwhile is still owed and still waiting.
    if status == TorrentStatus::Checking as u8 {
        return Outcome {
            next_in: CHECKING_RETRY,
            gone: false,
            ..gone
        };
    }
    // A torrent whose data is gone cannot serve a single piece. Announcing it
    // hands its address to leechers it will refuse; it leaves the swarm the
    // way a stopped one does, and comes back with `started` once a recheck
    // finds the data.
    // Held at startup (`start_paused`): not a word to any tracker until the
    // gate is released; come back shortly to check.
    if manager.limiter().dials_paused() {
        return Outcome {
            next_in: Duration::from_secs(15),
            gone: false,
            ..gone
        };
    }
    // Same while the forwarded port is not known yet: an announce now would
    // hand the tracker a port nothing will listen on.
    if manager.port_pending() {
        return Outcome {
            next_in: Duration::from_secs(15),
            gone: false,
            ..gone
        };
    }
    // Where the listener is NOW: a rebind (gluetun's rotation, the API) moves
    // it after this runner started with the configured port.
    let port = manager.announced_port(port);
    let silent = torrent.is_paused.load(Ordering::Relaxed) || status == TorrentStatus::Error as u8;

    // BEP 3's counters are the SESSION's: bytes moved since `started`. The
    // lifetime totals are ours and stay ours -- see `begin_announce_session`.
    let uploaded = torrent.session_uploaded() as i64;
    let downloaded = torrent.session_downloaded() as i64;
    // `left` is what we still NEED, from the pieces we hold -- not what this
    // client happened to download. Data already on disk (an inject, a
    // cross-seed, a resumed download) was never downloaded by us and is not
    // needed either; deriving left from the traffic counter announced such a
    // torrent as a 0 %-complete leecher.
    let left = torrent.bytes_left() as i64;

    // The torrent's own id (drawn here at its first announce if its record
    // had none: the `started` of the session this restart opens).
    let pid = torrent_peer_id(&torrent, policy);
    // A tracker an edit of the list dropped while it held our session: the
    // lists below no longer name it, so it is told here, once.
    let leaving = torrent.take_leaving();
    if !leaving.is_empty() {
        send_stopped(&torrent, policy, &pid, port, breaker, leaving).await;
    }

    // The engine's raised events, filed onto the trackers they are owed to.
    // Taken in the same breath: from here on the book is the only record.
    let mut raised = torrent
        .pending_announce_event
        .swap(ANNOUNCE_EVENT_NONE, Ordering::Relaxed);
    if status == TorrentStatus::Error as u8 {
        raised |= ANNOUNCE_EVENT_STOPPED;
    }
    let owes_something = {
        let mut book = torrent
            .announce_book
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        book::file_owed(&mut book, raised, silent);
        book.iter()
            .any(|s| s.stopped_owed || (s.completed_owed && s.started))
    };
    // A paused torrent announces to nobody -- including when a forced
    // re-announce targets it directly -- except to take back a `started` it
    // gave. Reported as `gone`: the catalogue refill puts it back on resume.
    if silent && !owes_something {
        return if status == TorrentStatus::Error as u8 {
            Outcome {
                next_in: Duration::from_secs(30 * 60),
                gone: false,
                ..gone
            }
        } else {
            gone
        };
    }

    // Its missing files are skipped: it seeds, whatever `left` says, and dials
    // no one it would only download from.
    let partial_seed = torrent.is_partial_seed();
    let seeds = left == 0 || partial_seed;
    // Sampled self-check. Only on a torrent that is already seeding: a leecher
    // asks for peers anyway, so its answer says nothing about numwant.
    let verify_this = typhon_engine::i2p::for_proxy(&policy.proxy).is_none()
        && seeds
        && cache.next_verify_tick().is_multiple_of(VERIFY_EVERY);

    // The list actually announced to: the operator can edit it at runtime,
    // and `meta.trackers` is only what the .torrent said when it was added.
    let tiers: Vec<Vec<String>> = torrent.live_trackers.read().clone();

    // The shortest wait any tracker that answered asked for. One pass serves
    // every tracker, and with `announce_tiers` several of them answer: the
    // last to answer must not stretch the visit of one that wants us sooner.
    // A tracker whose `min interval` is longer still waits it out, in
    // `book::step`, when the pass comes back early for another.
    let mut interval: Option<Duration> = None;
    let mut announced_at_all = false;
    // Any tracker answered 429: reported to the scheduler's concurrency control.
    let mut throttled = false;
    let mut timed_out = false;
    // Trackers that answered no on this pass (`book::hold_refused`).
    let mut refused: Vec<u64> = Vec::new();
    // What each request met, by the host it went to: the scheduler regulates
    // per tracker, and the two flags above cannot say which one asked for less.
    let mut results: Vec<scheduler::HostResult> = Vec::new();
    // Hoard: the first tier that has us ends the pass for periodic announces,
    // or only that tier when `announce_tiers` asks for every one (a public
    // torrent by default). Owed events still reach every tracker they are
    // owed to.
    let every_tier = policy.tiers.every_tier(torrent.meta.private);
    // A new port goes to every tracker at once, as before each kept its own
    // pace: only the pace is lifted, `min interval` and `retry in` still hold.
    {
        let told = torrent.announced_port.load(Ordering::Relaxed);
        if told != 0 && told != port {
            let mut book = torrent
                .announce_book
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for slot in book.iter_mut() {
                slot.pace = 0;
                // So is the wait after a failure (`book::hold_refused`).
                if slot.last_class != 0 {
                    slot.not_before = 0;
                }
            }
        }
    }
    let mut tier_done = false;
    // A starved seed asked one tracker for peers this pass (`seedreach`).
    let mut reached_out = false;
    for tier in &tiers {
        if every_tier {
            tier_done = false;
        }
        // A 429 from one URL of this tier: the rest of the tier waits too, for
        // periodic announces. A 429 is an answer -- the tracker exists and asks
        // us to slow down -- and its other names often lead to the same server,
        // which a second request would hit at the very moment it said wait.
        // Any other error still falls through to the next URL (BEP 12). Owed
        // events are not held back: `step` sends them before it looks at this.
        let mut tier_rate_limited = false;
        for tracker_url in tier {
            // Switched off for this engine: not contacted, not counted, not an
            // error. Skipped before the book so it owes and records nothing.
            if policy.skip_udp && typhon_engine::tracker::udp::is_udp(tracker_url) {
                continue;
            }
            let host = override_host(tracker_url);
            // A public torrent that names an internal address as its tracker
            // is worth one line; a private one on a LAN tracker is the setup.
            if !torrent.meta.private
                && !policy.refuse_internal
                && typhon_engine::tracker::names_internal_address(tracker_url)
                && policy::first_internal_note(&job.info_hash)
            {
                tracing::warn!(tracker = %host, info_hash = %job.info_hash, "a public torrent announces to an internal address its metadata writes; set tracker_refuse_internal = true to refuse such trackers");
            }
            let endpoint = super::breaker::endpoint(tracker_url);
            // At most two sends to one tracker in one pass, and the second
            // only ever an event: `completed` then `stopped`, for a download
            // finished and stopped in one breath. Never an event followed by
            // a periodic announce -- that is two requests where one is due --
            // and never the same event again: a family whose `completed`
            // failed still owes it, at a later visit.
            let mut answered: Vec<Family> = Vec::new();
            for pass in 0..2 {
                let now = typhon_engine::torrent::meta::now_secs();
                let due = {
                    let mut book = torrent
                        .announce_book
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let mut plan = plan_families(
                        &mut book,
                        tracker_url,
                        policy::families(policy, tracker_url),
                        now,
                        (tier_done && mode == Mode::Hoard) || tier_rate_limited,
                        silent,
                        job.forced,
                    );
                    if mode == Mode::Hoard && plan.holds_us {
                        tier_done = true;
                    }
                    if pass == 0 {
                        interval = sooner(interval, plan.waits);
                    } else {
                        plan.due.retain(|(family, ev, _)| {
                            *ev == "stopped" && answered.contains(family)
                        });
                    }
                    plan.due
                };
                let Some(&(_, event, _)) = due.first() else {
                    break;
                };
                if !breaker_allows(breaker, &endpoint, tracker_url) {
                    let mut book = torrent
                        .announce_book
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    for (family, _, _) in &due {
                        book::record_cut(book::slot_mut_family(&mut book, tracker_url, *family));
                    }
                    break;
                }
                // Per tracker, not per torrent: we can be visible to one and
                // not to another -- an IPv6-only tracker on a v4-only host, say.
                // A reachable seed the tracker says is wanted, and that nobody
                // dialled, reaches out -- once a pass, however many trackers a
                // race announces to, and within the engine's budget.
                let numwant_this = if seeds && event != "stopped" {
                    seed_numwant(cache.verify_for(&host).as_ref(), verify_this)
                        .or_else(|| {
                            if reached_out {
                                return None;
                            }
                            let n = super::seedreach::numwant(
                                torrent.scrape_leechers.load(Ordering::Relaxed),
                                torrent.peers_connected.load(Ordering::Relaxed),
                                cache.seed_reach(),
                                std::time::Instant::now(),
                            );
                            reached_out = n.is_some();
                            n
                        })
                        // Unasked, `left` above 0 would ask for 200.
                        .or(partial_seed.then_some(0))
                } else {
                    None
                };
                let requests: Option<Vec<(Family, &'static str, policy::Request)>> = due
                    .iter()
                    .map(|(family, family_event, tracker_id)| {
                        policy::prepare_as(
                            policy,
                            &pid,
                            tracker_url,
                            &job.info_hash,
                            port,
                            uploaded,
                            downloaded,
                            left,
                            wire_event(family_event, partial_seed),
                            numwant_this,
                            tracker_id.as_deref(),
                            *family,
                        )
                        .map(|req| (*family, *family_event, req))
                    })
                    .collect();
                let Some(requests) = requests else {
                    if let Some(e) = policy::refusal(policy, tracker_url) {
                        let result: Result<typhon_engine::tracker::http::AnnounceResponse, String> =
                            Err(e.clone());
                        {
                            let mut book = torrent
                                .announce_book
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            for (family, family_event, _) in &due {
                                book::record(
                                    book::slot_mut_family(&mut book, tracker_url, *family),
                                    family_event,
                                    &result,
                                    typhon_engine::torrent::meta::now_secs(),
                                );
                            }
                        }
                        cache.count_failed_message(&host, "refused", &e, &job.info_hash, event);
                        torrent.last_announce_ok.store(false, Ordering::Relaxed);
                        if let Ok(mut g) = torrent.last_announce_error.lock() {
                            *g = e;
                        }
                    }
                    break;
                };
                let sent_at = std::time::Instant::now();
                let answers =
                    futures::future::join_all(requests.iter().map(|(_, _, req)| send_request(req)))
                        .await;
                answered = requests
                    .iter()
                    .zip(&answers)
                    .filter(|(_, answer)| answer.is_ok())
                    .map(|((family, _, _), _)| *family)
                    .collect();
                let other_family_has_us = {
                    let mut book = torrent
                        .announce_book
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    record_families(
                        &mut book,
                        tracker_url,
                        &requests,
                        &answers,
                        typhon_engine::torrent::meta::now_secs(),
                    );
                    has_us_over_another_family(&book, tracker_url, &requests)
                };
                // A 429 on one family is not swallowed by the other's answer:
                // its slot already holds the tracker's wait, and the scheduler
                // hears that this host asked for less.
                let family_throttled = answers.iter().any(
                    |answer| matches!(answer, Err(e) if classify(&redact(e)) == "rate_limited"),
                );
                // `min interval` is a floor, not a suggestion. It exists so a
                // tracker can refuse to be asked again too soon whatever the
                // client thinks -- so it wins over `interval` when the two
                // disagree. Each family waits its own: the pass comes back for
                // the sooner one, and the other's slot holds it until its time.
                let wants = answers
                    .iter()
                    .flatten()
                    .map(|resp| tracker_wait(resp.interval, resp.min_interval))
                    .min();
                let only_departures = requests.iter().all(|(_, ev, _)| *ev == "stopped");
                let req = &requests[0].2;
                let said_no = families_refusing(tracker_url, &requests, &answers);
                let result = merge_family_answers(answers);
                let took = sent_at.elapsed();
                // One family failing while the tracker has us over the other is
                // no error of the torrent nor a failure of the tracker, sent
                // together (`merge_announce`) or, as here, alone.
                if result.is_err() && other_family_has_us {
                    results.push(scheduler::HostResult {
                        host: super::cache::host_of(tracker_url).to_string(),
                        took,
                        throttled: family_throttled,
                        timed_out: false,
                    });
                    throttled |= family_throttled;
                    break;
                }
                match result {
                    Ok(resp) => {
                        results.push(scheduler::HostResult {
                            host: super::cache::host_of(tracker_url).to_string(),
                            took,
                            throttled: family_throttled,
                            timed_out: false,
                        });
                        throttled |= family_throttled;
                        breaker_record(breaker, &endpoint, tracker_url, &job.info_hash, None);
                        cache.count_ok(&host);
                        // UDP (BEP 15) has no `min interval`: None, not 0.
                        cache.record_interval(
                            &host,
                            resp.interval,
                            req.udp.is_none().then_some(resp.min_interval),
                            typhon_engine::torrent::meta::now_secs(),
                        );
                        if let Some(w) = &resp.warning {
                            // Accepted, with a remark. Worth an operator's eye,
                            // not an error: the announce counted.
                            let w = loggable_warning(w, &req.url);
                            tracing::info!(tracker = %host, warning = %w, "tracker warning");
                        }
                        if only_departures {
                            // A departure answers nothing we act on: no peers
                            // to dial, no swarm counts for a torrent that is
                            // leaving, no interval to wait for.
                            continue;
                        }
                        interval = sooner(interval, wants);
                        let shortest = interval.unwrap_or(DEFAULT_INTERVAL);
                        // The swarm counts only exist here. Nothing else in the
                        // process can tell how many seeders a parked torrent has.
                        let counts_the_swarm = carries_swarm_counts(&resp);
                        if counts_the_swarm {
                            cache.record(
                                &hash,
                                Entry {
                                    complete: resp.complete as i64,
                                    incomplete: resp.incomplete as i64,
                                    host: typhon_engine::torrent::meta::intern_host(
                                        super::cache::host_of(tracker_url),
                                    ),
                                    at: std::time::Instant::now(),
                                },
                            );
                        }
                        // Publish the answer onto the torrent itself.
                        //
                        // These atomics are what every reader in the process
                        // consults -- the detail panel, the list rows, the qBit
                        // shim -- and until 4.4.5 nothing ever wrote them. They
                        // were filled by the Go front, which owned the announce
                        // loop; 4.0.0 moved that loop here and recorded the
                        // answer only in `cache`, which no reader consults. The
                        // result was a node reporting 0 seeders, 0 leechers and
                        // "never announced" for all 300k torrents while
                        // announcing normally, with no error anywhere.
                        {
                            if counts_the_swarm {
                                torrent
                                    .scrape_seeders
                                    .store(resp.complete, Ordering::Relaxed);
                                torrent
                                    .scrape_leechers
                                    .store(resp.incomplete, Ordering::Relaxed);
                                torrent.scrape_known.store(true, Ordering::Relaxed);
                            }
                            let now_unix = typhon_engine::torrent::meta::now_secs();
                            torrent.last_announce_at.store(now_unix, Ordering::Relaxed);
                            torrent
                                .next_announce_at
                                .store(now_unix + shortest.as_secs() as i64, Ordering::Relaxed);
                            torrent.last_announce_ok.store(true, Ordering::Relaxed);
                            if let Ok(mut g) = torrent.last_announce_error.lock() {
                                g.clear();
                            }
                            if let Ok(mut g) = torrent.current_tracker.lock() {
                                *g = Some(typhon_engine::torrent::meta::intern_host(&host));
                            }
                        }
                        if verify_this {
                            // Our own listen port is the marker: the tracker
                            // hands back addresses, and only ours carries this
                            // port on this swarm. Family tells us which half
                            // survived.
                            let mut v4 = false;
                            let mut v6 = false;
                            for peer in &resp.peers {
                                if peer.port() == port {
                                    match peer.ip() {
                                        std::net::IpAddr::V4(_) => v4 = true,
                                        std::net::IpAddr::V6(_) => v6 = true,
                                    }
                                }
                            }
                            let swarm = resp.complete as i64 + resp.incomplete as i64;
                            cache.record_verify(
                                &host,
                                Verify {
                                    at: std::time::Instant::now(),
                                    v4,
                                    v6,
                                    // Fewer peers returned than asked for means
                                    // the tracker gave us everything it had.
                                    conclusive: (resp.peers.len() as u32) < VERIFY_NUMWANT,
                                    swarm,
                                },
                            );
                        }
                        announced_at_all = true;
                        // The peers a tracker returns are only worth asking for
                        // if something dials them. The engine's queue is where
                        // the DHT puts its finds too, so they share one dial
                        // budget.
                        for peer in &resp.peers {
                            typhon_engine::tracker::enqueue_tracker_dial(*peer, torrent.clone());
                        }
                        // Hoard: this tier has us (and, unless every tier is
                        // announced, the pass). A race stays in every swarm
                        // it belongs to: a cross-seeded torrent announced only
                        // to its first tracker is absent from the others,
                        // which is where its peers are.
                        if mode == Mode::Hoard {
                            tier_done = true;
                        }
                    }
                    Err(e) => {
                        // A tracker may quote the passkey back in its own
                        // words ("invalid passkey KEY"), or echo the bare path:
                        // no URL for `redact` to find, the key in clear all
                        // the same.
                        let e = scrub_url_secrets(&e, &req.url);
                        // The v4 leg is cut out BEFORE redacting: `redact` runs
                        // from the first `http` to the last `)` of the message,
                        // so on "v4: http 429 .. | v6: .. (http://..)" it ate the
                        // 429 and the error was filed under `connect`.
                        let kind = classify(&redact(e.split(" | v6: ").next().unwrap_or(&e)));
                        // A 429 is an answer, not an outage: the tracker is up
                        // and asking us to slow down, which the scheduler does,
                        // per tracker. Counted as a failure here, five of them
                        // paused the host for ten minutes, and every torrent
                        // due in that time was pushed back half an hour without
                        // a request, a failure or a minute of lateness to show
                        // for it. A private tracker on 2026-09-28: announced one second
                        // in every ten minutes, 1 150 announces in an hour for
                        // 789 000 torrents.
                        // A `failure reason` is an answer too: the tracker is
                        // up and saying no. Counted as an outage, five
                        // "unregistered torrent" in a row -- 35 seconds of a
                        // race's registration retries -- would set the whole
                        // host aside for ten minutes.
                        breaker_record(
                            breaker,
                            &endpoint,
                            tracker_url,
                            &job.info_hash,
                            Some((kind, e.as_str())),
                        );
                        // No family of this send was accepted: each that was
                        // told no waits.
                        refused.extend(said_no);
                        if kind == "rate_limited" {
                            throttled = true;
                            tier_rate_limited = true;
                        }
                        if kind == "timeout" {
                            timed_out = true;
                        }
                        results.push(scheduler::HostResult {
                            host: super::cache::host_of(tracker_url).to_string(),
                            took,
                            throttled: kind == "rate_limited",
                            timed_out: kind == "timeout",
                        });
                        // The tracker's own words go with the count: "other x10"
                        // is not something an operator can act on, the message is.
                        cache.count_failed_message(
                            &host,
                            kind,
                            &redact(&e).to_string(),
                            &job.info_hash,
                            event,
                        );
                        // At warn, not debug: a breaker that says a tracker
                        // "stopped answering" without saying why sends an
                        // operator to look at their network for a bug that is
                        // here. The host, never the URL -- a tracker URL
                        // carries the passkey in its path, and logs get pasted
                        // into issues.
                        tracing::warn!(tracker = %host, event = %event, error = %redact(&e), "announce failed");
                        // Same reason as the success path: the panel's "last
                        // error" column read an atomic nobody wrote, so every
                        // tracker showed "Success" while the log filled with
                        // refusals. Redacted here too.
                        torrent.last_announce_ok.store(false, Ordering::Relaxed);
                        if let Ok(mut g) = torrent.last_announce_error.lock() {
                            *g = redact(&e).to_string();
                        }
                        if let Ok(mut g) = torrent.current_tracker.lock() {
                            *g = Some(typhon_engine::torrent::meta::intern_host(&host));
                        }
                        break;
                    }
                }
                // Only an event can be followed by a second send in one pass.
                if due
                    .iter()
                    .all(|(_, ev, _)| ev.is_empty() || *ev == "started")
                {
                    break;
                }
            }
        }
    }

    if silent {
        // The departures are out (or attempted, once). Nothing else to say
        // until the torrent runs again; the catalogue drops it on refill.
        return if status == TorrentStatus::Error as u8 {
            Outcome {
                next_in: Duration::from_secs(30 * 60),
                gone: false,
                throttled,
                timed_out,
                hosts: results,
                ..gone
            }
        } else {
            Outcome {
                throttled,
                timed_out,
                hosts: results,
                ..gone
            }
        };
    }

    if announced_at_all {
        torrent.announced_port.store(port, Ordering::Relaxed);
        // What a tracker was actually told, recorded only now that one has
        // answered. Derived from the intention instead, every torrent would
        // look compliant the instant a setting was saved -- which is the
        // failure mode where nothing contradicts itself.
        let mut sent = [0u8; 20];
        let n = pid.len().min(20);
        sent[..n].copy_from_slice(&pid.as_bytes()[..n]);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        *torrent.announced_peer_id.write() = Some((sent, now));
    }

    // The sooner of what this pass met and what each tracker that has us still
    // expects: one that refused this pass is due at the time it set before.
    let due_again = {
        let book = torrent
            .announce_book
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        book::earliest_due(&book, typhon_engine::torrent::meta::now_secs())
    };
    let mut next_in = next_announce_in(sooner(interval, due_again).unwrap_or(DEFAULT_INTERVAL));
    // A race the tracker has not registered yet: the .torrent reached us
    // before the tracker finished taking the upload, and it answers
    // "unregistered torrent". Retried every 5 seconds for 6 minutes at most
    // (`book::REGISTRATION_RETRY`, `REGISTRATION_WINDOW`) -- the traffic
    // autobrr's reannounce already sends for every racing qBittorrent (every
    // 7 s, 50 times), so trackers expect it. A refusal that waiting cannot
    // change (passkey, client, account) opens no retry at all. No `min interval` is crossed:
    // a tracker that refuses a torrent has not set one for it. Not on a
    // 429 or a timeout -- those are a tracker asking for less, not more.
    let registration_retry =
        mode == Mode::Race && left > 0 && !announced_at_all && !throttled && !timed_out && {
            let book = torrent
                .announce_book
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let window = if policy.registration_window.is_zero() {
                book::REGISTRATION_WINDOW
            } else {
                policy.registration_window
            };
            book::registration_pending(&book, book::registration_attempts(window))
        };
    if registration_retry {
        next_in = book::REGISTRATION_RETRY;
    } else if !refused.is_empty() {
        let now = typhon_engine::torrent::meta::now_secs();
        let racing = mode == Mode::Race && left > 0;
        let mut book = torrent
            .announce_book
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for slot in book.iter_mut().filter(|s| refused.contains(&s.key)) {
            book::hold_refused(slot, now, racing);
        }
    }
    // Coming back before any tracker will accept us is a wasted wake-up.
    {
        let book = torrent
            .announce_book
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let open = book::earliest_open(&book, typhon_engine::torrent::meta::now_secs());
        if open > next_in {
            next_in = open;
        }
    }

    Outcome {
        info_hash: job.info_hash,
        next_in,
        gone: false,
        throttled,
        timed_out,
        registration_retry,
        hosts: results,
    }
}

/// A tracker's `warning message` as it may be logged: secrets masked, then cut
/// to `MAX_WARNING` characters with control characters escaped. It is the
/// tracker's text, up to the whole 1 MiB body, and it comes with every
/// announce.
fn loggable_warning(warning: &str, url: &str) -> String {
    const MAX_WARNING: usize = 256;
    // Masked before the cut: half a passkey would no longer be recognised.
    let masked = redact(&scrub_url_secrets(warning, url));
    let mut out = String::new();
    for c in masked.chars().take(MAX_WARNING) {
        if c.is_control() {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    if masked.chars().nth(MAX_WARNING).is_some() {
        out.push_str("...");
    }
    out
}

/// An error message with any URL taken out of it.
///
/// reqwest reports "error sending request for url (https://tracker/announce/
/// PASSKEY?...)" -- the reason is worth keeping, the URL is a credential.
fn redact(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    // No `)` in what is left: said once, not looked for again to the end of
    // the message at every URL.
    let mut unwrapped = false;
    while let Some(start) = rest.find("http") {
        out.push_str(&rest[..start]);
        out.push_str("<url>");
        let tail = &rest[start..];
        // The URL runs to the closing parenthesis reqwest wraps it in, or to
        // the first space when it is not wrapped.
        let close = if unwrapped { None } else { tail.find(')') };
        unwrapped = close.is_none();
        let end = close.or_else(|| tail.find(' ')).unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// A message with every secret piece of `url` masked, wherever it is quoted.
///
/// `redact` only finds a URL that starts with `http`. A passkey quoted alone
/// -- in a tracker's failure reason, or in a relative path an error page
/// shows -- slips past it. The pieces are the ones `mask_tracker_url` hides
/// (every path segment but `announce`/`scrape` and their `.php` forms, judged
/// by its rule and not by how much a segment looks like a key) and the query
/// values. Pieces under `MIN` characters are left (`1`, `ab`): replacing them
/// everywhere would mangle the message.
fn scrub_url_secrets(message: &str, url: &str) -> String {
    const MIN: usize = 4;
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = path.split_once('/').map_or("", |(_, p)| p);
    let masked = crate::rss::mask_tracker_url(url);
    let masked_path = masked
        .split_once("://")
        .and_then(|(_, r)| r.split_once('/'))
        .map_or("", |(_, p)| p.split_once('?').map_or(p, |(p, _)| p));
    let hidden = path
        .split('/')
        .zip(masked_path.split('/'))
        .filter(|(_, m)| *m == "***")
        .map(|(seg, _)| seg);
    let values = query
        .split('&')
        .filter_map(|kv| kv.split_once('=').map(|(_, v)| v));
    let pieces: std::collections::HashSet<&str> =
        hidden.chain(values).filter(|p| p.len() >= MIN).collect();
    // Every piece is looked for in the message as it came, then what they
    // cover is masked once. Replaced one after the other, a piece that is part
    // of `<redacted>` matched the markers already written, and the message
    // grew with each.
    let mut spans: Vec<(usize, usize)> = pieces
        .iter()
        .flat_map(|p| message.match_indices(*p).map(|(at, m)| (at, at + m.len())))
        .collect();
    spans.sort_unstable();
    let mut out = String::with_capacity(message.len());
    let mut done = 0;
    let mut spans = spans.into_iter().peekable();
    while let Some((start, mut end)) = spans.next() {
        while let Some((_, e)) = spans.next_if(|&(s, _)| s < end) {
            end = end.max(e);
        }
        out.push_str(&message[done..start]);
        out.push_str("<redacted>");
        done = end;
    }
    out.push_str(&message[done..]);
    out
}

// The crate's hex helpers, under the names the test modules below were
// written with.
#[cfg(test)]
fn hex(h: &[u8; 20]) -> String {
    typhon_engine::torrent::hex_encode(h)
}
#[cfg(test)]
fn parse_hex(s: &str) -> Option<[u8; 20]> {
    typhon_engine::torrent::hex_decode(s).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⭐⭐ A tracker's 429 as it came on 2026-09-28: an answer, so the breaker
    /// must not set the tracker aside however many come -- slowing down is the
    /// scheduler's job. A tracker that does not answer at all still trips it.
    #[test]
    fn a_tracker_asking_to_slow_down_is_not_set_aside() {
        let err = "v4: https://t.example/announce 429 Too Many Requests: Merci de bien vouloir boire un cafe, et ralentir votre spam. | v6: https://t.example/announce 429 Too Many Requests";
        let b = Breaker::default();
        let now = std::time::Instant::now();
        for _ in 0..20 {
            b.record("t.example", proves_alive(classify(err)), now);
        }
        assert!(
            b.allows("t.example", now),
            "twenty 429s are twenty answers, not an outage"
        );
        for _ in 0..20 {
            b.record(
                "dead.example",
                proves_alive(classify("v4: tcp connect error: Connection refused")),
                now,
            );
        }
        assert!(
            !b.allows("dead.example", now),
            "a tracker that does not answer is still spared"
        );
    }

    /// A race that the tracker accepted waits the tracker's interval, like
    /// the hoard: no client trackers accept re-announces faster than that.
    #[test]
    fn an_accepted_race_waits_the_trackers_interval() {
        let tracker = Duration::from_secs(1800);
        assert_eq!(next_announce_in(tracker), tracker);
    }

    /// ⭐ A tracker URL carries the passkey in its path. reqwest puts the
    /// whole URL in its error message, so printing that message verbatim
    /// publishes an account credential into the logs.
    ///
    /// (This test had lost its `#[test]` attribute to a neighbour and had not
    /// run in a long time; it passes, which is the good news.)
    #[test]
    fn an_error_message_never_carries_the_url() {
        let raw = "http request: error sending request for url \
                   (https://tk.tr-a.test/announce/SECRETKEY?info_hash=%AB): timed out";
        let clean = redact(raw);
        assert!(
            !clean.contains("SECRETKEY"),
            "the passkey survived: {clean}"
        );
        assert!(!clean.contains("tk.tr-a.test"));
        assert!(
            clean.contains("timed out"),
            "the reason is what we keep: {clean}"
        );
    }

    #[test]
    fn a_message_without_a_url_is_left_alone() {
        assert_eq!(
            redact("tracker: torrent introuvable"),
            "tracker: torrent introuvable"
        );
    }

    #[test]
    fn a_hash_survives_the_round_trip() {
        let raw = [0xabu8; 20];
        assert_eq!(parse_hex(&hex(&raw)), Some(raw));
        assert_eq!(parse_hex("short"), None);
        assert_eq!(parse_hex(&"zz".repeat(20)), None);
    }
}

#[cfg(test)]
mod numwant_rules {
    use super::{seed_numwant, UNREACHABLE_SEED_NUMWANT, VERIFY_NUMWANT};
    use crate::announce::cache::Verify;

    fn verify(v4: bool, v6: bool, conclusive: bool) -> Verify {
        Verify {
            at: std::time::Instant::now(),
            v4,
            v6,
            conclusive,
            swarm: 10,
        }
    }

    /// A tracker we have never checked gets asked straight away. Waiting for
    /// the sampling tick would leave a small catalogue passive for a whole
    /// announce interval, and a small catalogue is exactly the case where
    /// somebody is comparing us with qBittorrent and finding us slower.
    #[test]
    fn an_unchecked_tracker_is_asked_immediately() {
        assert_eq!(seed_numwant(None, false), Some(VERIFY_NUMWANT));
    }

    /// The point of the change: invisible to the tracker means we dial, the
    /// way every other client does, instead of uploading nothing.
    #[test]
    fn an_invisible_seed_asks_for_peers_to_dial() {
        let v = verify(false, false, true);
        assert_eq!(
            seed_numwant(Some(&v), false),
            Some(UNREACHABLE_SEED_NUMWANT)
        );
    }

    /// And the converse, which is what keeps a reachable node cheap: it asks
    /// for nothing, because leechers open the connection to it.
    #[test]
    fn a_reachable_seed_still_asks_for_nothing() {
        assert_eq!(seed_numwant(Some(&verify(true, true, true)), false), None);
        assert_eq!(seed_numwant(Some(&verify(true, false, true)), false), None);
        assert_eq!(seed_numwant(Some(&verify(false, true, true)), false), None);
    }

    /// An absence from a truncated list is not an absence. The tracker returned
    /// as many peers as we asked for, so it had more to give and ours may be
    /// among them -- treating that as unreachable would make every torrent in a
    /// large swarm start dialling for nothing.
    #[test]
    fn an_inconclusive_answer_is_not_a_verdict() {
        assert_eq!(
            seed_numwant(Some(&verify(false, false, false)), false),
            None
        );
    }

    /// The ordinary self-check still fires on a tracker that sees us.
    #[test]
    fn the_sampled_self_check_survives() {
        assert_eq!(
            seed_numwant(Some(&verify(true, true, true)), true),
            Some(VERIFY_NUMWANT)
        );
    }
}

#[cfg(test)]
mod classify_tests {
    use super::*;

    /// ⭐⭐ Only the IPv4 leg is classified when both families failed. On an
    /// A-only tracker the v6 leg ALWAYS fails with "Network unreachable", and
    /// classifying the concatenation lets that noise win over the real cause:
    /// measured on the bench, a tracker answering 429 on v4 was filed under
    /// `connect`.
    #[test]
    fn the_v6_leg_never_masks_the_real_v4_cause() {
        let both = "v4: HTTP 429 Too Many Requests | v6: Network unreachable";
        assert_eq!(classify(both), "rate_limited", "the v4 cause wins");

        let timeout = "v4: operation timed out | v6: Network unreachable";
        assert_eq!(classify(timeout), "timeout");
    }

    #[test]
    fn each_class_is_recognised_from_what_a_tracker_actually_says() {
        assert_eq!(classify("HTTP 429"), "rate_limited");
        assert_eq!(classify("too many requests"), "rate_limited");
        // Our own refusal behind a proxy is named as such on the Trackers tab.
        assert_eq!(
            classify(typhon_engine::tracker::udp::UDP_PROXIED_REFUSAL),
            "udp_proxied"
        );
        assert_eq!(classify("operation timed out"), "timeout");
        assert_eq!(classify("connection timeout"), "timeout");
        assert_eq!(classify("invalid passkey"), "invalid_passkey");
        assert_eq!(classify("unregistered torrent"), "unknown_torrent");
        assert_eq!(classify("torrent not registered"), "unknown_torrent");
        assert_eq!(classify("dns error"), "dns");
        assert_eq!(classify("connection refused"), "connect");
        assert_eq!(classify("Network unreachable"), "connect");
        assert_eq!(classify("HTTP 503"), "http_error");
    }

    /// A tracker answering in French still says "introuvable" -- the class has
    /// to see it, or a whole tracker's errors land in `other`.
    #[test]
    fn a_french_tracker_saying_introuvable_is_an_unknown_torrent() {
        assert_eq!(classify("torrent introuvable"), "unknown_torrent");
    }

    #[test]
    fn classification_ignores_case() {
        assert_eq!(classify("OPERATION TIMED OUT"), "timeout");
        assert_eq!(classify("Invalid Passkey"), "invalid_passkey");
    }

    /// Anything unrecognised is `other`, never empty: the panel groups on this
    /// string and an empty one would make a bucket nobody can name.
    #[test]
    fn an_unrecognised_error_is_other_rather_than_empty() {
        assert_eq!(classify("something nobody has seen"), "other");
        assert_eq!(classify(""), "other");
    }

    /// ⭐⭐ A URL carries the PASSKEY. It must never reach a log line or the
    /// UI: that is how a private tracker account leaks out of a screenshot.
    #[test]
    fn a_url_is_redacted_out_of_an_error_message() {
        let msg = "error sending request for url (https://tracker.example/announce?passkey=SECRET)";
        let out = redact(msg);
        assert!(!out.contains("SECRET"), "the passkey is gone: {out}");
        assert!(
            !out.contains("tracker.example"),
            "and so is the host: {out}"
        );
        assert!(out.contains("<url>"), "replaced by a marker: {out}");
    }

    #[test]
    fn a_tracker_warning_is_cut_and_escaped_before_it_is_logged() {
        let url = "https://t.example/0123456789abcdef/announce";
        let long = format!("line\nforged \u{1b}[31m{}", "x".repeat(200_000));
        let out = loggable_warning(&long, url);
        assert!(out.len() < 300, "{} bytes", out.len());
        assert!(!out.chars().any(char::is_control), "{out}");
        assert!(out.starts_with("line\\nforged"), "{out}");

        // A passkey sitting across the cut is masked, not left half there.
        let across = format!("{}0123456789abcdef", "x".repeat(250));
        assert!(!loggable_warning(&across, url).contains("012345"));
        assert_eq!(loggable_warning("seed more", url), "seed more");
    }

    #[test]
    fn redaction_handles_a_bare_url_and_several_of_them() {
        let one = redact("failed https://a.example/x?passkey=A after 3 tries");
        assert!(!one.contains("passkey=A"), "got {one}");
        assert!(
            one.contains("after 3 tries"),
            "the rest of the message survives: {one}"
        );

        let two = redact("https://a.example/x?k=1 and https://b.example/y?k=2");
        assert!(!two.contains("k=1") && !two.contains("k=2"), "got {two}");
    }

    /// A passkey quoted without its URL around it: `redact` has nothing to
    /// find, the scrub takes it out by value.
    #[test]
    fn a_passkey_quoted_alone_is_scrubbed() {
        let url = "https://tracker.example/abcdef0123456789abcdef0123456789/announce?info_hash=%AB";
        let out = scrub_url_secrets("invalid passkey abcdef0123456789abcdef0123456789", url);
        assert!(
            !out.contains("abcdef0123456789"),
            "the passkey survived: {out}"
        );
        let q = "https://tracker.example/announce.php?passkey=Q1w2E3r4T5y6U7i8";
        let out = scrub_url_secrets("GET /announce.php?passkey=Q1w2E3r4T5y6U7i8: 403", q);
        assert!(
            !out.contains("Q1w2E3r4T5y6U7i8"),
            "a query passkey survived: {out}"
        );
        assert!(
            out.contains("announce.php") && out.contains("403"),
            "the rest is kept: {out}"
        );
        assert_eq!(
            scrub_url_secrets("unregistered torrent", url),
            "unregistered torrent"
        );
    }

    /// A short or letters-only key, in the path or the query, quoted back by
    /// a tracker is masked in the failure message that reaches the journal and
    /// the API, and in a tracker's logged warning.
    #[test]
    fn a_short_tracker_key_quoted_back_is_scrubbed() {
        for url in [
            "https://t.example/kqwzmbtv/announce",
            "https://t.example/announce/kqwzmbtv",
            "https://t.example/announce.php?passkey=kqwzmbtv&compact=1",
        ] {
            let out = scrub_url_secrets("invalid passkey kqwzmbtv (code 7)", url);
            assert!(!out.contains("kqwzmbtv"), "{url}: the key survived: {out}");
            assert!(
                out.contains("invalid passkey") && out.contains("code 7"),
                "{out}"
            );
            let warn = loggable_warning("key kqwzmbtv expires soon", url);
            assert!(
                !warn.contains("kqwzmbtv"),
                "{url}: warning kept the key: {warn}"
            );
        }
    }

    #[test]
    fn a_message_with_no_url_is_left_alone() {
        assert_eq!(redact("operation timed out"), "operation timed out");
        assert_eq!(redact(""), "");
    }

    /// ⭐ Redacting is linear: a long text full of `http` with no closing
    /// parenthesis is not read to its end once per occurrence.
    #[test]
    fn redacting_a_long_text_takes_no_time() {
        let m = "http ".repeat(200_000);
        let t = std::time::Instant::now();
        let out = redact(&m);
        assert_eq!(out, "<url> ".repeat(200_000));
        assert!(t.elapsed().as_secs_f64() < 1.0, "{:?}", t.elapsed());
        let t = std::time::Instant::now();
        loggable_warning(&m, "http://t.example/announce");
        assert!(t.elapsed().as_secs_f64() < 1.0, "{:?}", t.elapsed());
        // A parenthesis far away still closes the first URL.
        assert_eq!(redact("a http://x y) http://z w"), "a <url>) <url> w");
    }

    /// ⭐ The marker is never scrubbed itself: a query value that is a piece of
    /// `<redacted>` does not make the message grow on every pass.
    #[test]
    fn a_scrubbed_message_does_not_grow_with_the_number_of_values() {
        let url = format!("http://t.example/announce?{}", "a=cted&b=reda&".repeat(12));
        let out = scrub_url_secrets("cted", &url);
        assert!(out.len() < 1000, "{} bytes from 4", out.len());
        let out = scrub_url_secrets(&format!("failed for {url}"), &url);
        assert!(out.len() < 1000, "{} bytes", out.len());

        // Two secrets that overlap in the message are both gone.
        let out = scrub_url_secrets("key abcdefgh.", "http://t.example/a?x=abcdef&y=defgh");
        assert_eq!(out, "key <redacted>.");
    }

    #[test]
    fn hex_round_trips_through_parse() {
        let h = [0xABu8; 20];
        let s = hex(&h);
        assert_eq!(s.len(), 40);
        assert_eq!(parse_hex(&s), Some(h));
    }

    /// A hash of the wrong shape is refused rather than silently truncated to
    /// something that addresses another torrent.
    #[test]
    fn a_hash_of_the_wrong_shape_does_not_parse() {
        assert!(parse_hex("").is_none());
        assert!(parse_hex(&"0".repeat(39)).is_none());
        assert!(parse_hex(&"0".repeat(41)).is_none());
        assert!(parse_hex(&"z".repeat(40)).is_none(), "not hex");
    }

    #[test]
    fn hex_parsing_accepts_either_case() {
        let upper = "AABBCCDDEEFF00112233445566778899AABBCCDD";
        assert_eq!(parse_hex(upper), parse_hex(&upper.to_lowercase()));
        assert!(parse_hex(upper).is_some());
    }

    /// ⭐ A self-check costs one `numwant` a tracker would have answered
    /// anyway. Never checked at all, and we would never learn that a tracker
    /// stopped handing back our own address.
    #[test]
    fn a_torrent_never_verified_asks_for_a_self_check() {
        assert_eq!(seed_numwant(None, false), Some(VERIFY_NUMWANT));
    }

    #[test]
    fn a_sampled_announce_asks_for_a_self_check() {
        assert_eq!(seed_numwant(None, true), Some(VERIFY_NUMWANT));
    }

    /// ⭐ A torrent the tracker conclusively does NOT hand our address back
    /// for -- neither family -- asks for a bigger peer list: it is unreachable
    /// and needs somebody to dial it instead.
    #[test]
    fn an_unreachable_seed_asks_for_more_peers() {
        let unreachable = Verify {
            at: std::time::Instant::now(),
            v4: false,
            v6: false,
            conclusive: true,
            swarm: 10,
        };
        assert_eq!(
            seed_numwant(Some(&unreachable), false),
            Some(UNREACHABLE_SEED_NUMWANT)
        );
    }

    /// An INCONCLUSIVE check is not evidence of anything: the tracker
    /// truncated the list, so an absence is not an absence.
    #[test]
    fn an_inconclusive_check_does_not_trigger_the_unreachable_path() {
        let inconclusive = Verify {
            at: std::time::Instant::now(),
            v4: false,
            v6: false,
            conclusive: false,
            swarm: 10,
        };
        assert_eq!(seed_numwant(Some(&inconclusive), false), None);
    }

    /// The ordinary case asks for nothing: a seeder does not want peers, and
    /// asking for them on every announce is load nobody needs.
    #[test]
    fn an_ordinary_seeding_announce_asks_for_no_peers() {
        let verified = Verify {
            at: std::time::Instant::now(),
            v4: true,
            v6: true,
            conclusive: true,
            swarm: 10,
        };
        assert_eq!(seed_numwant(Some(&verified), false), None);
    }
}

#[cfg(test)]
mod announce_one_tests {
    use super::*;
    use std::sync::Arc;
    use typhon_engine::torrent::TorrentManager;

    /// Only what the server said is about the URL: a request that did not get
    /// there, or did not leave, is not.
    #[test]
    fn what_the_server_said_is_told_from_what_the_request_met() {
        for said in [
            "http 404 Not Found",
            "http body: larger than 1048576 bytes",
            "response not a dict",
            "v4: http request: connect | v6: http 500",
        ] {
            assert!(server_answered(said), "{said}");
        }
        for met in [
            "http request: connection refused",
            "v4: http request: timed out | v6: http request: unreachable",
            "announce proxy socks5://192.0.2.1:1080 is not usable: x",
            "bind_interface \"wg0\": unsupported",
            "I2P SAM disconnected; restart the daemon",
        ] {
            assert!(!server_answered(met), "{met}");
        }
    }

    /// The status is read where it is written, not in the words around it.
    #[test]
    fn a_server_that_is_down_is_told_by_its_status() {
        for down in [
            "http 502 Bad Gateway",
            "http 503 Service Unavailable: busy [retry-after 60s]",
            "v4: http request: timed out | v6: http 504 Gateway Timeout",
        ] {
            assert!(server_down(down), "{down}");
        }
        for up in [
            "http 500 Internal Server Error",
            "http 404 Not Found: http 503 Service Unavailable",
            "http request: error 503 ",
            "response not a dict",
        ] {
            assert!(!server_down(up), "{up}");
        }
    }

    fn manager(tag: &str) -> (Arc<TorrentManager>, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "hydra-ann1-{tag}-{}-{:?}",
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
            Arc::new(typhon_engine::disk::DiskManager::new(16)),
        ));
        (mgr, root)
    }

    /// Bencode lengths are COMPUTED, never counted.
    fn torrent_bytes(name: &str, announce: &str) -> Vec<u8> {
        torrent_bytes_of(name, announce, 1)
    }

    /// The fixture torrent with `pieces` pieces of 16 KiB, so its one file is
    /// `pieces * 16384` bytes. One piece is exactly [`torrent_bytes`].
    fn torrent_bytes_of(name: &str, announce: &str, pieces: u64) -> Vec<u8> {
        torrent_bytes_with(name, announce, pieces, false)
    }

    /// [`torrent_bytes_of`], private (BEP 27) when `private` is set.
    fn torrent_bytes_with(name: &str, announce: &str, pieces: u64, private: bool) -> Vec<u8> {
        let length = pieces * 16384;
        let mut info = Vec::new();
        info.extend_from_slice(
            format!("d6:lengthi{length}e4:name{}:{name}", name.len()).as_bytes(),
        );
        info.extend_from_slice(
            format!("12:piece lengthi16384e6:pieces{}:", pieces * 20).as_bytes(),
        );
        let mut piece = [0xABu8; 20];
        piece[0] = name.as_bytes()[0];
        for _ in 0..pieces {
            info.extend_from_slice(&piece);
        }
        if private {
            info.extend_from_slice(b"7:privatei1e");
        }
        info.push(b'e');
        let mut out = Vec::new();
        out.extend_from_slice(format!("d8:announce{}:{announce}4:info", announce.len()).as_bytes());
        out.extend_from_slice(&info);
        out.push(b'e');
        out
    }

    /// A folder holding the fixture's one file at its declared size: a
    /// skip_checking add stats it, and parks the torrent in error without it.
    /// One folder per call, so two tests using the same name never see each
    /// other's file half-written.
    fn seed_dir(name: &str) -> String {
        seed_dir_of(name, 1)
    }

    /// [`seed_dir`] for a torrent of `pieces` pieces.
    fn seed_dir_of(name: &str, pieces: u64) -> String {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hydra-runner-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), vec![0u8; pieces as usize * 16384]).unwrap();
        dir.to_string_lossy().into_owned()
    }

    struct FakeTracker {
        url: String,
        _stop: tokio::sync::oneshot::Sender<()>,
    }

    async fn fake_tracker(body: &'static [u8], status: u16) -> FakeTracker {
        let app = axum::Router::new().route(
            "/announce",
            axum::routing::get(move || async move {
                (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    body.to_vec(),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        FakeTracker {
            url: format!("http://{addr}/announce"),
            _stop: tx,
        }
    }

    /// `d8:completei3e10:incompletei1e8:intervali1800e12:min intervali900e5:peers0:e`
    const OK_BODY: &[u8] =
        b"d8:completei3e10:incompletei1e8:intervali1800e12:min intervali900e5:peers0:e";

    /// A tracker that answers each request with the next body of the list (the
    /// last one repeats).
    async fn scripted_tracker(bodies: &'static [&'static [u8]]) -> FakeTracker {
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let app = axum::Router::new().route(
            "/announce",
            axum::routing::get(move || {
                let n = n.clone();
                async move {
                    let i = n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    bodies[i.min(bodies.len() - 1)].to_vec()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        FakeTracker {
            url: format!("http://{addr}/announce"),
            _stop: tx,
        }
    }

    /// The interval a tracker answers is kept per host: the last one with its
    /// floor (0 when the response has none), and the range seen so far.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_interval_a_tracker_answers_is_kept_per_host() {
        let t = scripted_tracker(&[
            b"d8:completei3e10:incompletei1e8:intervali1800e12:min intervali900e5:peers0:e",
            b"d8:intervali2700e5:peers0:e",
        ])
        .await;
        let (mgr, _root) = manager("intervals");
        let hash = add(&mgr, "iv", &t.url);
        let (policy, breaker, cache) = parts();
        assert!(cache.interval_seen().is_empty(), "nothing answered yet");

        announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            job(&hash),
        )
        .await;
        let seen = cache.interval_seen();
        let v = seen.get("127.0.0.1").expect("the host answered");
        assert_eq!((v.interval, v.min_interval), (1800, Some(900)));
        assert_eq!((v.interval_min, v.interval_max), (1800, 1800));
        assert!(v.seen_at > 0);

        // Forced: the 900 s floor of the first answer holds a plain visit back.
        let mut again = job(&hash);
        again.forced = true;
        announce_one(&mgr, &policy, &breaker, &cache, 16371, Mode::Hoard, again).await;
        let v = cache.interval_seen()["127.0.0.1"];
        assert_eq!((v.interval, v.min_interval), (2700, Some(0)));
        assert_eq!((v.interval_min, v.interval_max), (1800, 2700));
    }

    /// A tracker reached over both families, which throttles the v6 half.
    /// Each request it saw: (came over v6, its query string).
    struct DualStackTracker {
        url: String,
        seen: Arc<std::sync::Mutex<Vec<(bool, String)>>>,
        _stops: Vec<tokio::sync::oneshot::Sender<()>>,
    }

    /// `None` when this host has no IPv6 loopback to listen on.
    async fn dual_stack_tracker() -> Option<DualStackTracker> {
        use axum::extract::{ConnectInfo, RawQuery};
        let seen: Arc<std::sync::Mutex<Vec<(bool, String)>>> = Arc::default();
        let recorder = seen.clone();
        let app = axum::Router::new().route(
            "/announce",
            axum::routing::get(
                move |ConnectInfo(from): ConnectInfo<std::net::SocketAddr>,
                      RawQuery(query): RawQuery| {
                    let recorder = recorder.clone();
                    async move {
                        let over_v6 = from.is_ipv6();
                        recorder
                            .lock()
                            .unwrap()
                            .push((over_v6, query.unwrap_or_default()));
                        if over_v6 {
                            (
                                axum::http::StatusCode::TOO_MANY_REQUESTS,
                                [(axum::http::header::RETRY_AFTER, "600")],
                                Vec::new(),
                            )
                        } else {
                            (
                                axum::http::StatusCode::OK,
                                [(axum::http::header::CACHE_CONTROL, "no-store")],
                                OK_BODY.to_vec(),
                            )
                        }
                    }
                },
            ),
        );
        let v4 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = v4.local_addr().unwrap().port();
        let v6 = tokio::net::TcpListener::bind(("::1", port)).await.ok()?;
        let mut stops = Vec::new();
        for listener in [v4, v6] {
            let (tx, rx) = tokio::sync::oneshot::channel::<()>();
            stops.push(tx);
            let service = app
                .clone()
                .into_make_service_with_connect_info::<std::net::SocketAddr>();
            tokio::spawn(async move {
                let _ = axum::serve(listener, service)
                    .with_graceful_shutdown(async {
                        let _ = rx.await;
                    })
                    .await;
            });
        }
        Some(DualStackTracker {
            url: format!("http://localhost:{port}/announce"),
            seen,
            _stops: stops,
        })
    }

    /// The v4 and v6 halves are one peer at two addresses -- one peer id and
    /// key on both -- each with its own floor, and a 429 on one is kept on its
    /// slot even though the other answered.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn each_family_keeps_its_own_floor_under_one_peer_id() {
        use typhon_engine::torrent::meta::{class_code, tracker_family_key};
        let Some(t) = dual_stack_tracker().await else {
            eprintln!("no IPv6 loopback here: nothing to test");
            return;
        };
        let (mgr, _root) = manager("dual-stack");
        let hash = add(&mgr, "ds", &t.url);
        let (policy, breaker, cache) = parts();
        let outcome = announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            job(&hash),
        )
        .await;
        let seen = t.seen.lock().unwrap().clone();
        let param = |query: &str, name: &str| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
                .map(String::from)
                .expect(name)
        };
        let v4: Vec<&String> = seen
            .iter()
            .filter(|(over_v6, _)| !over_v6)
            .map(|(_, q)| q)
            .collect();
        let v6: Vec<&String> = seen
            .iter()
            .filter(|(over_v6, _)| *over_v6)
            .map(|(_, q)| q)
            .collect();
        assert_eq!(
            (v4.len(), v6.len()),
            (1, 1),
            "one request per family: {seen:?}"
        );
        assert_eq!(
            param(v4[0], "peer_id"),
            param(v6[0], "peer_id"),
            "one peer, two addresses"
        );
        assert_eq!(
            param(v4[0], "key"),
            param(v6[0], "key"),
            "BEP 7: one key per infohash"
        );
        assert!(outcome.throttled, "the v6 429 reaches the scheduler");

        let now = typhon_engine::torrent::meta::now_secs();
        let torrent = mgr.get(&parse_hex(&hash).unwrap()).unwrap();
        {
            let book = torrent.announce_book.lock().unwrap();
            let slot_of = |family| {
                let key = tracker_family_key(&t.url, family);
                book.iter()
                    .find(|s| s.key == key)
                    .cloned()
                    .expect("a slot per family")
            };
            let v4_slot = slot_of(Family::V4);
            let v6_slot = slot_of(Family::V6);
            assert!(
                v4_slot.started && v4_slot.not_before >= now + 890,
                "{v4_slot:?}"
            );
            assert!(
                !v6_slot.started && v6_slot.hint_until >= now + 590,
                "{v6_slot:?}"
            );
            assert_eq!(v6_slot.last_class, class_code("throttled"));
        }

        announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            job(&hash),
        )
        .await;
        assert_eq!(
            t.seen.lock().unwrap().len(),
            2,
            "both floors hold a plain visit back"
        );
    }

    /// A tracker reached over IPv4 only: the v6 half fails at once. It is not
    /// sent again while the v4 half's floor holds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_family_that_failed_waits_for_the_one_that_answered() {
        let seen: Arc<std::sync::Mutex<usize>> = Arc::default();
        let counter = seen.clone();
        let app = axum::Router::new().route(
            "/announce",
            axum::routing::get(move || {
                let counter = counter.clone();
                async move {
                    *counter.lock().unwrap() += 1;
                    b"d8:intervali1800e12:min intervali900e5:peers0:e".to_vec()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let url = format!("http://localhost:{port}/announce");
        let (mgr, _root) = manager("v4-only-tracker");
        let hash = add(&mgr, "v4only", &url);
        let (policy, breaker, cache) = parts();
        announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            job(&hash),
        )
        .await;
        let after_first = (*seen.lock().unwrap(), cache.outcomes());
        announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Race,
            job(&hash),
        )
        .await;
        let valeur_obtenue = (*seen.lock().unwrap(), cache.outcomes());
        assert_eq!(
            valeur_obtenue, after_first,
            "nothing sent inside the floor, by either family"
        );
    }

    /// A race, a tracker with no `min interval` reached over IPv4 only: the
    /// v6 half, never registered, is not sent alone as `started` while the v4
    /// half waits for its interval, and nothing is charged to the tracker.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_race_never_sends_an_unregistered_family_alone() {
        let seen: Arc<std::sync::Mutex<usize>> = Arc::default();
        let counter = seen.clone();
        let app = axum::Router::new().route(
            "/announce",
            axum::routing::get(move || {
                let counter = counter.clone();
                async move {
                    *counter.lock().unwrap() += 1;
                    b"d8:intervali1800e5:peers0:e".to_vec()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let url = format!("http://localhost:{port}/announce");
        let (mgr, _root) = manager("race-v4-only-no-floor");
        let hash = add(&mgr, "raceonly", &url);
        let (policy, breaker, cache) = parts();
        announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Race,
            job(&hash),
        )
        .await;
        let after_first = (*seen.lock().unwrap(), cache.outcomes());
        announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Race,
            job(&hash),
        )
        .await;
        let valeur_obtenue = (*seen.lock().unwrap(), cache.outcomes());
        assert_eq!(
            valeur_obtenue, after_first,
            "no lone v6 `started`, no failure counted"
        );
    }

    /// Hoard: a v4 half held by its floor holds back the trackers after it, not
    /// the v6 half of the same tracker, whose own time has come.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_hoard_sends_a_due_family_while_the_other_is_held() {
        let Some(t) = dual_stack_tracker().await else {
            eprintln!("no IPv6 loopback here: nothing to test");
            return;
        };
        let (mgr, _root) = manager("hoard-v6-due");
        let hash = add(&mgr, "v6due", &t.url);
        let now = typhon_engine::torrent::meta::now_secs();
        {
            let torrent = state(&mgr, &hash);
            let mut book = torrent.announce_book.lock().unwrap();
            for (family, last_ok) in [(Family::V4, now), (Family::V6, now - 3600)] {
                let slot = book::slot_mut_family(&mut book, &t.url, family);
                slot.started = true;
                slot.last_ok = last_ok;
                slot.pace = 1800;
            }
        }
        let (policy, breaker, cache) = parts();
        announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            job(&hash),
        )
        .await;
        let over_v6: Vec<bool> = t.seen.lock().unwrap().iter().map(|(v6, _)| *v6).collect();
        assert_eq!(over_v6, [true], "the v6 half alone, once");
    }

    /// Two trackers of different paces, the slower one skipped: the pass comes
    /// back for the sooner of the two, whichever family or tracker that is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_next_pass_follows_a_skipped_tracker_due_sooner() {
        let t = scripted_tracker(&[b"d8:intervali3400e5:peers0:e"]).await;
        const HELD: &str = "http://held.invalid/announce";
        let (mgr, _root) = manager("skipped-due-sooner");
        let hash = add(&mgr, "two-paces", HELD);
        let torrent = state(&mgr, &hash);
        *torrent.live_trackers.write() = vec![vec![HELD.into()], vec![t.url.clone()]];
        {
            // Told 3400 s ago, for 3600 s: due in 200 s.
            let mut book = torrent.announce_book.lock().unwrap();
            let slot = book::slot_mut(&mut book, HELD);
            slot.started = true;
            slot.last_ok = typhon_engine::torrent::meta::now_secs() - 3400;
            slot.pace = 3600;
        }
        let (mut policy, breaker, cache) = parts();
        policy.no_ipv6 = true;
        let outcome = announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Race,
            job(&hash),
        )
        .await;
        let back = outcome.next_in.as_secs();
        assert!((190..=260).contains(&back), "back in {back} s");
    }

    /// An IPv4-only tracker that refuses before it registers us -- a 429 with
    /// `Retry-After`, `retry in`, `retry in: never`: the v6 half, which cannot
    /// reach it, waits with the v4 one. Sent alone, five of its failures would
    /// pause the tracker for every torrent. Forced passes hold to it too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unreachable_family_waits_for_one_refused_before_registering() {
        let throttling = status_tracker(429, Some("600")).await;
        let later = scripted_tracker(&[b"d14:failure reason4:busy8:retry ini10ee"]).await;
        let never = scripted_tracker(&[b"d14:failure reason4:busy8:retry in5:nevere"]).await;
        for (name, url) in [
            ("throttled", &throttling.url),
            ("retry-in", &later.url),
            ("never", &never.url),
        ] {
            let url = url.replace("127.0.0.1", "localhost");
            let (mgr, _root) = manager(&format!("refused-first-{name}"));
            let hash = add(&mgr, name, &url);
            let (policy, breaker, cache) = parts();
            let pass = |forced: bool| {
                let mut job = job(&hash);
                job.forced = forced;
                announce_one(&mgr, &policy, &breaker, &cache, 16371, Mode::Race, job)
            };
            let first = pass(false).await;
            let after_first = cache.outcomes();
            for forced in [false, true, false, true, false, true] {
                pass(forced).await;
            }
            assert_eq!(cache.outcomes(), after_first, "{name}: nothing sent alone");
            let endpoint = crate::announce::breaker::endpoint(&url);
            assert!(
                breaker.allows(&endpoint, std::time::Instant::now()),
                "{name}: the tracker is not paused"
            );
            if name != "never" {
                let back = first.next_in.as_secs();
                assert!(back >= 590, "{name}: back in {back} s, before it said");
            }
        }
    }

    /// A host pinned to one family: what the tracker said over the other one no
    /// longer counts, in the book or in the torrent's error.
    #[test]
    fn a_family_no_longer_announced_is_forgotten() {
        const URL: &str = "http://t.example/announce";
        let mut book = Vec::new();
        for (family, class) in [(Family::V4, "throttled"), (Family::V6, "dead")] {
            let slot = book::slot_mut_family(&mut book, URL, family);
            slot.last_class = typhon_engine::torrent::meta::class_code(class);
        }
        let class = |book: &[typhon_engine::torrent::meta::TrackerSlot]| {
            typhon_engine::torrent::meta::tracker_error_class(&[URL], book, 0, 1_000_000)
        };
        assert_eq!(class(&book), "throttled");
        plan_families(&mut book, URL, &[Family::V6], 100, false, false, false);
        assert_eq!(book.len(), 1);
        assert_eq!(class(&book), "dead", "the family still announced alone");
    }

    /// What a tracker does over one address family, for `every_event_over_both`.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Over {
        Answers,
        /// 429 with `Retry-After`.
        Throttles,
        /// `retry in: never`.
        Retires,
        /// It had us, and can no longer be reached.
        Lost,
        /// It cannot be reached and never has been: no AAAA record, no route.
        NeverAnswered,
    }

    /// One family of a tracker on `addr`, and the events it hears. One that
    /// cannot be reached keeps its port, bound and not listening, so that no
    /// other tracker of the test answers in its place.
    struct OneFamily {
        port: u16,
        heard: Arc<std::sync::Mutex<Vec<String>>>,
        _closed: Option<tokio::net::TcpSocket>,
        _stop: Option<tokio::sync::oneshot::Sender<()>>,
    }

    /// `None` when the port is taken, or this host has no such loopback.
    fn one_family(addr: std::net::SocketAddr, does: Over) -> Option<OneFamily> {
        let socket = match addr {
            std::net::SocketAddr::V4(_) => tokio::net::TcpSocket::new_v4(),
            std::net::SocketAddr::V6(_) => tokio::net::TcpSocket::new_v6(),
        }
        .ok()?;
        socket.bind(addr).ok()?;
        let port = socket.local_addr().ok()?.port();
        let heard: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        if matches!(does, Over::Lost | Over::NeverAnswered) {
            return Some(OneFamily {
                port,
                heard,
                _closed: Some(socket),
                _stop: None,
            });
        }
        let recorder = heard.clone();
        let app = axum::Router::new().route(
            "/announce",
            axum::routing::get(move |axum::extract::RawQuery(q): axum::extract::RawQuery| {
                let event = param(&q.unwrap_or_default(), "event").unwrap_or_default();
                recorder.lock().unwrap().push(event);
                async move {
                    use axum::response::IntoResponse;
                    match does {
                        Over::Throttles => (
                            axum::http::StatusCode::TOO_MANY_REQUESTS,
                            [(axum::http::header::RETRY_AFTER, "600")],
                        )
                            .into_response(),
                        Over::Retires => {
                            b"d14:failure reason4:gone8:retry in5:nevere".into_response()
                        }
                        _ => OK_BODY.into_response(),
                    }
                }
            }),
        );
        let listener = socket.listen(16).ok()?;
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Some(OneFamily {
            port,
            heard,
            _closed: None,
            _stop: Some(tx),
        })
    }

    /// Every pair of things a tracker can do over v4 and v6, for each event of
    /// a session. In one visit each family hears an event once, whatever the
    /// other one does; `stopped` follows `completed` only where that one was
    /// heard; and one family answering is enough for the torrent to show no
    /// error and the tracker to be charged none.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn every_event_over_both_families_whatever_each_answers() {
        const DOES: [Over; 5] = [
            Over::Answers,
            Over::Throttles,
            Over::Retires,
            Over::Lost,
            Over::NeverAnswered,
        ];
        const EVENTS: [&[&str]; 5] = [
            &["started"],
            &[""],
            &["completed"],
            &["stopped"],
            &["completed", "stopped"],
        ];
        if tokio::net::TcpListener::bind("[::1]:0").await.is_err() {
            eprintln!("no IPv6 loopback here: nothing to test");
            return;
        }
        let mut cells = Vec::new();
        for v4 in DOES {
            for v6 in DOES {
                cells.extend(EVENTS.map(|events| (v4, v6, events)));
            }
        }
        // A task per visit, and none sends before all are set up: on one task,
        // the setup of the others ran on the clock of a request already sent. On
        // a loaded machine that passed the announce client's 15 s, and a request
        // that times out is sent again. A `JoinSet`, so that a visit failing in
        // its setup fails the test instead of leaving the others at the barrier.
        for some in cells.chunks(25) {
            let ready = Arc::new(tokio::sync::Barrier::new(some.len()));
            let mut visits = tokio::task::JoinSet::new();
            for &(v4, v6, events) in some {
                visits.spawn(one_visit_over_both(v4, v6, events, ready.clone()));
            }
            while let Some(visit) = visits.join_next().await {
                visit.expect("a visit failed, see its own message above");
            }
        }
    }

    /// `ready` is passed once every visit of the batch is set up.
    async fn one_visit_over_both(
        v4: Over,
        v6: Over,
        events: &'static [&'static str],
        ready: Arc<tokio::sync::Barrier>,
    ) {
        use std::sync::atomic::Ordering;
        use typhon_engine::torrent::meta::{ANNOUNCE_EVENT_COMPLETED, ANNOUNCE_EVENT_STOPPED};
        let cell = format!("v4 {v4:?}, v6 {v6:?}, {events:?}");
        let (four, six) = (0..20)
            .find_map(|_| {
                let four = one_family("127.0.0.1:0".parse().unwrap(), v4)?;
                let six = one_family((std::net::Ipv6Addr::LOCALHOST, four.port).into(), v6)?;
                Some((four, six))
            })
            .expect("one port free on both loopbacks");
        let url = format!("http://localhost:{}/announce", four.port);
        let tag: String = cell.chars().filter(char::is_ascii_alphanumeric).collect();
        let (mgr, root) = manager(&tag);
        let hash = add(&mgr, &tag, &url);
        let torrent = state(&mgr, &hash);

        let opening = events == ["started"];
        let leaving = events.contains(&"stopped");
        let had_us = |does: Over| !opening && does != Over::NeverAnswered;
        {
            let mut book = torrent.announce_book.lock().unwrap();
            for (family, does) in [(Family::V4, v4), (Family::V6, v6)] {
                let slot = book::slot_mut_family(&mut book, &url, family);
                if had_us(does) {
                    slot.started = true;
                    slot.last_ok = typhon_engine::torrent::meta::now_secs() - 3_600;
                    slot.pace = 1_800;
                }
            }
        }
        for (name, bit) in [
            ("completed", ANNOUNCE_EVENT_COMPLETED),
            ("stopped", ANNOUNCE_EVENT_STOPPED),
        ] {
            if events.contains(&name) {
                torrent
                    .pending_announce_event
                    .fetch_or(bit, Ordering::Relaxed);
            }
        }
        torrent.is_paused.store(leaving, Ordering::Relaxed);
        let one_answers = v4 == Over::Answers || v6 == Over::Answers;
        // The opposite of what is expected, so that it has to be written.
        torrent
            .last_announce_ok
            .store(!one_answers, Ordering::Relaxed);

        let (policy, breaker, cache) = parts();
        let visit = || {
            announce_one(
                &mgr,
                &policy,
                &breaker,
                &cache,
                16371,
                Mode::Race,
                job(&hash),
            )
        };
        ready.wait().await;
        let outcome = visit().await;
        assert_eq!(outcome.gone, leaving, "{cell}");
        if !leaving {
            // At once: whoever answered or said to wait is not asked again.
            visit().await;
        }
        for (name, does, family) in [("v4", v4, &four), ("v6", v6, &six)] {
            let expected: &[&str] = match does {
                Over::Lost | Over::NeverAnswered => &[],
                Over::Answers => events,
                Over::Throttles | Over::Retires => &events[..1],
            };
            assert_eq!(*family.heard.lock().unwrap(), expected, "{cell}: {name}");
        }

        let (ok, failed) = cache.outcomes();
        let nobody_to_tell = leaving && !had_us(v4) && !had_us(v6);
        if one_answers {
            assert_eq!((ok, failed), (events.len() as u64, 0), "{cell}");
        } else {
            assert_eq!((ok, failed > 0), (0, !nobody_to_tell), "{cell}");
        }
        // A departure alone answers nothing the torrent shows when it is heard.
        if !nobody_to_tell && !(one_answers && events == ["stopped"]) {
            let shown = torrent.last_announce_ok.load(Ordering::Relaxed);
            assert_eq!(shown, one_answers, "{cell}: error shown");
        }
        let book = torrent.announce_book.lock().unwrap();
        for (does, family) in [(v4, Family::V4), (v6, Family::V6)] {
            let key = tracker_family_key(&url, family);
            let slot = book.iter().find(|s| s.key == key).expect("a slot");
            let owed = events.contains(&"completed") && had_us(does) && does != Over::Answers;
            assert_eq!(slot.completed_owed, owed, "{cell}: {family:?} still owed");
            assert_eq!(
                slot.disabled,
                does == Over::Retires && (opening || had_us(does))
            );
        }
        drop(book);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Both families of a departure are on their way at once: this tracker
    /// answers neither before it has heard both.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_departure_goes_out_over_both_families_together() {
        let both = Arc::new(tokio::sync::Barrier::new(2));
        let app = axum::Router::new().route(
            "/announce",
            axum::routing::get(move || {
                let both = both.clone();
                async move {
                    both.wait().await;
                    OK_BODY.to_vec()
                }
            }),
        );
        let v4 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = v4.local_addr().unwrap().port();
        let Ok(v6) = tokio::net::TcpListener::bind(("::1", port)).await else {
            eprintln!("no IPv6 loopback here: nothing to test");
            return;
        };
        for listener in [v4, v6] {
            let app = app.clone();
            tokio::spawn(async move { axum::serve(listener, app).await });
        }
        let url = format!("http://localhost:{port}/announce");
        let (mgr, _root) = manager("depart-together");
        let hash = add(&mgr, "together", &url);
        let torrent = state(&mgr, &hash);
        for family in [Family::V4, Family::V6] {
            let mut book = torrent.announce_book.lock().unwrap();
            book::slot_mut_family(&mut book, &url, family).started = true;
        }
        let (policy, breaker, _) = parts();
        let told = tokio::time::timeout(
            Duration::from_secs(5),
            depart(torrent, Arc::new(policy), 16371, &breaker),
        )
        .await;
        assert_eq!(told, Ok(1), "one tracker, told over both families at once");
    }

    /// A finished download whose `completed` is heard over v4 and not over v6
    /// -- a 429 with `Retry-After`, or no way to reach it: sent once per family
    /// in the visit, no error shown, and the v6 one goes with v4's next.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_completed_that_fails_over_one_family_is_not_resent_at_once() {
        use std::sync::atomic::Ordering;
        let throttling = dual_stack_tracker().await;
        if throttling.is_none() {
            eprintln!("no IPv6 loopback here: the 429 case is not tested");
        }
        let v4_only = recording_tracker(OK_BODY).await;
        let unreachable_url = v4_only.url.replace("127.0.0.1", "localhost");
        let mut cases = vec![("unreachable", unreachable_url)];
        cases.extend(throttling.iter().map(|t| ("throttled", t.url.clone())));
        for (name, url) in cases {
            // The events heard, those over v6 marked.
            let heard = || -> Vec<String> {
                let of = |q: &str| param(q, "event").unwrap_or_default();
                if name == "unreachable" {
                    return v4_only.queries().iter().map(|q| of(q)).collect();
                }
                let seen = throttling.as_ref().unwrap().seen.lock().unwrap().clone();
                let mut heard: Vec<String> = seen
                    .iter()
                    .map(|(v6, q)| format!("{}{}", of(q), if *v6 { " v6" } else { "" }))
                    .collect();
                heard.sort();
                heard
            };
            let once: &[&str] = match name {
                "unreachable" => &["completed"],
                _ => &["completed", "completed v6"],
            };
            let (mgr, _root) = manager(&format!("completed-{name}"));
            let hash = add(&mgr, name, &url);
            let torrent = state(&mgr, &hash);
            let now = typhon_engine::torrent::meta::now_secs();
            for family in [Family::V4, Family::V6] {
                let mut book = torrent.announce_book.lock().unwrap();
                let slot = book::slot_mut_family(&mut book, &url, family);
                slot.started = true;
                slot.completed_owed = true;
                slot.last_ok = now - 60;
                slot.pace = 1_800;
            }
            let (policy, breaker, cache) = parts();
            for mode in [Mode::Race, Mode::Hoard] {
                announce_one(&mgr, &policy, &breaker, &cache, 16371, mode, job(&hash)).await;
                assert_eq!(heard(), once, "{name}, {mode:?}");
                assert!(torrent.last_announce_ok.load(Ordering::Relaxed), "{name}");
                assert_eq!(cache.outcomes(), (1, 0), "{name}: no failure counted");
            }
            let v6_slot = |change: &dyn Fn(&mut typhon_engine::torrent::meta::TrackerSlot)| {
                let mut book = torrent.announce_book.lock().unwrap();
                let slot = book::slot_mut_family(&mut book, &url, Family::V6);
                change(slot);
                slot.completed_owed
            };
            assert!(v6_slot(&|s| s.hint_until = 0), "{name}: still owed over v6");
            announce_one(
                &mgr,
                &policy,
                &breaker,
                &cache,
                16371,
                Mode::Race,
                job(&hash),
            )
            .await;
            assert_eq!(heard(), once, "{name}: its wait over, it waits for v4");
        }
    }

    /// v6 due alone fails while the tracker has us over v4: no error on the
    /// torrent, no failure charged to the tracker, as when both go together.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_family_failing_alone_is_no_error_of_the_torrent() {
        use std::sync::atomic::Ordering;
        let t = recording_tracker(OK_BODY).await;
        let url = t.url.replace("127.0.0.1", "localhost");
        let (mgr, _root) = manager("v6-alone-fails");
        let hash = add(&mgr, "v6alone", &url);
        let torrent = state(&mgr, &hash);
        torrent.last_announce_ok.store(true, Ordering::Relaxed);
        let now = typhon_engine::torrent::meta::now_secs();
        for (family, last_ok) in [(Family::V4, now), (Family::V6, now - 3_600)] {
            let mut book = torrent.announce_book.lock().unwrap();
            let slot = book::slot_mut_family(&mut book, &url, family);
            slot.started = true;
            slot.last_ok = last_ok;
            slot.pace = 1_800;
        }
        let (policy, breaker, cache) = parts();
        announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Race,
            job(&hash),
        )
        .await;
        assert!(t.queries().is_empty(), "v4 is not due");
        let book = torrent.announce_book.lock().unwrap();
        assert!(book.iter().any(|s| s.last_class != 0), "v6 was tried");
        assert!(torrent.last_announce_ok.load(Ordering::Relaxed));
        assert_eq!(cache.outcomes(), (0, 0));
    }

    /// A working family that fails once beside a retired one is tried again:
    /// there is no time of the other one to wait for.
    #[test]
    fn a_family_that_failed_once_beside_a_retired_one_is_retried() {
        const URL: &str = "http://t.example/announce";
        let both = &[Family::V4, Family::V6];
        let mut book = Vec::new();
        book::slot_mut_family(&mut book, URL, Family::V4).disabled = true;
        let v6 = book::slot_mut_family(&mut book, URL, Family::V6);
        v6.started = true;
        v6.last_ok = 1_000;
        v6.last_class = typhon_engine::torrent::meta::class_code("unreachable");
        let plan = plan_families(&mut book, URL, both, 2_800, false, false, false);
        assert_eq!(plan.due.len(), 1);
    }

    /// A family that works opens its session although the other one is
    /// retired: after a resume, both are owed `started`.
    #[test]
    fn a_family_that_answered_opens_its_session_beside_a_retired_one() {
        const URL: &str = "http://t.example/announce";
        let both = &[Family::V4, Family::V6];
        let mut book = Vec::new();
        book::slot_mut_family(&mut book, URL, Family::V4).disabled = true;
        book::slot_mut_family(&mut book, URL, Family::V6).last_ok = 1_000;
        let plan = plan_families(&mut book, URL, both, 2_800, false, false, false);
        let sent: Vec<Family> = plan.due.iter().map(|(family, _, _)| *family).collect();
        assert_eq!(sent, [Family::V6]);
    }

    /// Each family is paced by its own answer: the plan sends the due one,
    /// keeps the other, and says when that one is due.
    #[test]
    fn a_plan_paces_each_family_by_its_own_answer() {
        const URL: &str = "http://t.example/announce";
        let both = &[Family::V4, Family::V6];
        let mut book = Vec::new();
        for (family, pace) in [(Family::V4, 3600), (Family::V6, 1800)] {
            let slot = book::slot_mut_family(&mut book, URL, family);
            slot.started = true;
            slot.last_ok = 1_000;
            slot.pace = pace;
        }
        let plan = plan_families(&mut book, URL, both, 2_800, false, false, false);
        let sent: Vec<Family> = plan.due.iter().map(|(family, _, _)| *family).collect();
        assert_eq!(sent, [Family::V6]);
        assert_eq!(plan.waits, Some(Duration::from_secs(1_800)));
        assert!(plan.holds_us);

        let plan = plan_families(&mut book, URL, both, 2_800, true, false, false);
        assert!(plan.due.is_empty(), "an earlier tracker has us");
    }

    /// A registered family that fails alone waits for the one the tracker still
    /// answers, instead of going out on every pass brought forward meanwhile.
    #[test]
    fn a_family_failing_alone_waits_for_the_registered_one() {
        const URL: &str = "http://t.example/announce";
        let mut book = Vec::new();
        for (family, last_ok) in [(Family::V4, 2_000), (Family::V6, 1_000)] {
            let slot = book::slot_mut_family(&mut book, URL, family);
            slot.started = true;
            slot.last_ok = last_ok;
            slot.pace = 1_800;
        }
        let (policy, _, _) = parts();
        let ih = "ab".repeat(20);
        let req = policy::prepare(&policy, URL, &ih, 1, 0, 0, 0, "", None, None, Family::V6);
        let requests = [(Family::V6, "", req.expect("prepared"))];
        let answers = [Err("http request: connect error".to_string())];
        record_families(&mut book, URL, &requests, &answers, 2_900);
        let both = &[Family::V4, Family::V6];
        let mut sent = |now| -> Vec<Family> {
            let plan = plan_families(&mut book, URL, both, now, false, false, false);
            plan.due.iter().map(|(family, _, _)| *family).collect()
        };
        assert_eq!(sent(3_799), [], "v4 is not due yet");
        assert_eq!(sent(3_800), both);
        assert_eq!(
            book::all_open(&book, 2_900),
            Duration::ZERO,
            "the tracker set no floor: a port change waits for nothing"
        );
    }

    /// A refused announce comes back when the tracker expects us -- the
    /// interval of its last accepted answer -- not after the 30-minute
    /// default: at that pace a tracker whose interval is longer refuses every
    /// other announce.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refused_announce_comes_back_at_the_interval_the_tracker_set() {
        let t = scripted_tracker(&[
            b"d8:intervali2770e12:min intervali60e5:peers0:e",
            b"d14:failure reason18:announced too soone",
        ])
        .await;
        let (mgr, _root) = manager("due-after-refusal");
        let hash = add(&mgr, "due", &t.url);
        let (mut policy, breaker, cache) = parts();
        policy.no_ipv6 = true;
        announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            job(&hash),
        )
        .await;
        let mut forced = job(&hash);
        forced.forced = true;
        let outcome =
            announce_one(&mgr, &policy, &breaker, &cache, 16371, Mode::Hoard, forced).await;
        let valeur_obtenue = outcome.next_in.as_secs();
        assert!(
            (2_760..=2_770).contains(&valeur_obtenue),
            "back at the tracker's interval, got {valeur_obtenue} s"
        );
    }

    /// An answer withheld for coming too soon -- a `warning message`, no peers,
    /// both counts at zero -- leaves the swarm counts the tracker gave before.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_too_soon_warning_does_not_empty_the_swarm_counts() {
        use std::sync::atomic::Ordering;
        let t = scripted_tracker(&[
            b"d8:completei3e10:incompletei1e8:intervali1800e12:min intervali60e5:peers0:e",
            b"d8:completei0e10:incompletei0e8:intervali930e12:min intervali600e5:peers0:15:warning message27:Announcing too often. Wait.e",
        ])
        .await;
        let (mgr, _root) = manager("too-soon-warning");
        let hash = add(&mgr, "warned", &t.url);
        let (mut policy, breaker, cache) = parts();
        policy.no_ipv6 = true;
        announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            job(&hash),
        )
        .await;
        let mut forced = job(&hash);
        forced.forced = true;
        let outcome =
            announce_one(&mgr, &policy, &breaker, &cache, 16371, Mode::Hoard, forced).await;
        let torrent = state(&mgr, &hash);
        let valeur_obtenue = (
            torrent.scrape_seeders.load(Ordering::Relaxed),
            torrent.scrape_leechers.load(Ordering::Relaxed),
        );
        assert_eq!(valeur_obtenue, (3, 1), "the counts of the last real answer");
        let retour = outcome.next_in.as_secs();
        assert!(
            (930..=990).contains(&retour),
            "back at the rendez-vous the warning gave, never before it: {retour} s"
        );
    }

    fn job(hash: &str) -> Job {
        Job {
            info_hash: hash.to_string(),
            first: false,
            forced: false,
        }
    }

    /// ⚠️ `stopped: false`. A PAUSED torrent announces to nobody and is
    /// reported as `gone` -- which is correct behaviour, not a bug, and it
    /// silently made six of these tests assert the wrong thing.
    fn add(mgr: &Arc<TorrentManager>, name: &str, announce: &str) -> String {
        add_of(mgr, name, announce, 1)
    }

    /// [`add`] for a torrent of `pieces` pieces of 16 KiB.
    fn add_of(mgr: &Arc<TorrentManager>, name: &str, announce: &str, pieces: u64) -> String {
        add_with(mgr, name, announce, pieces, false)
    }

    /// [`add`] for a private torrent (BEP 27).
    fn add_private(mgr: &Arc<TorrentManager>, name: &str, announce: &str) -> String {
        add_with(mgr, name, announce, 1, true)
    }

    fn add_with(
        mgr: &Arc<TorrentManager>,
        name: &str,
        announce: &str,
        pieces: u64,
        private: bool,
    ) -> String {
        let (ih, _) = mgr
            .add_torrent_bytes(
                &torrent_bytes_with(name, announce, pieces, private),
                &seed_dir_of(name, pieces),
                false,
                true,
            )
            .expect("the fixture torrent parses");
        let t = mgr.get(&ih).expect("just added");
        {
            let mut live = t.live_trackers.write();
            live.clear();
            live.push(vec![announce.to_string()]);
        }
        typhon_engine::torrent::hex_encode(&ih)
    }

    fn parts() -> (Policy, Breaker, Cache) {
        (Policy::default(), Breaker::default(), Cache::default())
    }

    #[tokio::test]
    async fn ratio_ranks_the_highest_lifetime_ratio_first_and_follows_the_setting() {
        use crate::config::AnnounceSort;
        use std::sync::atomic::Ordering::Relaxed;
        let (manager, root) = manager("ratio-order");
        let low = add(&manager, "low", "http://tracker.test/announce");
        let high = add(&manager, "high", "http://tracker.test/announce");
        let zero = add(&manager, "zero", "http://tracker.test/announce");
        for (hash, uploaded) in [(&low, 16384), (&high, 49152), (&zero, 0)] {
            let t = manager.get(&parse_hex(hash).unwrap()).unwrap();
            t.total_uploaded.store(uploaded, Relaxed);
            t.total_downloaded.store(16384, Relaxed);
        }
        let sort = Arc::new(crate::config::LiveAnnounceSort::default());
        let catalogue = EngineCatalogue {
            manager,
            sort: sort.clone(),
        };
        assert_eq!(catalogue.admission_sort(), AnnounceSort::Default);
        sort.set(AnnounceSort::Ratio);
        assert_eq!(catalogue.admission_sort(), AnnounceSort::Ratio);
        let key = |h: &String| catalogue.rank_key(&parse_hex(h).unwrap(), AnnounceSort::Ratio);
        assert!(key(&high) > key(&low));
        assert!(key(&low) > key(&zero));
        assert_eq!(key(&zero), 0);
        assert_eq!(ratio_key(f64::NAN), 0);
        assert!(ratio_key(f64::INFINITY) > ratio_key(1e300));
        drop(catalogue);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn size_ranks_the_largest_torrent_first_and_follows_the_setting() {
        use crate::config::AnnounceSort;
        let (manager, root) = manager("size-order");
        let small = add_of(&manager, "small", "http://tracker.test/announce", 1);
        let large = add_of(&manager, "large", "http://tracker.test/announce", 3);
        let mid = add_of(&manager, "mid", "http://tracker.test/announce", 2);
        let sort = Arc::new(crate::config::LiveAnnounceSort::default());
        let catalogue = EngineCatalogue {
            manager,
            sort: sort.clone(),
        };
        assert_eq!(catalogue.admission_sort(), AnnounceSort::Default);
        sort.set(AnnounceSort::Size);
        assert_eq!(catalogue.admission_sort(), AnnounceSort::Size);
        let key = |h: &String, s| catalogue.rank_key(&parse_hex(h).unwrap(), s);
        assert_eq!(key(&large, AnnounceSort::Size), 3 * 16384);
        assert_eq!(key(&mid, AnnounceSort::Size), 2 * 16384);
        assert_eq!(key(&small, AnnounceSort::Size), 16384);
        let mut ranked = vec![small.clone(), large.clone(), mid.clone()];
        ranked.sort_by_key(|h| std::cmp::Reverse(key(h, catalogue.admission_sort())));
        assert_eq!(ranked, [large.clone(), mid.clone(), small.clone()]);
        sort.set(AnnounceSort::Default);
        assert_eq!(catalogue.admission_sort(), AnnounceSort::Default);
        for h in [&small, &large, &mid] {
            assert_eq!(key(h, catalogue.admission_sort()), 0);
        }
        drop(catalogue);
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐⭐ A hash the engine no longer holds reports `gone`, so the scheduler
    /// stops tracking it. Without this the announcer keeps a timer alive for a
    /// torrent nobody can serve -- 300k of those is the whole scheduler.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_torrent_the_engine_no_longer_holds_reports_gone() {
        let (mgr, root) = manager("gone");
        let (policy, breaker, cache) = parts();
        let out = announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            Job {
                info_hash: "a".repeat(40),
                first: true,
                forced: false,
            },
        )
        .await;
        assert!(out.gone, "an unknown hash must be reported as gone");
        assert_eq!(
            out.info_hash,
            "a".repeat(40),
            "the outcome names the job it answers"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A tracker that answers is believed: the interval it states is what
    /// decides when we come back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_interval_the_tracker_states_decides_the_next_visit() {
        let t = fake_tracker(OK_BODY, 200).await;
        let (mgr, root) = manager("ok");
        let hash = add(&mgr, "alpha", &t.url);
        let (policy, breaker, cache) = parts();

        let out = announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            Job {
                info_hash: hash.clone(),
                first: true,
                forced: false,
            },
        )
        .await;

        assert!(!out.gone, "the torrent is here");
        assert_eq!(out.info_hash, hash);
        assert!(
            out.next_in > Duration::from_secs(0),
            "a next visit is always scheduled, got {:?}",
            out.next_in
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A tracker that is not there must not stop the announcer: it schedules
    /// a retry rather than dropping the torrent. A dead tracker is the ordinary
    /// case, not a reason to stop announcing forever.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dead_tracker_schedules_a_retry_rather_than_giving_up() {
        let (mgr, root) = manager("dead");
        let hash = add(&mgr, "beta", "http://127.0.0.1:1/announce");
        let (policy, breaker, cache) = parts();

        let out = announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            Job {
                info_hash: hash.clone(),
                first: true,
                forced: false,
            },
        )
        .await;

        assert!(
            !out.gone,
            "a tracker being down does not make the torrent gone"
        );
        assert!(out.next_in > Duration::from_secs(0), "a retry is scheduled");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A tracker refusing with a `failure reason` is an answer, not a crash --
    /// and the torrent stays in the schedule.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tracker_refusal_is_handled_and_the_torrent_stays_scheduled() {
        const REASON: &str = "unregistered torrent";
        assert_eq!(REASON.len(), 20, "the fixture length is computed");
        const FAIL: &[u8] = b"d14:failure reason20:unregistered torrente";

        let t = fake_tracker(FAIL, 200).await;
        let (mgr, root) = manager("refused");
        let hash = add(&mgr, "gamma", &t.url);
        let (policy, breaker, cache) = parts();

        let out = announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            Job {
                info_hash: hash.clone(),
                first: true,
                forced: false,
            },
        )
        .await;
        assert!(!out.gone);
        assert!(out.next_in > Duration::from_secs(0));
        let _ = std::fs::remove_dir_all(root);
    }

    /// An HTTP error is classed and retried, not treated as a swarm with no
    /// peers -- the two look identical if the status is ignored.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_http_error_is_not_read_as_an_empty_swarm() {
        let t = fake_tracker(b"rate limited", 429).await;
        let (mgr, root) = manager("429");
        let hash = add(&mgr, "delta", &t.url);
        let (policy, breaker, cache) = parts();

        let out = announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            Job {
                info_hash: hash.clone(),
                first: true,
                forced: false,
            },
        )
        .await;
        assert!(!out.gone);
        assert!(out.next_in > Duration::from_secs(0));
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A race is decided in its first minute, so a race torrent comes back
    /// far sooner than a hoard one. Reading the two modes the same way is how
    /// a race is lost before the first re-announce.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_race_comes_back_sooner_than_a_hoard() {
        let t = fake_tracker(OK_BODY, 200).await;
        let (mgr, root) = manager("mode");
        let hash = add(&mgr, "epsilon", &t.url);
        let (policy, breaker, cache) = parts();

        let race = announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Race,
            Job {
                info_hash: hash.clone(),
                first: true,
                forced: false,
            },
        )
        .await;
        let hoard = announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            Job {
                info_hash: hash.clone(),
                first: false,
                forced: false,
            },
        )
        .await;

        assert!(
            race.next_in <= hoard.next_in,
            "a race must not wait longer than a hoard (race {:?} vs hoard {:?})",
            race.next_in,
            hoard.next_in
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐⭐ The breaker exists so a tracker in outage is not hammered by every
    /// torrent that names it. When it refuses a host, the announce must not go
    /// out -- and the torrent must still be rescheduled.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_host_the_breaker_refuses_is_not_announced_to() {
        let t = fake_tracker(OK_BODY, 200).await;
        let (mgr, root) = manager("breaker");
        let hash = add(&mgr, "zeta", &t.url);
        let (policy, breaker, cache) = parts();

        // Trip the breaker on this host by reporting failures against it.
        let host = super::super::breaker::endpoint(&t.url);
        for _ in 0..20 {
            breaker.record(&host, false, std::time::Instant::now());
        }
        assert!(
            !breaker.allows(&host, std::time::Instant::now()),
            "the breaker is open on this host, which is what the test is about"
        );

        let out = announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            Job {
                info_hash: hash.clone(),
                first: true,
                forced: false,
            },
        )
        .await;
        assert!(!out.gone, "a broken tracker does not make the torrent gone");
        assert!(out.next_in > Duration::from_secs(0), "it comes back later");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐⭐ A PAUSED torrent announces to nobody, whoever asked. The guard sits
    /// here because a bump puts a torrent at the head of the queue directly:
    /// filtering the catalogue was not enough, and a forced reannounce told a
    /// tracker we are a peer for something we will not serve.
    ///
    /// It reports `gone` so the scheduler stops visiting it, which is why the
    /// six tests above had to add their torrents unpaused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_paused_torrent_announces_to_nobody_however_it_was_asked() {
        let t = fake_tracker(OK_BODY, 200).await;
        let (mgr, root) = manager("paused");
        let hash = add(&mgr, "theta", &t.url);
        {
            let st = mgr
                .get(&typhon_engine::torrent::hex_decode(&hash).unwrap())
                .unwrap();
            st.is_paused
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let (policy, breaker, cache) = parts();

        let out = announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            Job {
                info_hash: hash.clone(),
                first: true,
                forced: false,
            },
        )
        .await;
        assert!(
            out.gone,
            "a paused torrent is dropped from the schedule, not announced"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A paused torrent that owes `stopped` to a tracker that never heard
    /// `started` from it sends nothing: there is no session to take back.
    /// (A departure after a `started` is `the_wire_sequence_of_a_whole_session`.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_owed_to_nobody_sends_nothing() {
        use typhon_engine::torrent::meta::ANNOUNCE_EVENT_STOPPED;
        let t = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("paused-stop");
        let hash = add(&mgr, "iota", &t.url);
        {
            let st = mgr
                .get(&typhon_engine::torrent::hex_decode(&hash).unwrap())
                .unwrap();
            st.is_paused
                .store(true, std::sync::atomic::Ordering::Relaxed);
            st.pending_announce_event
                .store(ANNOUNCE_EVENT_STOPPED, std::sync::atomic::Ordering::Relaxed);
        }
        let (policy, breaker, cache) = parts();
        let out = run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert!(out.gone);
        assert!(t.queries().is_empty(), "got {:?}", t.queries());
        let _ = std::fs::remove_dir_all(root);
    }

    /// A torrent with no tracker at all is still answered: it is scheduled,
    /// just with nothing to talk to.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_torrent_with_no_tracker_is_answered_not_dropped() {
        let (mgr, root) = manager("notracker");
        let hash = add(&mgr, "eta", "http://127.0.0.1:1/announce");
        {
            let t = mgr
                .get(&typhon_engine::torrent::hex_decode(&hash).unwrap())
                .unwrap();
            t.live_trackers.write().clear();
        }
        let (policy, breaker, cache) = parts();

        let out = announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Hoard,
            Job {
                info_hash: hash.clone(),
                first: true,
                forced: false,
            },
        )
        .await;
        assert!(!out.gone);
        let _ = std::fs::remove_dir_all(root);
    }

    // -----------------------------------------------------------------------
    // Whole-session scenarios against a tracker that records what it receives.
    //
    // Each one drives the real `announce_one` -- book, policy, URL builder,
    // HTTP client -- and asserts on the queries that ARRIVED, never on what
    // our own builder meant to send.
    // -----------------------------------------------------------------------

    struct Recording {
        url: String,
        seen: Arc<std::sync::Mutex<Vec<String>>>,
        _stop: tokio::sync::oneshot::Sender<()>,
    }

    impl Recording {
        fn queries(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }
        fn last(&self) -> String {
            self.queries()
                .last()
                .cloned()
                .expect("the tracker received an announce")
        }
    }

    /// `d8:intervali1800e5:peers0:e` -- no `min interval`, so no floor.
    const OPEN_BODY: &[u8] = b"d8:intervali1800e5:peers0:e";

    async fn recording_tracker(body: &'static [u8]) -> Recording {
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let s2 = seen.clone();
        let app = axum::Router::new().route(
            "/announce",
            axum::routing::get(move |axum::extract::RawQuery(q): axum::extract::RawQuery| {
                let s3 = s2.clone();
                async move {
                    s3.lock().unwrap().push(q.unwrap_or_default());
                    body.to_vec()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Recording {
            url: format!("http://{addr}/announce"),
            seen,
            _stop: tx,
        }
    }

    /// Whether `condition` came true within `deadline`, looking every 200 ms.
    async fn waited_for(deadline: Duration, condition: impl Fn() -> bool) -> bool {
        let started = std::time::Instant::now();
        while !condition() && started.elapsed() < deadline {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        condition()
    }

    fn param(q: &str, name: &str) -> Option<String> {
        q.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (k == name).then(|| v.to_string())
        })
    }

    fn state(
        mgr: &Arc<TorrentManager>,
        hash: &str,
    ) -> Arc<typhon_engine::torrent::meta::TorrentState> {
        mgr.get(&typhon_engine::torrent::hex_decode(hash).unwrap())
            .unwrap()
    }

    async fn run(
        mgr: &Arc<TorrentManager>,
        policy: &Policy,
        breaker: &Breaker,
        cache: &Cache,
        mode: Mode,
        hash: &str,
    ) -> Outcome {
        announce_one(
            mgr,
            policy,
            breaker,
            cache,
            16371,
            mode,
            Job {
                info_hash: hash.to_string(),
                first: false,
                forced: false,
            },
        )
        .await
    }

    /// ⭐⭐⭐ The whole life of a torrent, as the tracker sees it:
    /// `started` with zero counters, periodic announces with no event and the
    /// session's upload, `stopped` on pause, silence while paused, and a new
    /// session -- `started`, counters from zero -- on resume.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_wire_sequence_of_a_whole_session() {
        use std::sync::atomic::Ordering;
        let t = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("session");
        let hash = add(&mgr, "sess", &t.url);
        let (policy, breaker, cache) = parts();

        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        let q = t.last();
        assert_eq!(param(&q, "event").as_deref(), Some("started"), "{q}");
        assert_eq!(param(&q, "uploaded").as_deref(), Some("0"));
        assert_eq!(param(&q, "left").as_deref(), Some("0"));
        assert!(param(&q, "key").is_some());

        state(&mgr, &hash)
            .total_uploaded
            .fetch_add(5000, Ordering::Relaxed);
        age_book(&mgr, &hash, 3600);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        let q = t.last();
        assert_eq!(
            param(&q, "event"),
            None,
            "a periodic announce has no event key: {q}"
        );
        assert_eq!(param(&q, "uploaded").as_deref(), Some("5000"));

        mgr.stop_torrent(&typhon_engine::torrent::hex_decode(&hash).unwrap())
            .unwrap();
        age_book(&mgr, &hash, 3600);
        let out = run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        let q = t.last();
        assert_eq!(param(&q, "event").as_deref(), Some("stopped"), "{q}");
        assert_eq!(
            param(&q, "uploaded").as_deref(),
            Some("5000"),
            "the departure carries the final count"
        );
        assert!(
            out.gone,
            "a stopped torrent leaves the schedule once it said so"
        );

        age_book(&mgr, &hash, 3600);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(t.queries().len(), 3, "silence while paused");

        mgr.start_torrent(&typhon_engine::torrent::hex_decode(&hash).unwrap())
            .unwrap();
        age_book(&mgr, &hash, 3600);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        let q = t.last();
        assert_eq!(
            param(&q, "event").as_deref(),
            Some("started"),
            "a resume is a new session: {q}"
        );
        assert_eq!(
            param(&q, "uploaded").as_deref(),
            Some("0"),
            "with counters from zero"
        );
        assert_eq!(t.queries().len(), 4);
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐⭐ After a restart the tracker hears `started` with ZERO counters, not
    /// the lifetime total: a `started` claiming half a terabyte is what
    /// anti-cheat flags, and what a naive tracker credits twice.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_new_session_never_reports_the_lifetime_total() {
        use std::sync::atomic::Ordering;
        let t = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("lifetime");
        let hash = add(&mgr, "life", &t.url);
        let st = state(&mgr, &hash);
        st.total_uploaded.store(500_000_000_000, Ordering::Relaxed);
        st.total_downloaded.store(16384, Ordering::Relaxed);
        st.begin_announce_session(); // what loading the resume data does
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        let q = t.last();
        assert_eq!(param(&q, "event").as_deref(), Some("started"));
        assert_eq!(param(&q, "uploaded").as_deref(), Some("0"), "{q}");
        assert_eq!(param(&q, "downloaded").as_deref(), Some("0"), "{q}");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐⭐ `min interval` holds back every kind of announce: the periodic one,
    /// a forced re-announce, and a race in its fast phase. Nothing reaches the
    /// tracker before the floor it stated.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn min_interval_holds_back_bumps_and_races_alike() {
        const FLOOR: &[u8] = b"d8:intervali1800e12:min intervali900e5:peers0:e";
        let t = recording_tracker(FLOOR).await;
        let (mgr, root) = manager("floor");
        let hash = add(&mgr, "floor", &t.url);
        let (policy, breaker, cache) = parts();

        run(&mgr, &policy, &breaker, &cache, Mode::Race, &hash).await;
        assert_eq!(t.queries().len(), 1);
        let hoard = run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        let race = run(&mgr, &policy, &breaker, &cache, Mode::Race, &hash).await;
        assert_eq!(
            t.queries().len(),
            1,
            "inside the floor nothing is sent, whoever asks"
        );
        assert!(
            race.next_in >= Duration::from_secs(890),
            "a race waits for the floor too: {:?}",
            race.next_in
        );
        assert!(
            hoard.next_in >= Duration::from_secs(890),
            "{:?}",
            hoard.next_in
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A person's re-announce crosses `min interval`, as qBittorrent's
    /// "Force reannounce" does; the periodic schedule and a race do not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_forced_reannounce_crosses_min_interval_like_qbittorrent() {
        const FLOOR: &[u8] = b"d8:intervali1800e12:min intervali900e5:peers0:e";
        let t = recording_tracker(FLOOR).await;
        let (mgr, root) = manager("forced");
        let hash = add(&mgr, "forced", &t.url);
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Race, &hash).await;
        run(&mgr, &policy, &breaker, &cache, Mode::Race, &hash).await;
        assert_eq!(t.queries().len(), 1, "not forced: the floor holds");
        announce_one(
            &mgr,
            &policy,
            &breaker,
            &cache,
            16371,
            Mode::Race,
            Job {
                info_hash: hash.clone(),
                first: false,
                forced: true,
            },
        )
        .await;
        assert_eq!(t.queries().len(), 2, "forced: past min interval");
        assert_eq!(param(&t.last(), "event"), None);
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐⭐ A race whose tracker has not registered the torrent yet comes back
    /// in seconds (`book::REGISTRATION_RETRY`), as autobrr's reannounce does
    /// -- and a hoard, or a race
    /// that is already seeding, does not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unregistered_race_is_retried_in_seconds() {
        use std::sync::atomic::Ordering;
        use typhon_engine::torrent::meta::TorrentStatus;
        const UNREG: &[u8] = b"d14:failure reason20:unregistered torrente";
        let t = recording_tracker(UNREG).await;
        let (mgr, root) = manager("unreg");
        let (ih, _) = mgr
            .add_torrent_bytes(&torrent_bytes("unreg", &t.url), "/tmp", false, false)
            .expect("parses");
        let hash = typhon_engine::torrent::hex_encode(&ih);
        let st = state(&mgr, &hash);
        *st.live_trackers.write() = vec![vec![t.url.clone()]];
        st.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        let (policy, breaker, cache) = parts();

        let race = run(&mgr, &policy, &breaker, &cache, Mode::Race, &hash).await;
        assert!(race.registration_retry);
        assert_eq!(race.next_in, book::REGISTRATION_RETRY);
        for _ in 0..10 {
            let again = run(&mgr, &policy, &breaker, &cache, Mode::Race, &hash).await;
            assert!(again.registration_retry, "still refused, still retried");
        }
        assert_eq!(
            t.queries().len(),
            11,
            "a refusal is an answer: the breaker stays closed"
        );

        let hoard = run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert!(!hoard.registration_retry, "a hoard is not racing");

        st.status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        let seed = run(&mgr, &policy, &breaker, &cache, Mode::Race, &hash).await;
        assert!(
            !seed.registration_retry,
            "nothing left to download, nothing to hurry"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ `completed` reaches every tracker that saw us leeching -- a race
    /// announces to all of them -- and carries `left=0`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn completed_reaches_every_tracker_that_saw_us_leeching() {
        use std::sync::atomic::Ordering;
        use typhon_engine::torrent::meta::{TorrentStatus, ANNOUNCE_EVENT_COMPLETED};
        let a = recording_tracker(OPEN_BODY).await;
        let b = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("completed");
        let (ih, _) = mgr
            .add_torrent_bytes(&torrent_bytes("leech", &a.url), "/tmp", false, false)
            .expect("parses");
        let hash = typhon_engine::torrent::hex_encode(&ih);
        let st = state(&mgr, &hash);
        *st.live_trackers.write() = vec![vec![a.url.clone()], vec![b.url.clone()]];
        st.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        let (policy, breaker, cache) = parts();

        run(&mgr, &policy, &breaker, &cache, Mode::Race, &hash).await;
        for t in [&a, &b] {
            let q = t.last();
            assert_eq!(param(&q, "event").as_deref(), Some("started"));
            assert_eq!(
                param(&q, "left").as_deref(),
                Some("16384"),
                "a leecher needs its bytes: {q}"
            );
        }

        st.status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        st.pending_announce_event
            .fetch_or(ANNOUNCE_EVENT_COMPLETED, Ordering::Relaxed);
        age_book(&mgr, &hash, 3600);
        run(&mgr, &policy, &breaker, &cache, Mode::Race, &hash).await;
        for t in [&a, &b] {
            let q = t.last();
            assert_eq!(param(&q, "event").as_deref(), Some("completed"), "{q}");
            assert_eq!(param(&q, "left").as_deref(), Some("0"));
        }
        age_book(&mgr, &hash, 3600);
        run(&mgr, &policy, &breaker, &cache, Mode::Race, &hash).await;
        assert_eq!(param(&a.last(), "event"), None, "completed is said once");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A seed the self-check found reachable, whose tracker counts leechers
    /// while nobody is connected, asks for a few peers to dial rather than
    /// `numwant=0` and waiting for leechers that never come (#117).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_reachable_seed_with_unserved_leechers_asks_for_peers() {
        use std::sync::atomic::Ordering;
        let t = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("reach");
        let hash = add(&mgr, "reach", &t.url);
        let (policy, breaker, cache) = parts();
        cache.record_verify(
            &override_host(&t.url),
            Verify {
                at: std::time::Instant::now(),
                v4: true,
                v6: true,
                conclusive: true,
                swarm: 9,
            },
        );
        let st = state(&mgr, &hash);
        st.scrape_leechers.store(8, Ordering::Relaxed);
        assert_eq!(st.peers_connected.load(Ordering::Relaxed), 0);
        // Not the sampled self-check, which asks for its own 50 whatever the
        // swarm says. The tick is this engine's, and its first one is a
        // sample: spend it here.
        assert!(cache.next_verify_tick().is_multiple_of(VERIFY_EVERY));

        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        let q = t.last();
        assert_eq!(param(&q, "left").as_deref(), Some("0"), "a seed: {q}");
        assert_eq!(
            param(&q, "numwant"),
            Some(crate::announce::seedreach::REACH_NUMWANT.to_string()),
            "leechers to serve and nobody connected: {q}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A pause undone before its `stopped` was taken is the same session: the
    /// tracker never heard the departure, so a `completed` still owed and the
    /// bytes moved since the last announce are reported on the next one, and
    /// no second `started` is sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_resume_before_the_stop_went_out_keeps_the_session() {
        use std::sync::atomic::Ordering;
        let t = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("resume-before-stop");
        let hash = add(&mgr, "quick", &t.url);
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let st = state(&mgr, &hash);
        let (policy, breaker, cache) = parts();

        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(param(&t.last(), "event").as_deref(), Some("started"));

        st.total_uploaded.fetch_add(5000, Ordering::Relaxed);
        st.pending_announce_event.fetch_or(
            typhon_engine::torrent::meta::ANNOUNCE_EVENT_COMPLETED,
            Ordering::Relaxed,
        );
        mgr.stop_torrent(&ih).unwrap();
        mgr.start_torrent(&ih).unwrap();

        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        let q = t.last();
        assert_eq!(
            param(&q, "event").as_deref(),
            Some("completed"),
            "the owed completed is said, not dropped: {q}"
        );
        assert_eq!(
            param(&q, "uploaded").as_deref(),
            Some("5000"),
            "with the bytes moved since the last announce: {q}"
        );
        assert_eq!(t.queries().len(), 2, "no second started, no stopped");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Editing the tracker list takes the dropped URL's session with it: the
    /// next pass says `stopped` to the tracker that heard `started` at the
    /// old address, once, and `started` to the new one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tracker_dropped_by_an_edit_hears_stopped() {
        let old = recording_tracker(OPEN_BODY).await;
        let new = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("edit-departs");
        let hash = add(&mgr, "edited", &old.url);
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(param(&old.last(), "event").as_deref(), Some("started"));

        mgr.set_trackers(&ih, vec![vec![new.url.clone()]])
            .expect("the edit is kept");
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(param(&new.last(), "event").as_deref(), Some("started"));
        let events: Vec<_> = old
            .queries()
            .iter()
            .map(|q| param(q, "event").unwrap_or_default())
            .collect();
        assert_eq!(events, ["started", "stopped"], "the old URL is left");

        // Once: the next pass does not say it again.
        let mut again = job(&hash);
        again.forced = true;
        announce_one(&mgr, &policy, &breaker, &cache, 16371, Mode::Hoard, again).await;
        assert_eq!(old.queries().len(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    /// The same for a torrent that leaves before the next pass: its
    /// departure reaches the URL the edit dropped as well as the live ones.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_departure_after_an_edit_reaches_the_dropped_tracker_too() {
        let old = recording_tracker(OPEN_BODY).await;
        let new = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("edit-then-depart");
        let hash = add(&mgr, "editleave", &old.url);
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let st = state(&mgr, &hash);
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;

        mgr.set_trackers(&ih, vec![vec![new.url.clone()]]).unwrap();
        depart(st, Arc::new(policy), 6881, &breaker).await;
        assert_eq!(param(&old.last(), "event").as_deref(), Some("stopped"));
        assert!(
            new.queries().is_empty(),
            "the new tracker never heard started, so it hears nothing"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// `started` was heard by this tracker, as a pass would have left the book.
    fn mark_started(st: &typhon_engine::torrent::meta::TorrentState, url: &str) {
        let mut book = st.announce_book.lock().unwrap();
        book::slot_mut(&mut book, url).started = true;
    }

    /// A tracker the breaker has set aside is not sent the burst of `stopped`
    /// a mass removal makes: it would time the entries out by itself.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_departure_skips_a_tracker_the_breaker_has_set_aside() {
        let t = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("depart-breaker");
        let hash = add(&mgr, "brk", &t.url);
        let st = state(&mgr, &hash);
        mark_started(&st, &t.url);
        let breaker = Breaker::default();
        let host = super::super::breaker::endpoint(&t.url);
        for _ in 0..20 {
            breaker.record(&host, false, std::time::Instant::now());
        }
        assert!(!breaker.allows(&host, std::time::Instant::now()));
        let acked = depart(st.clone(), Arc::new(Policy::default()), 6881, &breaker).await;
        assert_eq!(acked, 0);
        assert!(t.queries().is_empty(), "got {:?}", t.queries());
        assert!(
            !st.announce_book.lock().unwrap().iter().any(|s| s.started),
            "the session is closed on our side all the same"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// The announced port, as the tracker last heard it, after a port change
    /// in an engine of `mode` -- end to end: the scheduler, the runner and a
    /// tracker over HTTP that asks for 30 minutes between announces but only
    /// one second of `min interval`. Whether the new port reached it within
    /// `watch`, and every query it received.
    ///
    /// `lost_v6`: a dual-stack engine whose v6 half the tracker had registered
    /// and which cannot reach it any more.
    async fn port_heard_after_a_port_change(
        mode: Mode,
        lost_v6: bool,
        watch: Duration,
    ) -> (bool, Vec<String>) {
        const LONG_INTERVAL_SHORT_FLOOR: &[u8] = b"d8:intervali1800e12:min intervali1e5:peers0:e";
        const ANNOUNCED_BEFORE: u16 = 16371;
        const ANNOUNCED_AFTER: u16 = 45200;
        const FIRST_ANNOUNCE_DEADLINE: Duration = Duration::from_secs(60);
        let t = recording_tracker(LONG_INTERVAL_SHORT_FLOOR).await;
        let (mgr, root) = manager(&format!("port-change-e2e-{mode:?}-{lost_v6}"));
        if lost_v6 {
            let url = t.url.replace("127.0.0.1", "localhost");
            let hash = add(&mgr, "moved", &url);
            let torrent = state(&mgr, &hash);
            let mut book = torrent.announce_book.lock().unwrap();
            let v6 = book::slot_mut_family(&mut book, &url, Family::V6);
            v6.started = true;
            v6.last_ok = typhon_engine::torrent::meta::now_secs() - 3_600;
        } else {
            add(&mgr, "moved", &t.url);
        }
        mgr.set_live_port(ANNOUNCED_BEFORE);
        let policy = Policy {
            no_ipv6: !lost_v6,
            ..Default::default()
        };
        let _bump = start(
            mgr.clone(),
            Arc::new(std::sync::RwLock::new(Arc::new(policy))),
            ANNOUNCED_BEFORE,
            mode,
            Arc::new(Cache::default()),
            Arc::new(scheduler::Admission::default()),
            Arc::new(crate::config::LiveAnnounceSort::default()),
        );
        let announced_on = |port: u16| {
            t.queries()
                .iter()
                .any(|q| param(q, "port").as_deref() == Some(port.to_string().as_str()))
        };
        assert!(
            waited_for(FIRST_ANNOUNCE_DEADLINE, || announced_on(ANNOUNCED_BEFORE)).await,
            "the first announce went out"
        );
        let answered = || {
            mgr.all().iter().all(|t| {
                let book = t.announce_book.lock().unwrap();
                !book.is_empty()
                    && book.iter().all(|s| s.last_ok > 0)
                    && book.iter().any(|s| s.last_class != 0) == lost_v6
            })
        };
        assert!(
            waited_for(FIRST_ANNOUNCE_DEADLINE, answered).await,
            "both families are on record"
        );
        tokio::time::sleep(Duration::from_millis(1_100)).await;

        mgr.set_external_port(ANNOUNCED_AFTER);

        let heard = waited_for(watch, || announced_on(ANNOUNCED_AFTER)).await;
        let queries = t.queries();
        let _ = std::fs::remove_dir_all(root);
        (heard, queries)
    }

    /// ⭐ #116: a race's trackers hear a new port -- a VPN reconnected on a new
    /// forwarded port -- inside the re-announce window, once `min interval`
    /// has passed, not at the interval half an hour away.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_race_port_change_reaches_the_tracker_before_its_interval() {
        let (heard, queries) =
            port_heard_after_a_port_change(Mode::Race, false, Duration::from_secs(60)).await;
        assert!(
            heard,
            "the new port reached the tracker inside the window: {queries:?}"
        );
    }

    /// The v6 half was registered and now fails while the v4 one works: it is
    /// held for v4's interval, and that hold is not the tracker's floor. The
    /// new port still reaches the tracker at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dual_stack_port_change_is_not_held_by_a_family_that_failed() {
        // Both at once: each waits for the scheduler's own re-announce window.
        let runs = [Mode::Race, Mode::Hoard].map(|mode| async move {
            let watch = Duration::from_secs(60);
            (
                mode,
                port_heard_after_a_port_change(mode, true, watch).await,
            )
        });
        for (mode, (heard, queries)) in futures::future::join_all(runs).await {
            assert!(
                heard,
                "{mode:?}: the new port reached the tracker inside the window: {queries:?}"
            );
        }
    }

    /// A hoard tells its trackers about a new port as soon as their floors
    /// allow, like a race: a long-term library seeded on a dead port is
    /// unreachable for every leecher until the interval.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_hoard_port_change_reaches_the_tracker_before_its_interval() {
        let (heard, queries) =
            port_heard_after_a_port_change(Mode::Hoard, false, Duration::from_secs(60)).await;
        assert!(
            heard,
            "the new port reached the tracker inside the window: {queries:?}"
        );
    }

    /// A tracker that said to wait (`Retry-After`, `retry in`) is not sent a
    /// `stopped` before that time; once it has passed, it is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_departure_waits_out_a_retry_after() {
        let t = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("depart-retry-after");
        let hash = add(&mgr, "ra", &t.url);
        let st = state(&mgr, &hash);
        let now = typhon_engine::torrent::meta::now_secs();
        {
            let mut book = st.announce_book.lock().unwrap();
            let slot = book::slot_mut(&mut book, &t.url);
            slot.started = true;
            slot.hint_until = now + 600;
        }
        let breaker = Breaker::default();
        let acked = depart(st.clone(), Arc::new(Policy::default()), 6881, &breaker).await;
        assert_eq!(acked, 0);
        assert!(t.queries().is_empty(), "got {:?}", t.queries());

        mark_started(&st, &t.url);
        st.announce_book
            .lock()
            .unwrap()
            .iter_mut()
            .for_each(|s| s.hint_until = now - 1);
        let acked = depart(st, Arc::new(Policy::default()), 6881, &breaker).await;
        assert_eq!(acked, 1);
        assert_eq!(t.queries().len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Departures of many torrents to one tracker are not all in flight at
    /// once: the limit per tracker holds, and every one is still sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn departures_to_one_tracker_are_limited_in_flight() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let now = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let total = Arc::new(AtomicUsize::new(0));
        let (n2, p2, t2) = (now.clone(), peak.clone(), total.clone());
        let app = axum::Router::new().route(
            "/announce",
            axum::routing::get(move || {
                let (n, p, t) = (n2.clone(), p2.clone(), t2.clone());
                async move {
                    let cur = n.fetch_add(1, SeqCst) + 1;
                    p.fetch_max(cur, SeqCst);
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    n.fetch_sub(1, SeqCst);
                    t.fetch_add(1, SeqCst);
                    OPEN_BODY.to_vec()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/announce", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        const COUNT: usize = 24;
        let (mgr, root) = manager("depart-limit");
        let breaker = Arc::new(Breaker::default());
        // All built first, then released together.
        let states: Vec<_> = (0..COUNT)
            .map(|i| {
                let hash = add(&mgr, &format!("lim{i}"), &url);
                let st = state(&mgr, &hash);
                mark_started(&st, &url);
                st
            })
            .collect();
        let mut set = tokio::task::JoinSet::new();
        for st in states {
            let breaker = breaker.clone();
            set.spawn(async move { depart(st, Arc::new(Policy::default()), 6881, &breaker).await });
        }
        let mut acked = 0;
        while let Some(r) = set.join_next().await {
            acked += r.unwrap();
        }
        assert_eq!(acked, COUNT, "every one is still sent");
        assert_eq!(total.load(SeqCst), COUNT);
        assert!(
            peak.load(SeqCst) <= 8,
            "{} in flight at once",
            peak.load(SeqCst)
        );
        assert!(
            !tracker_gates()
                .lock()
                .unwrap()
                .contains_key(&super::super::breaker::endpoint(&url)),
            "the gate is forgotten once nobody uses it"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A departure says `stopped` to the tracker that heard `started`, and
    /// to no one else; the book forgets the session. Private, so the second
    /// tier is only a fail-over and never hears `started`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_departure_tells_the_tracker_that_heard_started() {
        let a = recording_tracker(OPEN_BODY).await;
        let b = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("depart");
        let hash = add_private(&mgr, "leaving", &a.url);
        let st = state(&mgr, &hash);
        *st.live_trackers.write() = vec![vec![a.url.clone()], vec![b.url.clone()]];
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(param(&a.last(), "event").as_deref(), Some("started"));

        let acked = depart(st.clone(), Arc::new(policy), 6881, &breaker).await;
        assert_eq!(acked, 1);
        assert_eq!(param(&a.last(), "event").as_deref(), Some("stopped"));
        assert!(
            b.queries().is_empty(),
            "a tracker that never heard started is told nothing"
        );
        assert!(!st.announce_book.lock().unwrap().iter().any(|s| s.started));
        let _ = std::fs::remove_dir_all(root);
    }

    /// BEP 12 in hoard mode, for a private torrent under the default
    /// `announce_tiers`: the first tier that answers has us; the next tier is
    /// not announced to at all.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_hoard_stops_at_the_first_tier_that_answers() {
        let a = recording_tracker(OPEN_BODY).await;
        let b = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("tiers");
        let hash = add_private(&mgr, "tier", &a.url);
        *state(&mgr, &hash).live_trackers.write() = vec![vec![a.url.clone()], vec![b.url.clone()]];
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        age_book(&mgr, &hash, 3600);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(a.queries().len(), 2);
        assert!(
            b.queries().is_empty(),
            "the backup tier is for failure, not for every announce"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A public torrent with one tracker per tier is seen by every one of
    /// them under the default `announce_tiers`. It used to be seen by the
    /// first only, and the leechers on the others never found us.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_public_hoard_announces_to_every_tier_by_default() {
        let a = recording_tracker(OPEN_BODY).await;
        let b = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("tiers-public");
        let hash = add(&mgr, "tierpub", &a.url);
        *state(&mgr, &hash).live_trackers.write() = vec![vec![a.url.clone()], vec![b.url.clone()]];
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        age_book(&mgr, &hash, 3600);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(a.queries().len(), 2);
        assert_eq!(b.queries().len(), 2, "every tier hears every announce");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Several tiers answer one pass: it comes back on the shortest wait any
    /// of them asked for, not on whichever answered last.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_tier_comes_back_on_the_shortest_interval() {
        const HALF_HOUR: &[u8] = b"d8:intervali1800e5:peers0:e";
        const HOUR: &[u8] = b"d8:intervali3600e5:peers0:e";
        let a = recording_tracker(HALF_HOUR).await;
        let b = recording_tracker(HOUR).await;
        let (mgr, root) = manager("tiers-shortest");
        let hash = add(&mgr, "tiershort", &a.url);
        *state(&mgr, &hash).live_trackers.write() = vec![vec![a.url.clone()], vec![b.url.clone()]];
        let (policy, breaker, cache) = parts();
        let out = run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(b.queries().len(), 1, "the hour tier answered too");
        assert_eq!(out.next_in, Duration::from_secs(1800));
        let _ = std::fs::remove_dir_all(root);
    }

    /// The pass that comes back early for one tracker does not cross
    /// another's `min interval`: that tracker waits it out, and its floor
    /// counts in the wait it asks for.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_tier_still_respects_each_trackers_min_interval() {
        const FLOORED: &[u8] = b"d8:intervali600e12:min intervali2400e5:peers0:e";
        const OPEN: &[u8] = b"d8:intervali1800e5:peers0:e";
        let a = recording_tracker(FLOORED).await;
        let b = recording_tracker(OPEN).await;
        let (mgr, root) = manager("tiers-floor");
        let hash = add(&mgr, "tierfloor", &a.url);
        *state(&mgr, &hash).live_trackers.write() = vec![vec![a.url.clone()], vec![b.url.clone()]];
        let (policy, breaker, cache) = parts();
        let out = run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(
            out.next_in,
            Duration::from_secs(1800),
            "600 s raised to its 2400 s floor, so the 1800 s tier is the shortest"
        );
        age_book(&mgr, &hash, 1800);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(a.queries().len(), 1, "inside its min interval: not asked");
        assert_eq!(b.queries().len(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Time passing for the trackers' own paces: every floor and answer moves
    /// `secs` into the past, as if the last pass had been that long ago.
    fn age_book(mgr: &Arc<TorrentManager>, hash: &str, secs: i64) {
        for slot in state(mgr, hash).announce_book.lock().unwrap().iter_mut() {
            slot.last_ok -= secs;
            slot.not_before -= secs;
        }
    }

    /// ⭐ BEP 21: a torrent that lacks only skipped files says `paused` in its
    /// periodic announces, with the real `left`, and asks for no crowd of
    /// peers. Wanted again, the file makes it an ordinary leecher.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_partial_seed_announces_paused() {
        use std::sync::atomic::Ordering;
        use typhon_engine::torrent::meta::TorrentStatus;
        let t = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("partial-paused");
        let mut bytes = b"d4:infod5:filesld6:lengthi16384e4:pathl1:aeed6:lengthi16384e4:pathl1:beee4:name4:pack12:piece lengthi16384e6:pieces40:".to_vec();
        bytes.extend_from_slice(&[7; 40]);
        bytes.extend_from_slice(b"ee");
        let (ih, _) = mgr
            .add_torrent_bytes(&bytes, "/tmp", false, false)
            .expect("parses");
        let hash = typhon_engine::torrent::hex_encode(&ih);
        let st = state(&mgr, &hash);
        *st.live_trackers.write() = vec![vec![t.url.clone()]];
        st.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        st.picker.get().unwrap().lock().unwrap().set_have(0);
        let skip = |prio| {
            mgr.update_download_order(&ih, |o| o.set_file_priority(1, 2, prio))
                .unwrap()
        };
        skip(0);
        assert!(st.is_partial_seed());
        let (policy, breaker, cache) = parts();

        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(param(&t.last(), "event").as_deref(), Some("started"));
        for _ in 0..2 {
            age_book(&mgr, &hash, 3600);
            run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
            let q = t.last();
            assert_eq!(param(&q, "event").as_deref(), Some("paused"), "{q}");
            assert_eq!(param(&q, "left").as_deref(), Some("16384"), "{q}");
            assert_ne!(param(&q, "numwant").as_deref(), Some("200"), "{q}");
        }

        skip(1);
        age_book(&mgr, &hash, 3600);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        let q = t.last();
        assert_eq!(param(&q, "event"), None, "it downloads again: {q}");
        assert_eq!(param(&q, "numwant").as_deref(), Some("200"), "{q}");
        assert_eq!(t.queries().len(), 4);
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ Each tracker keeps its own interval. A answers 60 s, B 1800 s: the
    /// pass A brings back a minute on asks A alone, and B waits its half hour.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_short_interval_does_not_re_announce_the_other_trackers() {
        const SHORT: &[u8] = b"d8:intervali60e5:peers0:e";
        const LONG: &[u8] = b"d8:intervali1800e5:peers0:e";
        let a = recording_tracker(SHORT).await;
        let b = recording_tracker(LONG).await;
        let (mgr, root) = manager("own-interval");
        let hash = add(&mgr, "ownint", &a.url);
        *state(&mgr, &hash).live_trackers.write() = vec![vec![a.url.clone()], vec![b.url.clone()]];
        let (policy, breaker, cache) = parts();
        let first = run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(first.next_in, Duration::from_secs(60), "A drives the pass");
        assert_eq!((a.queries().len(), b.queries().len()), (1, 1));
        age_book(&mgr, &hash, 60);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(a.queries().len(), 2, "A is due again");
        assert_eq!(b.queries().len(), 1, "B is not: it asked for half an hour");
        age_book(&mgr, &hash, 1740);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(b.queries().len(), 2, "B is due at its own interval");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A tracker left alone for its pace is asked at its own time. A answers
    /// 1700 s, B 1800 s: the pass A brings back at 1700 s comes back again for
    /// B at 1800 s, not at A's next one (3400 s, past what a tracker that
    /// forgets a peer after 45 min would keep).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tracker_skipped_for_its_pace_brings_the_next_pass_back_when_due() {
        const A: &[u8] = b"d8:intervali1700e5:peers0:e";
        const B: &[u8] = b"d8:intervali1800e5:peers0:e";
        let a = recording_tracker(A).await;
        let b = recording_tracker(B).await;
        let (mgr, root) = manager("pace-due");
        let hash = add(&mgr, "pacedue", &a.url);
        *state(&mgr, &hash).live_trackers.write() = vec![vec![a.url.clone()], vec![b.url.clone()]];
        let (policy, breaker, cache) = parts();
        let first = run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(first.next_in, Duration::from_secs(1700));
        age_book(&mgr, &hash, 1700);
        let second = run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!((a.queries().len(), b.queries().len()), (2, 1));
        let back = second.next_in.as_secs();
        assert!(
            (99..=101).contains(&back),
            "the next pass is B's turn, 100 s on, not A's 1700: {back} s"
        );
        age_book(&mgr, &hash, back as i64);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(b.queries().len(), 2, "B is asked at 1800 s");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A new forwarded port reaches every tracker at once, whatever its
    /// pace: the tracker would hand out the old one until its interval ended.
    /// Its `min interval` still holds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_port_change_re_announces_to_every_tracker() {
        const SHORT: &[u8] = b"d8:intervali60e5:peers0:e";
        const LONG: &[u8] = b"d8:intervali1800e5:peers0:e";
        const FLOORED: &[u8] = b"d8:intervali1800e12:min intervali900e5:peers0:e";
        let a = recording_tracker(SHORT).await;
        let b = recording_tracker(LONG).await;
        let c = recording_tracker(FLOORED).await;
        let (mgr, root) = manager("port-moves");
        let hash = add(&mgr, "portmoves", &a.url);
        *state(&mgr, &hash).live_trackers.write() = vec![
            vec![a.url.clone()],
            vec![b.url.clone()],
            vec![c.url.clone()],
        ];
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        age_book(&mgr, &hash, 60);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!((a.queries().len(), b.queries().len()), (2, 1), "same port");
        mgr.set_live_port(40123);
        age_book(&mgr, &hash, 60);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(b.queries().len(), 2, "the new port goes to B at once");
        assert_eq!(c.queries().len(), 1, "but not across C's min interval");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Every tier is announced to, but within one tier the first URL that
    /// answers still ends it (BEP 12): its other URLs are fail-overs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_tier_still_stops_at_the_first_url_of_a_tier_that_answers() {
        let a = recording_tracker(OPEN_BODY).await;
        let a2 = recording_tracker(OPEN_BODY).await;
        let b = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("tiers-inner");
        let hash = add(&mgr, "tierinner", &a.url);
        *state(&mgr, &hash).live_trackers.write() =
            vec![vec![a.url.clone(), a2.url.clone()], vec![b.url.clone()]];
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(a.queries().len(), 1);
        assert!(a2.queries().is_empty(), "the tier's fail-over is not asked");
        assert_eq!(b.queries().len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    /// The setting wins over the torrent's flag either way: `all` reaches the
    /// second tier of a private torrent, `first` stops a public one at the
    /// first.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn announce_tiers_all_and_first_override_the_private_flag() {
        for (tiers, private, second_tier_hears) in [
            (crate::announce::policy::AnnounceTiers::All, true, 1),
            (crate::announce::policy::AnnounceTiers::First, false, 0),
        ] {
            let a = recording_tracker(OPEN_BODY).await;
            let b = recording_tracker(OPEN_BODY).await;
            let (mgr, root) = manager(&format!("tiers-{tiers:?}"));
            let hash = add_with(&mgr, "tierset", &a.url, 1, private);
            *state(&mgr, &hash).live_trackers.write() =
                vec![vec![a.url.clone()], vec![b.url.clone()]];
            let (mut policy, breaker, cache) = parts();
            policy.tiers = tiers;
            run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
            assert_eq!(a.queries().len(), 1, "{tiers:?}");
            assert_eq!(b.queries().len(), second_tier_hears, "{tiers:?}");
            let _ = std::fs::remove_dir_all(root);
        }
    }

    /// ⭐ A fail-over tracker hears `started` first. It used to hear a
    /// periodic announce from a peer it had never registered.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_fail_over_tracker_hears_started_first() {
        let b = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("failover");
        let hash = add(&mgr, "fail", &b.url);
        *state(&mgr, &hash).live_trackers.write() = vec![
            vec!["http://127.0.0.1:1/announce".into()],
            vec![b.url.clone()],
        ];
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(param(&b.last(), "event").as_deref(), Some("started"));
        age_book(&mgr, &hash, 3600);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(param(&b.last(), "event"), None);
        let _ = std::fs::remove_dir_all(root);
    }

    /// BEP 3: a `tracker id` comes back as `trackerid` on the next announce.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tracker_id_is_echoed_on_the_next_announce() {
        const WITH_ID: &[u8] = b"d8:intervali1800e5:peers0:10:tracker id5:T-123e";
        let t = recording_tracker(WITH_ID).await;
        let (mgr, root) = manager("trackerid");
        let hash = add(&mgr, "tid", &t.url);
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(
            param(&t.last(), "trackerid"),
            None,
            "nothing to echo on the first one"
        );
        age_book(&mgr, &hash, 3600);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(param(&t.last(), "trackerid").as_deref(), Some("T-123"));
        let _ = std::fs::remove_dir_all(root);
    }

    /// BEP 31: `retry in: never` retires the tracker for the session.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bep31_never_means_never() {
        const NEVER: &[u8] = b"d14:failure reason14:client refused8:retry in5:nevere";
        let t = recording_tracker(NEVER).await;
        let (mgr, root) = manager("never");
        let hash = add(&mgr, "never", &t.url);
        let (policy, breaker, cache) = parts();
        for _ in 0..3 {
            run(&mgr, &policy, &breaker, &cache, Mode::Race, &hash).await;
        }
        assert_eq!(
            t.queries().len(),
            1,
            "asked once, told never, never asked again"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A tracker that answers every announce, on any path, with a bare HTTP
    /// status.
    async fn status_tracker(status: u16, retry_after: Option<&'static str>) -> Recording {
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let s2 = seen.clone();
        let app = axum::Router::new().fallback(
            move |axum::extract::RawQuery(q): axum::extract::RawQuery| {
                let s3 = s2.clone();
                async move {
                    s3.lock().unwrap().push(q.unwrap_or_default());
                    let mut r = axum::response::Response::new(axum::body::Body::empty());
                    *r.status_mut() = axum::http::StatusCode::from_u16(status).unwrap();
                    if let Some(v) = retry_after {
                        r.headers_mut().insert(
                            axum::http::header::RETRY_AFTER,
                            axum::http::HeaderValue::from_static(v),
                        );
                    }
                    r
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Recording {
            url: format!("http://{addr}/announce"),
            seen,
            _stop: tx,
        }
    }

    /// One tier of two URLs, one pass: how many requests the second received.
    async fn one_tier_two_urls(first: &str, second: &Recording, mode: Mode, tag: &str) -> usize {
        let (mgr, root) = manager(tag);
        let hash = add(&mgr, tag, first);
        *state(&mgr, &hash).live_trackers.write() =
            vec![vec![first.to_string(), second.url.clone()]];
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, mode, &hash).await;
        let _ = std::fs::remove_dir_all(root);
        second.queries().len()
    }

    /// A 429 is an answer: the tracker is up and asks us to wait. Its other
    /// names in the same tier often lead to the same server, so the pass does
    /// not go on to them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_429_ends_the_pass_for_its_tier() {
        for (mode, tag) in [(Mode::Hoard, "t429h"), (Mode::Race, "t429r")] {
            let first = status_tracker(429, Some("60")).await;
            let second = recording_tracker(OPEN_BODY).await;
            let reached = one_tier_two_urls(&first.url, &second, mode, tag).await;
            assert_eq!(
                first.queries().len(),
                1,
                "{tag}: the 429 tracker is asked once"
            );
            assert_eq!(reached, 0, "{tag}: the next URL of the tier is not tried");
        }
    }

    /// Any other failure still falls through to the next URL of the tier
    /// (BEP 12): a refused connection, a 503 without `Retry-After`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn other_failures_still_try_the_next_url_of_the_tier() {
        let second = recording_tracker(OPEN_BODY).await;
        let reached = one_tier_two_urls(
            "http://127.0.0.1:1/announce",
            &second,
            Mode::Race,
            "refused",
        )
        .await;
        assert_eq!(reached, 1, "connection refused: next URL tried");

        let first = status_tracker(503, None).await;
        let second = recording_tracker(OPEN_BODY).await;
        let reached = one_tier_two_urls(&first.url, &second, Mode::Race, "e503").await;
        assert_eq!(first.queries().len(), 1);
        assert_eq!(reached, 1, "503: next URL tried");
    }

    /// The pass stops at a 429 for periodic announces only: a departure owed
    /// to every tracker still reaches the next URL of the tier.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_429_does_not_hold_back_an_owed_stopped() {
        let first = status_tracker(429, Some("60")).await;
        let second = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("t429stop");
        let hash = add(&mgr, "t429stop", &first.url);
        *state(&mgr, &hash).live_trackers.write() =
            vec![vec![first.url.clone(), second.url.clone()]];
        let (policy, breaker, cache) = parts();
        {
            let st = state(&mgr, &hash);
            let mut book = st.announce_book.lock().unwrap();
            for url in [&first.url, &second.url] {
                book::slot_mut(&mut book, url).started = true;
            }
        }
        mgr.stop_torrent(&typhon_engine::torrent::hex_decode(&hash).unwrap())
            .unwrap();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(
            param(&second.last(), "event").as_deref(),
            Some("stopped"),
            "the departure owed to the second URL still goes out"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A tracker on `/announce`, whose server answers `status` and `body` on
    /// every other path.
    async fn tracker_with_other_paths(status: u16, body: &'static str) -> Recording {
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let s2 = seen.clone();
        let app = axum::Router::new()
            .route(
                "/announce",
                axum::routing::get(move |axum::extract::RawQuery(q): axum::extract::RawQuery| {
                    let s3 = s2.clone();
                    async move {
                        s3.lock().unwrap().push(q.unwrap_or_default());
                        OPEN_BODY.to_vec()
                    }
                }),
            )
            .fallback(
                move || async move { (axum::http::StatusCode::from_u16(status).unwrap(), body) },
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Recording {
            url: format!("http://{addr}/announce"),
            seen,
            _stop: tx,
        }
    }

    /// ⭐ Wrong paths on a tracker's server, listed by some torrents, are their
    /// own failures: the tracker is still announced to for every other one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wrong_paths_on_a_trackers_server_do_not_set_it_aside() {
        for (i, (status, body)) in [
            (404, ""),
            (403, "no"),
            (500, ""),
            (502, ""),
            (503, ""),
            (504, ""),
            (200, "<html>home</html>"),
        ]
        .into_iter()
        .enumerate()
        {
            let t = tracker_with_other_paths(status, body).await;
            let (mgr, root) = manager(&format!("paths{i}"));
            let (policy, breaker, cache) = parts();
            let base = t.url.trim_end_matches("announce").to_string();
            for name in ["wronga", "wrongb"] {
                let wrong = add(&mgr, name, &t.url);
                *state(&mgr, &wrong).live_trackers.write() =
                    (1..=5).map(|n| vec![format!("{base}x{n}")]).collect();
                run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &wrong).await;
            }
            let honest = add(&mgr, "honest", &t.url);
            run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &honest).await;
            assert_eq!(
                t.queries().len(),
                1,
                "{status} on five other paths: the tracker itself was not asked"
            );
            let _ = std::fs::remove_dir_all(root);
        }
    }

    /// A tracker whose own URL keeps failing is still set aside, by status as
    /// by silence: five torrents ask, the next ones do not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tracker_url_that_keeps_failing_is_set_aside() {
        for (status, tag) in [(503, "down503"), (404, "down404")] {
            let t = status_tracker(status, None).await;
            let (mgr, root) = manager(tag);
            let (policy, breaker, cache) = parts();
            for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
                let hash = add(&mgr, name, &t.url);
                run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
            }
            assert_eq!(t.queries().len(), 5, "{tag}");
            let _ = std::fs::remove_dir_all(root);
        }
    }

    /// ⭐ A tracker that answers no keeps the pace it would have alone: another
    /// tracker's short interval does not bring it an announce a minute.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_short_interval_does_not_re_announce_a_tracker_that_refuses() {
        const SHORT: &[u8] = b"d8:intervali60e5:peers0:e";
        const UNREG: &[u8] = b"d14:failure reason20:unregistered torrente";
        for (i, b) in [
            recording_tracker(UNREG).await,
            status_tracker(404, None).await,
        ]
        .into_iter()
        .enumerate()
        {
            let a = recording_tracker(SHORT).await;
            let (mgr, root) = manager(&format!("refuse-pace{i}"));
            let hash = add(&mgr, "refusepace", &a.url);
            *state(&mgr, &hash).live_trackers.write() =
                vec![vec![a.url.clone()], vec![b.url.clone()]];
            let (policy, breaker, cache) = parts();
            run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
            assert_eq!((a.queries().len(), b.queries().len()), (1, 1));
            age_book(&mgr, &hash, 60);
            run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
            assert_eq!(a.queries().len(), 2, "A is due again");
            assert_eq!(b.queries().len(), 1, "B said no a minute ago");
            // Due by the default interval, as when it is the only tracker.
            age_book(&mgr, &hash, 1740);
            run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
            assert_eq!(b.queries().len(), 2, "B is asked half an hour on");
            // A person's re-announce crosses it.
            announce_one(
                &mgr,
                &policy,
                &breaker,
                &cache,
                16371,
                Mode::Hoard,
                Job {
                    info_hash: hash.clone(),
                    first: false,
                    forced: true,
                },
            )
            .await;
            assert_eq!(b.queries().len(), 3, "forced");
            let _ = std::fs::remove_dir_all(root);
        }
    }

    /// ⭐ The same over IPv6 alone: the family that was refused is the one that
    /// waits, whichever it is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tracker_that_refuses_over_v6_alone_waits_too() {
        const SHORT: &[u8] = b"d8:intervali60e5:peers0:e";
        let Ok(listener) = tokio::net::TcpListener::bind("[::1]:0").await else {
            eprintln!("no IPv6 loopback here: nothing to test");
            return;
        };
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = asked.clone();
        let app = axum::Router::new().route(
            "/announce",
            axum::routing::get(move || {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { b"d14:failure reason20:unregistered torrente".to_vec() }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let asked = || asked.load(std::sync::atomic::Ordering::SeqCst);
        let refuses = format!("http://localhost:{port}/announce");

        let a = recording_tracker(SHORT).await;
        let (mgr, root) = manager("refuse-pace-v6");
        let hash = add(&mgr, "refusepacev6", &a.url);
        *state(&mgr, &hash).live_trackers.write() = vec![vec![a.url.clone()], vec![refuses]];
        let (mut policy, breaker, cache) = parts();
        policy.ip_modes.insert("localhost".into(), "v6".into());
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!((a.queries().len(), asked()), (1, 1));
        age_book(&mgr, &hash, 60);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(a.queries().len(), 2, "the first tracker is due again");
        assert_eq!(asked(), 1, "it said no a minute ago");
        age_book(&mgr, &hash, 1740);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(asked(), 2, "asked again half an hour on");
        server.abort();
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A tracker reached over IPv4 alone keeps its own time after a refusal:
    /// the IPv6 half, which never got through, was refused nothing and holds
    /// nothing back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refusal_over_v4_alone_keeps_the_trackers_own_interval() {
        const OPEN: &[u8] = b"d8:intervali300e5:peers0:e";
        const CLOSED: &[u8] = b"d14:failure reason6:closede";
        let (policy, breaker, cache) = parts();

        let t = scripted_tracker(&[OPEN, CLOSED]).await;
        let (mgr, root) = manager("refuse-v4-interval");
        let hash = add(&mgr, "refusev4a", &t.url);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        // A person's re-announce, ahead of time, is told no.
        let job = Job {
            info_hash: hash.clone(),
            first: false,
            forced: true,
        };
        let out = announce_one(&mgr, &policy, &breaker, &cache, 16371, Mode::Hoard, job).await;
        assert!(
            out.hosts.len() == 1 && !out.timed_out,
            "the tracker was asked"
        );
        let back = out.next_in.as_secs();
        assert!((290..=300).contains(&back), "back in {back} s, not 300");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ And the wait it asked for: a `completed` still owed goes out then.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_completed_throttled_over_v4_alone_goes_out_when_the_tracker_said() {
        let (policy, breaker, cache) = parts();
        let t = status_tracker(429, Some("60")).await;
        let (mgr, root) = manager("refuse-v4-completed");
        let hash = add(&mgr, "refusev4b", &t.url);
        let st = state(&mgr, &hash);
        {
            // Accepted a moment ago, for half an hour.
            let mut book = st.announce_book.lock().unwrap();
            let slot = book::slot_mut(&mut book, &t.url);
            slot.started = true;
            slot.last_ok = typhon_engine::torrent::meta::now_secs();
            slot.pace = 1800;
        }
        st.pending_announce_event.fetch_or(
            typhon_engine::torrent::meta::ANNOUNCE_EVENT_COMPLETED,
            std::sync::atomic::Ordering::Relaxed,
        );
        let out = run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(param(&t.last(), "event").as_deref(), Some("completed"));
        let back = out.next_in.as_secs();
        assert!((50..=60).contains(&back), "back in {back} s, not 60");
        for slot in st.announce_book.lock().unwrap().iter_mut() {
            slot.hint_until -= 60;
            slot.not_before -= 60;
        }
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(t.queries().len(), 2, "completed goes out a minute later");
        assert_eq!(param(&t.last(), "event").as_deref(), Some("completed"));
        let _ = std::fs::remove_dir_all(root);
    }

    /// While a tracker that had us refuses, the fail-over tier keeps being
    /// announced to at its own interval.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_fail_over_is_kept_while_the_first_tracker_refuses() {
        const SHORT: &[u8] = b"d8:intervali60e5:peers0:e";
        let first = scripted_tracker(&[OPEN_BODY, b"d14:failure reason6:closede"]).await;
        let second = recording_tracker(SHORT).await;
        let (mgr, root) = manager("refuse-failover");
        let hash = add_private(&mgr, "refusefail", &first.url);
        *state(&mgr, &hash).live_trackers.write() =
            vec![vec![first.url.clone()], vec![second.url.clone()]];
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(second.queries().len(), 0, "the first tier has us");
        age_book(&mgr, &hash, 1800);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(second.queries().len(), 1, "refused: fail over");
        age_book(&mgr, &hash, 60);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(second.queries().len(), 2, "the fail-over is due again");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A tracker that gives each torrent its own announce URL, and whose
    /// server is down behind its gateway: no URL fails five times, the server
    /// does. Any other status stays the business of the URL asked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_server_that_is_down_is_set_aside_whatever_the_url() {
        for (status, asked) in [
            (502, 5),
            (503, 5),
            (504, 5),
            (520, 5),
            (524, 5),
            (500, 8),
            (404, 8),
        ] {
            let t = status_tracker(status, None).await;
            let (mgr, root) = manager(&format!("own{status}"));
            let (policy, breaker, cache) = parts();
            for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
                let hash = add(&mgr, name, &t.url.replace("announce", name));
                run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
            }
            assert_eq!(t.queries().len(), asked, "{status}");
            let _ = std::fs::remove_dir_all(root);
        }
    }

    /// ⭐ One URL that answers 503, however many torrents insist on it, does not
    /// set aside the server that answers the others.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_url_that_is_down_does_not_set_its_server_aside() {
        let t = tracker_with_other_paths(503, "").await;
        let (mgr, root) = manager("oneurl503");
        let (policy, breaker, cache) = parts();
        for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
            let hash = add(&mgr, name, &t.url.replace("announce", "x"));
            run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        }
        let honest = add(&mgr, "honest", &t.url);
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &honest).await;
        assert_eq!(t.queries().len(), 1, "the tracker itself was not asked");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Nothing is said while the data is being checked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_torrent_being_checked_says_nothing() {
        use typhon_engine::torrent::meta::TorrentStatus;
        let t = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("checking");
        let hash = add(&mgr, "chk", &t.url);
        state(&mgr, &hash).status.store(
            TorrentStatus::Checking as u8,
            std::sync::atomic::Ordering::Relaxed,
        );
        let (policy, breaker, cache) = parts();
        let out = run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert!(t.queries().is_empty());
        assert!(!out.gone, "it is looked at again once the check is over");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A torrent whose data vanished cannot serve a piece: it leaves the swarm
    /// with `stopped` and stays silent until a recheck brings it back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_torrent_whose_data_is_gone_leaves_the_swarm() {
        let t = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("error");
        let hash = add(&mgr, "err", &t.url);
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        state(&mgr, &hash).mark_error("No such file or directory");
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(param(&t.last(), "event").as_deref(), Some("stopped"));
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(t.queries().len(), 2, "silent until the data is back");
        let _ = std::fs::remove_dir_all(root);
    }

    /// The list announced to is the live one: a tracker edited at runtime is
    /// what the next announce reaches, not what the .torrent said.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_edited_tracker_list_is_the_one_announced_to() {
        let t = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("edited");
        let (ih, _) = mgr
            .add_torrent_bytes(
                &torrent_bytes("edit", "http://127.0.0.1:1/announce"),
                &seed_dir("edit"),
                false,
                true,
            )
            .expect("parses");
        let hash = typhon_engine::torrent::hex_encode(&ih);
        *state(&mgr, &hash).live_trackers.write() = vec![vec![t.url.clone()]];
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(t.queries().len(), 1, "the edited list is the list");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A UDP tracker in a test: answers `connect`, records every announce and
    /// answers it with the given interval.
    async fn udp_tracker(
        interval: u32,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>) {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = sock.local_addr().unwrap().port();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            while let Ok((n, from)) = sock.recv_from(&mut buf).await {
                let p = buf[..n].to_vec();
                let tx = p[12..16].to_vec();
                let mut r = Vec::new();
                if n == 16 {
                    r.extend_from_slice(&0u32.to_be_bytes());
                    r.extend_from_slice(&tx);
                    r.extend_from_slice(&7u64.to_be_bytes());
                } else {
                    log.lock().unwrap().push(p);
                    r.extend_from_slice(&1u32.to_be_bytes());
                    r.extend_from_slice(&tx);
                    r.extend_from_slice(&interval.to_be_bytes());
                    r.extend_from_slice(&0u32.to_be_bytes());
                    r.extend_from_slice(&5u32.to_be_bytes());
                }
                let _ = sock.send_to(&r, from).await;
            }
        });
        (format!("udp://127.0.0.1:{port}/announce"), seen)
    }

    /// ⭐ A `udp://` tracker in a torrent is announced to over BEP 15, with the
    /// values the HTTP URL would have carried: the torrent, our port, the
    /// `started` it is owed. And the tracker's answer counts like an HTTP one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_udp_tracker_is_announced_to_over_bep_15() {
        let (url, seen) = udp_tracker(1234).await;
        let (mgr, root) = manager("udp");
        let hash = add(&mgr, "udpone", &url);
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;

        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 1, "one announce");
        let p = &got[0];
        assert_eq!(
            typhon_engine::torrent::hex_encode(&p[16..36].try_into().unwrap()),
            hash
        );
        assert_eq!(&p[80..84], &2u32.to_be_bytes(), "started");
        assert_eq!(&p[96..98], &16371u16.to_be_bytes(), "our listen port");
        assert_eq!(
            &p[98..],
            &[&[0x2u8, 9][..], b"/announce"].concat()[..],
            "the path, as BEP 41 URL data"
        );
        assert_eq!(
            cache.get(&parse_hex(&hash).unwrap()).map(|e| e.complete),
            Some(5),
            "the swarm count is recorded like an HTTP one"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ After a rebind (gluetun's rotation), the tracker is told the NEW
    /// port. The runner started with the configured one, and 4.3 kept sending
    /// it: peers dialled a port nothing listened on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_announce_follows_a_rebound_listen_port() {
        let (url, seen) = udp_tracker(1234).await;
        let (mgr, root) = manager("udprebind");
        let hash = add(&mgr, "udprebind", &url);
        // What the listener does once the new port is bound (`peer::listen`).
        mgr.set_live_port(40123);
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert_eq!(
            &got[0][96..98],
            &40123u16.to_be_bytes(),
            "the port the listener moved to"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ Behind a translating NAT (NAT-PMP through a VPN), the tracker is told
    /// the EXTERNAL port while the listener stays on its own. Proton sends
    /// public 45133 to our 16171; announcing 16171 -- or moving the listener
    /// to 45133 -- leaves every peer dialling a port that leads nowhere.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn behind_a_translating_nat_the_external_port_is_announced() {
        let (url, seen) = udp_tracker(1234).await;
        let (mgr, root) = manager("udpnat");
        let hash = add(&mgr, "udpnat", &url);
        mgr.set_live_port(16171);
        mgr.set_external_port(45133);
        assert_eq!(mgr.listen_port_now(1), 16171, "the listener does not move");
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert_eq!(
            &got[0][96..98],
            &45133u16.to_be_bytes(),
            "the port the outside reaches us on"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// While the forwarded port is unknown, not a packet leaves.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nothing_is_announced_while_the_port_is_pending() {
        let (url, seen) = udp_tracker(1234).await;
        let (mgr, root) = manager("udppending");
        let hash = add(&mgr, "udppending", &url);
        mgr.set_port_pending(true);
        let (policy, breaker, cache) = parts();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            seen.lock().unwrap().is_empty(),
            "held until the port is known"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// Switched off for the engine, a UDP tracker is not contacted at all.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_udp_tracker_is_left_alone_when_the_engine_says_so() {
        let (url, seen) = udp_tracker(1234).await;
        let (mgr, root) = manager("udpoff");
        let hash = add(&mgr, "udpoff", &url);
        let (mut policy, breaker, cache) = parts();
        policy.skip_udp = true;
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(seen.lock().unwrap().is_empty(), "not a single packet");
        let _ = std::fs::remove_dir_all(root);
    }

    /// What one tracker heard, as (event, peer_id), in order.
    fn heard(t: &Recording) -> Vec<(Option<String>, String)> {
        t.queries()
            .iter()
            .map(|q| (param(q, "event"), param(q, "peer_id").unwrap_or_default()))
            .collect()
    }

    /// ⭐ A torrent from before per-torrent peer ids presents its own id from
    /// the `started` its restart sends anyway: one announce, no `stopped` as
    /// the engine's id, no extra `started`. Its record then carries the id,
    /// and after a second restart it is the same peer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_old_torrent_presents_its_own_id_from_the_startup_started() {
        const ENGINE: &str = "-HY4P00-engine000001";
        let a = recording_tracker(OPEN_BODY).await;
        let b = recording_tracker(OPEN_BODY).await;
        let (src, root) = manager("pid-old-src");
        let hash = add(&src, "pidold", &a.url);
        *state(&src, &hash).live_trackers.write() = vec![vec![a.url.clone()], vec![b.url.clone()]];
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let mut rd = src.export_state(&ih).expect("exported");
        // A record written before per-torrent peer ids.
        rd.peer_id_tail.clear();
        let (mgr, root2) = manager("pid-old");
        mgr.import_state_bytes(&rd, &torrent_bytes("pidold", &a.url))
            .expect("adopted");
        assert!(
            !state(&mgr, &hash).has_own_peer_id(),
            "the old record has no id of its own"
        );
        let (mut policy, breaker, cache) = parts();
        policy.peer_id = ENGINE.into();

        // The session the restart opens: one `started`, as the torrent's own id.
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        let first = heard(&a);
        assert_eq!(first.len(), 1, "one announce, as any restart: {first:?}");
        let own = first[0].1.clone();
        assert_eq!(first[0].0.as_deref(), Some("started"));
        assert_ne!(own, ENGINE, "not the engine's id");
        assert_eq!(own.len(), 20, "{own}");
        assert_eq!(&own[..8], &ENGINE[..8], "under the client's fingerprint");
        assert_eq!(heard(&b), vec![(Some("started".into()), own.clone())]);

        // Not due yet: nothing more is announced.
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        assert_eq!(a.queries().len(), 1, "no extra announce");
        assert_eq!(b.queries().len(), 1, "no extra announce");

        // The record carries the id; a second restart presents the same one.
        let saved = mgr.export_state(&ih).expect("exported");
        assert_eq!(saved.peer_id_tail, own[8..], "the id is in the record");
        let (again, root3) = manager("pid-old-again");
        again
            .import_state_bytes(&saved, &torrent_bytes("pidold", &a.url))
            .expect("adopted");
        run(&again, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
        for t in [&a, &b] {
            assert_eq!(
                heard(t),
                vec![
                    (Some("started".into()), own.clone()),
                    (Some("started".into()), own.clone()),
                ],
                "the same peer after the second restart"
            );
        }
        for r in [root, root2, root3] {
            let _ = std::fs::remove_dir_all(r);
        }
    }

    /// A peer that serves `dict` over BEP 9 and notes the peer ids it was
    /// dialled with.
    async fn metadata_peer(
        dict: Vec<u8>,
        info_hash: [u8; 20],
    ) -> (std::net::SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use typhon_engine::peer::extension as ext;
        fn extended(id: u8, payload: &[u8]) -> Vec<u8> {
            let mut m = (payload.len() as u32 + 2).to_be_bytes().to_vec();
            m.extend_from_slice(&[20, id]);
            m.extend_from_slice(payload);
            m
        }
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = l.accept().await {
                let mut hs = [0u8; 68];
                if c.read_exact(&mut hs).await.is_err() {
                    continue;
                }
                log.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&hs[48..]).into_owned());
                let mut out = typhon_engine::peer::handshake::build_handshake(
                    &info_hash,
                    b"-XX0001-abcdefghijkl",
                )
                .to_vec();
                let offer =
                    ext::build_extension_handshake(6881, Some(dict.len()), &ext::DEFAULT_POLICY);
                out.extend(extended(0, &offer));
                let block = ext::build_metadata_data(0, dict.len(), &dict);
                let _ = c.write_all(&out).await;
                // The data only once it is asked for: the client's extension
                // handshake, then its request.
                for _ in 0..2 {
                    let mut len = [0u8; 4];
                    if c.read_exact(&mut len).await.is_err() {
                        break;
                    }
                    let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
                    let _ = c.read_exact(&mut body).await;
                }
                let _ = c
                    .write_all(&extended(ext::OUR_UT_METADATA_ID, &block))
                    .await;
                let mut rest = Vec::new();
                let _ = c.read_to_end(&mut rest).await;
            }
        });
        (addr, seen)
    }

    /// ⭐ A magnet and the torrent it becomes are one client to the tracker:
    /// the resolution's `started` and `stopped`, then the torrent's `started`,
    /// carry one peer id and one key, and so does the metadata handshake.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_magnet_and_its_torrent_announce_one_peer_id_and_key() {
        use typhon_engine::magnet::JobState;
        let t = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("pid-magnet");
        let bytes = torrent_bytes("pidmagnet", &t.url);
        let ih = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes)
            .unwrap()
            .info_hash;
        let at = bytes.windows(6).position(|w| w == b"4:info").unwrap() + 6;
        let dict = bytes[at..bytes.len() - 1].to_vec();
        let (peer, dialled) = metadata_peer(dict.clone(), ih).await;
        // The tracker is on loopback.
        let cfg: typhon_engine::config::EngineConfig =
            toml::from_str("tracker_refuse_internal = false").unwrap();
        let engine_id = cfg.resolved_bindings()[0].peer_id;

        let jobs = mgr.magnet();
        assert!(jobs.start(ih, vec![t.url.clone()], vec![peer], &cfg, None, None));
        let mut got = None;
        for _ in 0..200 {
            match jobs.state_of(&ih) {
                Some(JobState::Done(d)) => {
                    got = Some(d);
                    break;
                }
                Some(JobState::Failed(e)) => panic!("not resolved: {e}"),
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
        assert_eq!(got.expect("resolved"), dict);
        jobs.forget(&ih);

        let hash = add(&mgr, "pidmagnet", &t.url);
        assert_eq!(hash, typhon_engine::torrent::hex_encode(&ih));
        let (mut policy, breaker, cache) = parts();
        policy.peer_id = String::from_utf8_lossy(&engine_id).into_owned();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;

        let events = heard(&t);
        let own = events[0].1.clone();
        assert_eq!(
            events,
            ["started", "stopped", "started"].map(|e| (Some(e.to_string()), own.clone())),
            "one client from the magnet to the torrent"
        );
        assert_ne!(own, policy.peer_id, "not the engine's id");
        let keys: Vec<_> = t.queries().iter().map(|q| param(q, "key")).collect();
        assert!(keys[0].is_some());
        assert!(keys.iter().all(|k| *k == keys[0]), "one key: {keys:?}");
        assert_eq!(*dialled.lock().unwrap(), vec![own], "the peer sees it too");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Two torrents, two peer ids, both under the engine's fingerprint, and
    /// each tracker is told the id of the torrent it is announced for.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_torrents_announce_two_peer_ids() {
        let t = recording_tracker(OPEN_BODY).await;
        let (mgr, root) = manager("pid-two");
        let one = add(&mgr, "pidone", &t.url);
        let two = add(&mgr, "pidtwo", &t.url);
        let (mut policy, breaker, cache) = parts();
        policy.peer_id = "-HY4P00-engine000002".into();
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &one).await;
        run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &two).await;
        let ids: Vec<String> = heard(&t).into_iter().map(|(_, id)| id).collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1], "one id per torrent");
        for id in &ids {
            assert_eq!(id.len(), 20, "{id}");
            assert!(id.starts_with("-HY4P00-"), "{id}");
            assert_ne!(id, "-HY4P00-engine000002", "not the engine's id");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// `complete` and `incomplete` are optional: an answer without them says
    /// nothing about the swarm, and an answer with zeros says it is empty.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_answer_without_counts_measures_no_swarm() {
        const EMPTY: &[u8] = b"d8:completei0e10:incompletei0e8:intervali1800e5:peers0:e";
        const NO_SEEDS: &[u8] = b"d10:incompletei2e8:intervali1800e5:peers0:e";
        const NEGATIVE: &[u8] = b"d8:completei-1e10:incompletei2e8:intervali1800e5:peers0:e";
        for (n, (body, known)) in [
            (OPEN_BODY, false),
            (NO_SEEDS, false),
            (NEGATIVE, false),
            (EMPTY, true),
        ]
        .into_iter()
        .enumerate()
        {
            let t = recording_tracker(body).await;
            let (mgr, root) = manager(&format!("counts-{n}"));
            let hash = add(&mgr, "counted", &t.url);
            let (policy, breaker, cache) = parts();
            run(&mgr, &policy, &breaker, &cache, Mode::Hoard, &hash).await;
            let st = state(&mgr, &hash);
            assert!(
                st.last_announce_ok
                    .load(std::sync::atomic::Ordering::Relaxed),
                "answered"
            );
            assert_eq!(
                st.scrape_known.load(std::sync::atomic::Ordering::Relaxed),
                known,
                "{}",
                String::from_utf8_lossy(body)
            );
            let _ = std::fs::remove_dir_all(root);
        }
    }
}
