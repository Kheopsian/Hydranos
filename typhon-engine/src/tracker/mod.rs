pub mod dial_backoff;
pub mod dial_limiter;
pub mod http;
pub mod scrape;
pub mod udp;

/// Whether `s` looks like a key: alphanumeric (plus `-` and `_`), at least 16
/// characters with at least one digit and one letter, so `announce`,
/// `announce.php` and compound words like `public-tracker-announce` never
/// qualify.
pub fn looks_like_key(s: &str) -> bool {
    s.len() >= 16
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && s.bytes().any(|b| b.is_ascii_digit())
        && s.bytes().any(|b| b.is_ascii_alphabetic())
}

/// Whether the URL itself puts a key on a plain-text connection: an `http://`
/// or `udp://` URL (BEP 41 sends a UDP tracker's path and query as they are)
/// that `carries_key`.
/// A passkey configured for the host is not in the URL, so it is not seen here.
pub fn carries_key_in_clear(tracker_url: &str) -> bool {
    tracker_url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("udp")
    }) && carries_key(tracker_url)
}

/// Whether the host a tracker URL WRITES is `localhost` or an internal address
/// (loopback, private, link-local, CGNAT, unique-local). A name is not resolved:
/// only what is written is judged.
pub fn names_internal_address(tracker_url: &str) -> bool {
    url::Url::parse(tracker_url.trim())
        .ok()
        .and_then(|u| u.host_str().map(crate::webseed::is_internal_host))
        .unwrap_or(false)
}

/// Whether a tracker URL, of any scheme, holds a key: a path segment that looks
/// like one (anywhere in the path), or a query parameter whose value looks like
/// one (the name does not matter).
pub fn carries_key(tracker_url: &str) -> bool {
    let Some((_, rest)) = tracker_url.split_once("://") else {
        return false;
    };
    let (base, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = base.split_once('/').map(|(_, p)| p).unwrap_or("");
    path.split('/').any(looks_like_key)
        || query
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .any(|(_, v)| looks_like_key(v))
}

use librqbit_utp::UtpSocketUdp;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

use crate::disk::DiskManager;
use crate::torrent::meta::TorrentState;
use dial_backoff::Pause;

pub static DIAL_ATTEMPTED: AtomicU64 = AtomicU64::new(0);
/// Dials where the TCP connect succeeded but the peer never sent its half of
/// the handshake. Before 4.4.3 these parked forever: `handshake.rs` has no
/// timeout of its own, so `read_exact` waited on a socket that stayed
/// ESTABLISHED for the life of the process. Measured on production 2026-09-08:
/// 3960 such sockets to a single peer, each showing bytes_sent:68 (our
/// handshake, nothing more) and no traffic for 47 minutes. The inbound path was
/// bounded long ago -- see HS_TIMEOUT in peer/mod.rs, whose comment describes
/// this same failure from the other direction -- but the dial path never was.
pub static DIAL_HS_TIMED_OUT: AtomicU64 = AtomicU64::new(0);
pub static DIAL_TCP_OK: AtomicU64 = AtomicU64::new(0);
pub static DIAL_TCP_FAIL: AtomicU64 = AtomicU64::new(0);
pub static DIAL_UTP_OK: AtomicU64 = AtomicU64::new(0);
pub static DIAL_UTP_FAIL: AtomicU64 = AtomicU64::new(0);
pub static DIAL_UTP_FAIL_TIMEOUT: AtomicU64 = AtomicU64::new(0);
pub static DIAL_UTP_FAIL_ERROR: AtomicU64 = AtomicU64::new(0);
// Split error by cause (2026-04-17 investigation)
pub static DIAL_UTP_ERR_TOO_MANY: AtomicU64 = AtomicU64::new(0);
pub static DIAL_UTP_ERR_SEND_SYN: AtomicU64 = AtomicU64::new(0);
pub static DIAL_UTP_ERR_DISPATCHER: AtomicU64 = AtomicU64::new(0);
pub static DIAL_UTP_ERR_OTHER: AtomicU64 = AtomicU64::new(0);
// Dedup in-flight uTP dials per addr. librqbit-utp 0.7 has MAX_CONNECTING_PER_ADDR=4
// and silently drops the requester tx when exceeded → DispatcherDead on receiver.
// With 13k torrents, popular peers get 10+ concurrent dials across torrents → pileup.
pub static DIAL_UTP_SKIPPED_INFLIGHT: AtomicU64 = AtomicU64::new(0);
/// uTP dials in flight, so the same peer is not dialled twice at once.
///
/// Process-wide on purpose, and the one global here that stays: it is keyed by
/// peer ADDRESS, and the uTP socket is bound once per process on a single UDP
/// port. Two engines dialling one address really would share that socket, so
/// the dedup has to span them.
static UTP_INFLIGHT: std::sync::OnceLock<dashmap::DashSet<std::net::SocketAddr>> =
    std::sync::OnceLock::new();
fn utp_inflight() -> &'static dashmap::DashSet<std::net::SocketAddr> {
    UTP_INFLIGHT.get_or_init(dashmap::DashSet::new)
}
struct UtpInflightGuard(std::net::SocketAddr);
impl Drop for UtpInflightGuard {
    fn drop(&mut self) {
        utp_inflight().remove(&self.0);
    }
}

// Dedup dial_peer tasks per (info_hash, addr). Tracker/DHT/PEX can all queue
// the same peer addr for the same torrent concurrently → multiple dial_peer
// tasks race, wasting tokio tasks + CPU. Also skip if addr already connected.
pub static DIAL_SKIPPED_INFLIGHT: AtomicU64 = AtomicU64::new(0);
pub static DIAL_SKIPPED_CONNECTED: AtomicU64 = AtomicU64::new(0);
pub static DIAL_SKIPPED_SELF: AtomicU64 = AtomicU64::new(0);
/// Dials not made because the same (info_hash, addr) failed recently and is
/// still inside its backoff (`dial_backoff::DIAL_BACKOFF`).
pub static DIAL_SKIPPED_BACKOFF: AtomicU64 = AtomicU64::new(0);

/// Self-dial filter. Tracker can hand us back our own public IP (VPS egress)
/// as a "peer" — we'd loop back through haproxy and handshake ourselves. Set
/// `TYPHON_SELF_IPS=ip1,ip2,...` (comma-separated v4 or v6) to skip those.
/// Only skips when addr.port() == listen_port — cross-engine dials between
/// hoard (16172) and race (16171) via public IP are still allowed.
// Self-IP set for the pre-dial fast-path. RwLock (not OnceLock) so Go can push
// the CURRENT public IP at runtime (set_self_ips RPC) instead of relying on a
// hard-coded TYPHON_SELF_IPS that goes stale when the ISP lease changes. This is
// only an optimisation to skip the wasted connect; correctness is guaranteed by
// the peer_id self-check in handshake::outgoing regardless of this list.
/// Our own addresses, never to be dialled.
///
/// Process-wide, and correct that way even with two engines: an address that
/// belongs to either engine belongs to this host, and skipping it is the safe
/// direction. A per-engine split would let race dial an address that is hoard's
/// tunnel -- a self-dial that costs a connection slot and finds nothing.
static SELF_IPS: std::sync::RwLock<Vec<std::net::IpAddr>> = std::sync::RwLock::new(Vec::new());

/// Replace the self-IP set (called at startup from env seed, then at runtime by
/// Go via the set_self_ips RPC with the observed public IP).
pub fn set_self_ips(ips: Vec<std::net::IpAddr>) {
    eprintln!("[tracker] self-dial filter set to {:?}", ips);
    *SELF_IPS.write().unwrap() = ips;
}

/// Addresses this host holds, discovered by the engine itself rather than
/// pushed in. An agent that knows its own exit addresses can never dial
/// itself, whatever the control plane does or fails to do.
///
/// This exists because the pushed set alone was not enough: production ran
/// with only the public IPv4 in `SELF_IPS`, so every v6 address we hold was
/// invisible to the filter, and the hoard dialled its own listener 7342 times.
/// The push is now a supplement (it carries the public address seen from
/// outside, which we cannot observe locally), no longer the only source.
static OWN_IPS: std::sync::RwLock<Vec<std::net::IpAddr>> = std::sync::RwLock::new(Vec::new());

/// Re-reads this host's own IPv6 addresses.
///
/// v6 only, on purpose: local v4 addresses are RFC1918, never routable and
/// never handed back by a tracker as a peer, so enumerating them would add
/// entries that can never match. Every global v6 address, by contrast, is
/// routable and can come back to us in a peer list.
///
/// Link-local and loopback are skipped -- a swarm cannot reach us on either,
/// so they cannot appear as a peer address.
#[cfg(target_os = "linux")]
pub fn refresh_own_ips() {
    let Ok(raw) = std::fs::read_to_string("/proc/net/if_inet6") else {
        return;
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        let mut f = line.split_whitespace();
        let (Some(hex), Some(_idx), Some(_plen), Some(scope)) =
            (f.next(), f.next(), f.next(), f.next())
        else {
            continue;
        };
        // scope 0x00 = global. 0x20 link-local, 0x10 host: both unreachable
        // from a swarm, so they can never show up as a peer.
        if scope != "00" {
            continue;
        }
        if hex.len() != 32 {
            continue;
        }
        let mut octets = [0u8; 16];
        let mut ok = true;
        for i in 0..16 {
            match u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16) {
                Ok(b) => octets[i] = b,
                Err(_) => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            out.push(std::net::IpAddr::V6(std::net::Ipv6Addr::from(octets)));
        }
    }
    out.sort();
    out.dedup();
    let changed = *OWN_IPS.read().unwrap() != out;
    if changed {
        eprintln!("[tracker] own addresses: {} discovered", out.len());
        *OWN_IPS.write().unwrap() = out;
    }
}

/// No `/proc` outside Linux; the Windows agent keeps relying on the pushed set.
#[cfg(not(target_os = "linux"))]
pub fn refresh_own_ips() {}

/// The pushed set and the discovered set, for diagnostics.
pub fn self_ip_sets() -> (Vec<String>, Vec<String>) {
    (
        SELF_IPS
            .read()
            .unwrap()
            .iter()
            .map(|i| i.to_string())
            .collect(),
        OWN_IPS
            .read()
            .unwrap()
            .iter()
            .map(|i| i.to_string())
            .collect(),
    )
}

/// Seed the self-IP set from the TYPHON_SELF_IPS env (comma-separated).
pub fn seed_self_ips_from_env() {
    let raw = std::env::var("TYPHON_SELF_IPS").unwrap_or_default();
    let v: Vec<std::net::IpAddr> = raw
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<std::net::IpAddr>().ok())
        .collect();
    if !v.is_empty() {
        set_self_ips(v);
    }
}
fn is_self_dial(addr: std::net::SocketAddr, listen_port: u16) -> bool {
    if addr.port() != listen_port {
        return false;
    }
    is_self_ip(addr.ip())
}

/// Port-agnostic self-IP check. Used by peer/mod.rs to reject incoming
/// connections whose source is ourselves (SOCKS5 loopback, styx netns
/// outbound SNAT, etc.). Source port is ephemeral on inbound so we can't
/// reuse is_self_dial.
pub fn is_self_ip(ip: std::net::IpAddr) -> bool {
    // Normalize IPv4-mapped v6 (::ffff:a.b.c.d) so we compare against raw v4.
    let target = match ip {
        std::net::IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(std::net::IpAddr::V4)
            .unwrap_or(std::net::IpAddr::V6(v6)),
        v4 => v4,
    };
    if SELF_IPS.read().unwrap().contains(&target) {
        return true;
    }
    OWN_IPS.read().unwrap().contains(&target)
}
static DIAL_INFLIGHT: std::sync::OnceLock<dashmap::DashSet<([u8; 20], std::net::SocketAddr)>> =
    std::sync::OnceLock::new();
fn dial_inflight() -> &'static dashmap::DashSet<([u8; 20], std::net::SocketAddr)> {
    DIAL_INFLIGHT.get_or_init(dashmap::DashSet::new)
}
struct DialInflightGuard(([u8; 20], std::net::SocketAddr));
impl Drop for DialInflightGuard {
    fn drop(&mut self) {
        dial_inflight().remove(&self.0);
    }
}

/// Whether a queued dial would be refused anyway: the peer is already
/// connected on this torrent, or another dial to it is in flight. Counted
/// under the same `DIAL_SKIPPED_*` counters as `dial_peer`'s own checks; a
/// dial is skipped by one or the other, never both.
///
/// The dial queue asks this before taking a pacing slot. Re-announces mostly
/// return peers we already hold, and each one used to cost a slot of
/// `max_dials_per_sec` only for `dial_peer` to drop it.
fn dial_is_redundant(addr: std::net::SocketAddr, torrent: &TorrentState, traced: bool) -> bool {
    // Also a peer that dialled us: it sits under an ephemeral port, and its
    // listen port is where this dial would go.
    if torrent.peers.contains_key(&addr) || torrent.peers.has_listen_addr(&addr) {
        DIAL_SKIPPED_CONNECTED.fetch_add(1, AtomicOrdering::Relaxed);
        if traced {
            info!("[dialtrace] {} SKIPPED already connected", addr);
        }
        return true;
    }
    if dial_inflight().contains(&(torrent.info_hash, addr)) {
        DIAL_SKIPPED_INFLIGHT.fetch_add(1, AtomicOrdering::Relaxed);
        if traced {
            info!("[dialtrace] {} SKIPPED inflight", addr);
        }
        return true;
    }
    false
}

/// How a `dial_peer` call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialOutcome {
    /// Not dialled: self-dial, already connected, or already in flight.
    Skipped,
    /// Dialled, and no transport or handshake succeeded.
    Failed,
    /// A session ran, and has ended. `peer_was_seed`: the peer held every
    /// piece by then.
    SessionEnded { peer_was_seed: bool },
}

pub static DIAL_HANDSHAKE_OK: AtomicU64 = AtomicU64::new(0);
pub static DIAL_HANDSHAKE_FAIL: AtomicU64 = AtomicU64::new(0);

// Outcome breakdown for the two legs of `open()`. It dials plaintext first and
// only then falls back to MSE, so a peer that *requires* encryption always
// burns one failed plaintext handshake before the MSE attempt. Without the
// split, `dial_handshake_fail` lumps "swarm is encryption-only" together with
// "MSE fallback is broken" — the pair below is what tells them apart.
pub static DIAL_PLAIN_OK: AtomicU64 = AtomicU64::new(0);
pub static DIAL_PLAIN_FAIL: AtomicU64 = AtomicU64::new(0);
pub static DIAL_MSE_ATTEMPTED: AtomicU64 = AtomicU64::new(0);
pub static DIAL_MSE_OK: AtomicU64 = AtomicU64::new(0);
pub static DIAL_MSE_FAIL: AtomicU64 = AtomicU64::new(0);
/// block_mse instrumentation: inbound MSE handshakes refused, outbound MSE
/// fallbacks skipped, and live encrypted sessions closed by a flag flip.
pub static MSE_INBOUND_REFUSED: AtomicU64 = AtomicU64::new(0);
pub static MSE_OUTBOUND_SKIPPED: AtomicU64 = AtomicU64::new(0);
pub static MSE_SESSIONS_DROPPED: AtomicU64 = AtomicU64::new(0);
// Queue accounting: `enqueue_dial` is fire-and-forget, so a peer that never
// reaches a dial worker would otherwise leave no trace at all.
pub static DIAL_ENQUEUED: AtomicU64 = AtomicU64::new(0);
pub static DIAL_ENQUEUE_DROPPED: AtomicU64 = AtomicU64::new(0);
/// Dials dropped because their engine's queue was full (`DIAL_QUEUE_CAP`), or
/// so nearly that the room left is kept for other torrents.
/// Also counted in `DIAL_ENQUEUE_DROPPED`.
pub static DIAL_QUEUE_FULL: AtomicU64 = AtomicU64::new(0);

/// How many dials an engine's queue holds. The consumer drains it at the
/// pacer's rate (50/s by default); peers arriving faster than that from
/// trackers, PEX, DHT or hole-punch are dropped here rather than held, each
/// with its torrent, until memory runs out. A dropped peer is handed back by
/// the next announce.
pub const DIAL_QUEUE_CAP: usize = 4096;

/// Most dials the consumer takes off the queue at once to put in BEP 40 order.
const DIAL_BATCH: usize = 256;

/// A dial that failed is remembered. A session that ran and ended, a
/// duplicate dropped at its start included, is not the peer's fault, and a
/// download dials such a peer again at once, as does a seed for a peer that
/// still wants pieces from it. A seed leaves another seed alone for a while:
/// the DHT names it again every minute, and it has nothing to take from us.
fn pause_after(outcome: DialOutcome, seeding: bool) -> Option<Pause> {
    match outcome {
        DialOutcome::Failed => Some(Pause::Failed),
        DialOutcome::SessionEnded { peer_was_seed } => {
            (seeding && peer_was_seed).then_some(Pause::NothingToTake)
        }
        DialOutcome::Skipped => None,
    }
}

/// Whether a recorded pause still keeps the torrent from dialling the peer. A
/// seed left alone by a torrent that only served is wanted again as soon as
/// the torrent may download: seed-only lifted, or a recheck that found pieces
/// missing.
fn pause_holds(pause: Option<Pause>, t: &TorrentState) -> bool {
    match pause {
        None => false,
        Some(Pause::Failed) => true,
        Some(Pause::NothingToTake) => is_only_seeding(t),
    }
}

/// Whether the torrent only serves now: complete (by its status, which a
/// recheck that found pieces missing has taken it out of) or seed-only,
/// whatever it holds, and neither stopped nor removed, which end a session
/// themselves and dial their peers again when started or added back.
fn is_only_seeding(t: &TorrentState) -> bool {
    (t.status.load(AtomicOrdering::Relaxed) == crate::torrent::meta::TorrentStatus::Seeding as u8
        || t.is_seed_only())
        && !t.is_paused.load(AtomicOrdering::Relaxed)
        && !t.is_removed.load(AtomicOrdering::Relaxed)
}

/// Sort a batch of queued dials, best BEP 40 priority first (stable, so the
/// order of arrival breaks ties). Needs our own address; with none known, the
/// batch keeps its order. The address is the first self IP we were told, on
/// the port we announce.
fn order_by_priority(
    batch: &mut [(std::net::SocketAddr, Arc<TorrentState>, DialAsk)],
    port: u16,
    limiter: &dial_limiter::DialLimiter,
) {
    if batch.len() < 2 {
        return;
    }
    let Some(ip) = SELF_IPS.read().unwrap().first().copied() else {
        return;
    };
    let ours = std::net::SocketAddr::new(ip, port);
    limiter.turnover().set_our_addr(Some(ours));
    batch.sort_by_cached_key(|(addr, _, _)| crate::peer::priority::peer_priority(ours, *addr));
}

/// Single-torrent dial trace, armed with `TYPHON_DIAL_TRACE_IH=<40 hex chars>`.
/// The global counters run at several hundred dials/s, which drowns the ~40
/// peers of one torrent completely; this narrows the log to one info_hash so a
/// stuck torrent can be followed decision by decision. Unset = zero overhead
/// beyond one pointer comparison per dial.
static DIAL_TRACE_IH: std::sync::OnceLock<Option<[u8; 20]>> = std::sync::OnceLock::new();

pub fn dial_trace_ih() -> &'static Option<[u8; 20]> {
    DIAL_TRACE_IH.get_or_init(|| {
        let raw = std::env::var("TYPHON_DIAL_TRACE_IH").ok()?;
        let hex = raw.trim();
        if hex.len() != 40 {
            return None;
        }
        let mut out = [0u8; 20];
        for i in 0..20 {
            out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
        }
        info!("[dialtrace] armed for info_hash {}", hex);
        Some(out)
    })
}

#[inline]
fn is_traced(info_hash: &[u8; 20]) -> bool {
    dial_trace_ih().as_ref() == Some(info_hash)
}

// BT protocol message counters (diagnostic for download/upload flow)
pub static BT_SENT_INTERESTED: AtomicU64 = AtomicU64::new(0);
pub static BT_GOT_UNCHOKE: AtomicU64 = AtomicU64::new(0);
pub static BT_GOT_CHOKE: AtomicU64 = AtomicU64::new(0);
pub static BT_GOT_BITFIELD: AtomicU64 = AtomicU64::new(0);
pub static BT_GOT_HAVE_ALL: AtomicU64 = AtomicU64::new(0);
pub static BT_GOT_HAVE_NONE: AtomicU64 = AtomicU64::new(0);
pub static BT_GOT_HAVE: AtomicU64 = AtomicU64::new(0);
pub static BT_GOT_INTERESTED: AtomicU64 = AtomicU64::new(0);
pub static BT_GOT_REQUEST: AtomicU64 = AtomicU64::new(0);
pub static BT_SENT_PIECE: AtomicU64 = AtomicU64::new(0);
pub static BT_SENT_REQUEST: AtomicU64 = AtomicU64::new(0);
pub static BT_GOT_PIECE: AtomicU64 = AtomicU64::new(0);
pub static BT_DL_ENTRIES_LOOP: AtomicU64 = AtomicU64::new(0); // how many peer sessions entered the dl loop
pub static BT_DL_SHOULD_INTERESTED_FALSE: AtomicU64 = AtomicU64::new(0); // how many times should_be_interested returned false (at least once per peer)

// Instant gauges: signed so we can spot classification/accounting bugs (negative means over-decrement).
// Peer is classified when it sends HaveAll (seed), a full bitfield (seed), or a partial bitfield (leech).
// Peers that disconnect before sending either message never appear here.
pub static PEERS_SEEDERS_CONNECTED: AtomicI64 = AtomicI64::new(0);
pub static PEERS_LEECHERS_CONNECTED: AtomicI64 = AtomicI64::new(0);

// Leecher lifetime histogram + outcome counters — captures what happens between
// "peer sent us a partial bitfield" and "peer disconnected".
pub static LEECH_LIFETIME_LT1S: AtomicU64 = AtomicU64::new(0);
pub static LEECH_LIFETIME_1_5S: AtomicU64 = AtomicU64::new(0);
pub static LEECH_LIFETIME_5_30S: AtomicU64 = AtomicU64::new(0);
pub static LEECH_LIFETIME_30_300S: AtomicU64 = AtomicU64::new(0);
pub static LEECH_LIFETIME_GT300S: AtomicU64 = AtomicU64::new(0);
pub static LEECH_NEVER_INTERESTED: AtomicU64 = AtomicU64::new(0);
pub static LEECH_GOT_INTERESTED: AtomicU64 = AtomicU64::new(0);
pub static LEECH_GOT_REQUEST: AtomicU64 = AtomicU64::new(0);
pub static LEECH_WE_SERVED_PIECE: AtomicU64 = AtomicU64::new(0);

// Direction-split cumulative classification counters.
// IN = peer dialed us, OUT = we dialed the peer.
// If LEECHERS_IN_TOTAL >> LEECHERS_OUT_TOTAL we can confirm NAT-bound leechers.
pub static SEEDERS_IN_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static SEEDERS_OUT_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static LEECHERS_IN_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static LEECHERS_OUT_TOTAL: AtomicU64 = AtomicU64::new(0);

// BEP 10 / BEP 11 PEX counters.
pub static PEX_EXT_HANDSHAKES_SENT: AtomicU64 = AtomicU64::new(0);
pub static PEX_EXT_HANDSHAKES_RECV: AtomicU64 = AtomicU64::new(0);
// PEX_MSGS_SENT / PEX_MSGS_RECV / PEX_PEERS_DIALED were declared and reported
// but never incremented anywhere, so they always published zero. They are gone
// rather than made per-engine: the API keeps publishing the same zero, from a
// literal that says so, instead of from a counter that looks alive.
// PEX_PEERS_DISCOVERED moved onto TorrentState, which is owned by one engine.

/// Pending-dial channel. PEX-discovered peer addrs go through here so that
/// `dial_peer` never recurses directly on itself (which the compiler cannot
/// prove Send, since recursion-through-async-fn has unresolved Send inference).
/// Initialized by `start_announce_loop`. A consumer task reads the queue and
/// spawns `dial_peer` for each entry.
static DIAL_TX: std::sync::OnceLock<DialTx> = std::sync::OnceLock::new();

/// One dial queue per engine, keyed by the engine's limiter (every torrent
/// carries its engine's). 4.3 had one queue for the process: the first engine
/// to start owned it, and every other engine's dials left with that engine's
/// binding, peer id, uTP socket and connection limits -- out of the wrong
/// tunnel, under the wrong identity.
type DialTx = tokio::sync::mpsc::Sender<(std::net::SocketAddr, Arc<TorrentState>, DialAsk)>;

/// Who asked for a dial. A peer named by an operator or a node (`add_peers`,
/// a pull from a node) is dialled even if it failed a moment ago: the reason
/// it failed may be what was just fixed. Peers from trackers, DHT, LSD and
/// PEX respect the backoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialAsk {
    Discovered,
    Explicit,
}
static ENGINE_DIAL_TX: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<usize, DialTx>>,
> = std::sync::OnceLock::new();

/// Removes, when dropped, the keys a test inserted into `ENGINE_DIAL_TX`. The
/// map is keyed on a limiter's Arc pointer and nothing in production removes
/// from it; a test that left its key behind would leave a stale entry at an
/// address the allocator can hand to a later test's limiter, so a test that
/// expects *no* entry (a blocked engine) could find that orphan and fail (the
/// rust-windows job caught it). Each test that inserts holds one of these.
#[cfg(test)]
pub(crate) struct DialKeyGuard(Vec<usize>);
#[cfg(test)]
impl Drop for DialKeyGuard {
    fn drop(&mut self) {
        if let Some(m) = ENGINE_DIAL_TX.get() {
            let mut map = m.lock().unwrap_or_else(|p| p.into_inner());
            for k in &self.0 {
                map.remove(k);
            }
        }
    }
}
#[cfg(test)]
pub(crate) fn dial_keys_guard(keys: &[usize]) -> DialKeyGuard {
    DialKeyGuard(keys.to_vec())
}

fn dial_tx_for(torrent: &TorrentState) -> Option<DialTx> {
    if let Some(limiter) = torrent.limiter.get() {
        let key = Arc::as_ptr(limiter) as usize;
        let map = ENGINE_DIAL_TX.get_or_init(Default::default);
        if let Some(tx) = map.lock().unwrap_or_else(|p| p.into_inner()).get(&key) {
            return Some(tx.clone());
        }
        // The torrent belongs to an engine that registered no queue (it is
        // blocked): refuse the dial rather than borrow another engine's queue,
        // which would send it out under that engine's egress and identity.
        return None;
    }
    // No limiter at all: no engine handle yet, the process-wide queue serves.
    DIAL_TX.get().cloned()
}

/// Queue a dial to a peer found by a tracker, or named by a peer (BEP 55).
///
/// While the engine's queue has half its room left, all of them. Past that,
/// `BUSY_DIAL_QUOTA` a minute per torrent: the peers of one torrent do not take
/// the room of the others'. A dropped peer is handed back by the next announce.
pub fn enqueue_dial(addr: std::net::SocketAddr, torrent: Arc<TorrentState>) {
    if queue_room_under(&torrent, 2)
        && !quota_take(&torrent, DialQuota::Busy, std::time::Instant::now())
    {
        drop_for_room();
        return;
    }
    enqueue(addr, torrent, DialAsk::Discovered);
}

/// Whether the queue of this torrent's engine has at most one `part`th of its
/// room left.
fn queue_room_under(torrent: &TorrentState, part: usize) -> bool {
    dial_tx_for(torrent).is_some_and(|tx| tx.capacity() <= tx.max_capacity() / part)
}

/// Count a dial dropped to keep room in its engine's queue.
fn drop_for_room() {
    DIAL_QUEUE_FULL.fetch_add(1, AtomicOrdering::Relaxed);
    DIAL_ENQUEUE_DROPPED.fetch_add(1, AtomicOrdering::Relaxed);
}

/// Whether an address that a tracker, the DHT or a magnet link named is worth
/// dialling: the rule PEX applies (`extension::is_plausible_peer`), with an
/// IPv4-mapped address read as the IPv4 one it reaches. Local-network peers
/// pass. Not asked of LSD, whose neighbours can be link-local, nor of a peer
/// named on purpose.
pub(crate) fn may_dial_discovered(addr: std::net::SocketAddr) -> bool {
    let reached = std::net::SocketAddr::new(addr.ip().to_canonical(), addr.port());
    crate::peer::extension::is_plausible_peer(&reached)
}

/// Queue a dial to a peer a tracker returned, unless no peer could be at that
/// address (`may_dial_discovered`).
pub fn enqueue_tracker_dial(addr: std::net::SocketAddr, torrent: Arc<TorrentState>) {
    if !may_dial_discovered(addr) {
        DIAL_ENQUEUE_DROPPED.fetch_add(1, AtomicOrdering::Relaxed);
        return;
    }
    enqueue_dial(addr, torrent);
}

/// Queue a dial to a peer someone named on purpose. It skips the failure
/// backoff, nothing else: pacing, the ceiling and the pause still apply.
pub fn enqueue_explicit_dial(addr: std::net::SocketAddr, torrent: Arc<TorrentState>) {
    enqueue(addr, torrent, DialAsk::Explicit);
}

/// Peers one torrent may push into the dial queue from DHT/LSD per window.
/// A lookup reply or a LAN neighbour can name thousands of addresses; without a
/// bound, one source fills the engine-wide queue and every other torrent's
/// peers are dropped at enqueue.
pub const SWARM_DIAL_QUOTA: u32 = 400;
const SWARM_DIAL_WINDOW: Duration = Duration::from_secs(60);
/// Peers one torrent may push per window from its trackers once the engine's
/// queue is half full: what we ask a tracker for (`numwant`).
pub const BUSY_DIAL_QUOTA: u32 = 200;

/// Which of a torrent's quotas a dial counts against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum DialQuota {
    Swarm,
    Busy,
}

/// Per (engine, torrent) and quota, the current window: when it opened and how
/// many dials it has let through.
#[derive(Default)]
struct DialsUsed {
    windows: std::collections::HashMap<(DialQuota, usize, [u8; 20]), (std::time::Instant, u32)>,
    pruned: Option<std::time::Instant>,
}
static DIALS_USED: std::sync::OnceLock<std::sync::Mutex<DialsUsed>> = std::sync::OnceLock::new();

fn quota_take(torrent: &TorrentState, quota: DialQuota, now: std::time::Instant) -> bool {
    let limit = match quota {
        DialQuota::Swarm => SWARM_DIAL_QUOTA,
        DialQuota::Busy => BUSY_DIAL_QUOTA,
    };
    let key = (
        quota,
        torrent
            .limiter
            .get()
            .map(|l| Arc::as_ptr(l) as usize)
            .unwrap_or(0),
        torrent.info_hash,
    );
    let mut used = DIALS_USED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let DialsUsed {
        windows: map,
        pruned,
    } = &mut *used;
    // Once a second at most: a hoard announces thousands of torrents a minute,
    // and none of their windows may be over yet.
    if map.len() > 4096
        && pruned.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1))
    {
        map.retain(|_, (t, _)| now.saturating_duration_since(*t) < SWARM_DIAL_WINDOW);
        *pruned = Some(now);
    }
    let e = map.entry(key).or_insert((now, 0));
    if now.saturating_duration_since(e.0) >= SWARM_DIAL_WINDOW {
        *e = (now, 0);
    }
    if e.1 >= limit {
        return false;
    }
    e.1 += 1;
    true
}

/// Queue a dial to a peer a DHT node or a LAN neighbour named. Bounded per
/// torrent (`SWARM_DIAL_QUOTA` per minute) so one source cannot fill the
/// engine-wide queue; the surplus is dropped and counted. The last quarter of
/// the queue is kept for the peers trackers return.
pub fn enqueue_swarm_dial(addr: std::net::SocketAddr, torrent: Arc<TorrentState>) {
    if queue_room_under(&torrent, 4) {
        drop_for_room();
        return;
    }
    if !quota_take(&torrent, DialQuota::Swarm, std::time::Instant::now()) {
        DIAL_ENQUEUE_DROPPED.fetch_add(1, AtomicOrdering::Relaxed);
        return;
    }
    enqueue(addr, torrent, DialAsk::Discovered);
}

fn enqueue(addr: std::net::SocketAddr, torrent: Arc<TorrentState>, ask: DialAsk) {
    let traced = is_traced(&torrent.info_hash);
    match dial_tx_for(&torrent) {
        Some(tx) => match tx.try_send((addr, torrent, ask)) {
            Ok(()) => {
                DIAL_ENQUEUED.fetch_add(1, AtomicOrdering::Relaxed);
                if traced {
                    info!("[dialtrace] {} enqueued", addr);
                }
            }
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                DIAL_QUEUE_FULL.fetch_add(1, AtomicOrdering::Relaxed);
                DIAL_ENQUEUE_DROPPED.fetch_add(1, AtomicOrdering::Relaxed);
                if traced {
                    info!("[dialtrace] {} dropped (dial queue full)", addr);
                }
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                // Consumer task is gone: every future dial is a silent no-op.
                DIAL_ENQUEUE_DROPPED.fetch_add(1, AtomicOrdering::Relaxed);
                if traced {
                    warn!("[dialtrace] {} DROPPED (dial consumer dead)", addr);
                }
            }
        },
        None => {
            DIAL_ENQUEUE_DROPPED.fetch_add(1, AtomicOrdering::Relaxed);
            if traced {
                warn!("[dialtrace] {} DROPPED (dial queue not initialised)", addr);
            }
        }
    }
}

/// Pick the binding to dial a given peer from. Hash on the peer's IP so the
/// same peer always dialed from the same binding (consistent peer_id from the
/// peer's perspective, sticks under the same tunnel for return path), and
/// different peers spread across bindings (load balancing). Falls back to a
/// zero binding when the input slice is empty (caller logs the warning).
fn pick_binding_for_dial(
    bindings: &[crate::config::ResolvedBinding],
    addr: std::net::SocketAddr,
) -> crate::config::ResolvedBinding {
    if bindings.is_empty() {
        return crate::config::ResolvedBinding {
            id: 0,
            addr: "0.0.0.0:0".parse().unwrap(),
            peer_id: [0u8; 20],
            egress: Default::default(),
            advertised_port: 0,
            only_v6: false,
        };
    }
    if bindings.len() == 1 {
        return bindings[0].clone();
    }
    // FNV-1a 32-bit hash on IP octets — cheap, deterministic, well-spread.
    let mut h: u32 = 0x811c9dc5;
    let octets: Vec<u8> = match addr.ip() {
        std::net::IpAddr::V4(v4) => v4.octets().to_vec(),
        std::net::IpAddr::V6(v6) => v6.octets().to_vec(),
    };
    for b in &octets {
        h ^= *b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    bindings[(h as usize) % bindings.len()].clone()
}

/// Start tracker announce loops for all torrents.
/// Spawns a task per torrent that periodically announces to its trackers.
/// The Go control plane owns every announce; this only wires up the dial queue
/// so PEX/DHT outbound works.
///
/// `bindings` drives the dial queue consumer's per-peer source-IP / peer_id
/// selection: each outbound dial (PEX/DHT/add_peers) is hashed onto one binding
/// (deterministic by peer addr), and the resulting binding's listen_addr is
/// used to source-bind the TCP socket. With multi-tunnel WG, this spreads
/// outbound dials across N tunnels while keeping each peer pinned to one
/// binding (so the peer always sees the same peer_id from us). Single-binding
/// (legacy) collapses to a single (peer_id, source_ip).
pub fn start_announce_loop(
    disk_mgr: Arc<DiskManager>,
    bindings: Vec<crate::config::ResolvedBinding>,
    utp: crate::peer::UtpHandle,
    max_dials_per_sec: f64,
    limiter: Arc<dial_limiter::DialLimiter>,
    mgr: Arc<crate::torrent::TorrentManager>,
) {
    if bindings.is_empty() {
        warn!(
            "[tracker] start_announce_loop called with no bindings — dials will use kernel default"
        );
    }
    // Set up the PEX/DHT dial queue consumer. Peer tasks push addrs through
    // `enqueue_dial`; this consumer owns disk_mgr/utp_socket and actually
    // spawns dial_peer (breaking the recursive-async-fn Send cycle). Per-dial
    // it picks one binding by hashing the peer addr → consistent peer_id+src
    // per peer across reconnects.
    let (dial_tx, mut dial_rx) =
        tokio::sync::mpsc::channel::<(std::net::SocketAddr, Arc<TorrentState>, DialAsk)>(
            DIAL_QUEUE_CAP,
        );
    // This engine's queue, for this engine's torrents. The first one is also
    // the fallback for a torrent that has no engine handle yet.
    ENGINE_DIAL_TX
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(Arc::as_ptr(&limiter) as usize, dial_tx.clone());
    let _ = DIAL_TX.set(dial_tx);
    {
        let disk_c = disk_mgr.clone();
        let utp_c = utp;
        let bindings_c = bindings.clone();
        let mgr_c = mgr;
        // This loop is the single chokepoint every outbound dial goes through
        // -- tracker peers, PEX, DHT and the orchestrator's `add_peers` all
        // arrive here -- which is why the pacing, the connection ceiling and
        // the startup pause all live at this one spot rather than at each
        // discovery source. The pacer is owned by the task: no other caller,
        // so no locking.
        // Always built: the rate is read live from the limiter on each dial,
        // so an engine that starts unlimited can be capped later without a
        // restart.
        let mut pacer = dial_limiter::DialPacer::new();
        // This engine's recently failed peers. Shared with the dial tasks,
        // which record the failures.
        let backoff = Arc::new(dial_backoff::DialBackoff::default());
        if max_dials_per_sec > 0.0 {
            info!(
                "[peer] outbound dial rate limit active: {}/s",
                max_dials_per_sec
            );
        }
        tokio::spawn(async move {
            while let Some(first) = dial_rx.recv().await {
                // Whatever else is already waiting goes in the same batch, so
                // the best peers of an announce are dialled first (BEP 40).
                // Pacing is unchanged: the batch is walked in order, one slot
                // per dial.
                let mut batch = vec![first];
                while batch.len() < DIAL_BATCH {
                    match dial_rx.try_recv() {
                        Ok(next) => batch.push(next),
                        Err(_) => break,
                    }
                }
                order_by_priority(&mut batch, mgr_c.announced_port(0), &limiter);
                for (addr, t, ask) in batch {
                    // Startup pause: drop rather than queue. The peer is not lost
                    // -- the next announce hands it back -- whereas queueing a
                    // paused hoard's worth of peers would grow without bound and
                    // then release the very burst the pause exists to prevent.
                    if limiter.dials_paused() {
                        limiter.note_skipped_paused();
                        continue;
                    }
                    // Ceiling on live connections. Checked before pacing so a
                    // saturated engine sheds work instead of accumulating delay.
                    if limiter.conn_cap_reached() {
                        limiter.note_skipped_conn_cap();
                        continue;
                    }
                    // Peers that would be dropped by `dial_peer` anyway, and peers
                    // that failed a moment ago, must not cost a pacing slot.
                    let traced = is_traced(&t.info_hash);
                    if dial_is_redundant(addr, &t, traced) {
                        continue;
                    }
                    let key = (t.info_hash, addr);
                    if ask == DialAsk::Discovered
                        && pause_holds(backoff.pause_of(&key, std::time::Instant::now()), &t)
                    {
                        DIAL_SKIPPED_BACKOFF.fetch_add(1, AtomicOrdering::Relaxed);
                        if traced {
                            info!("[dialtrace] {} SKIPPED backoff (failed recently)", addr);
                        }
                        continue;
                    }
                    pacer.acquire(&limiter).await;
                    let d = disk_c.clone();
                    // Read per dial: a listen-port rebind replaces the socket,
                    // and the next dial must leave from the new port.
                    let u = utp_c.get();
                    let b = pick_binding_for_dial(&bindings_c, addr);
                    // The port peers are told to call back on (BEP 10 `p`) and the
                    // one a self-dial carries: read now, from the manager. The
                    // binding's copy is the port of the first bind -- stale after
                    // a rebind, and never the public port behind a translating NAT.
                    let port = mgr_c.announced_port(b.addr.port());
                    let backoff = backoff.clone();
                    tokio::spawn(async move {
                        let outcome =
                            dial_peer(addr, t.clone(), d, b.peer_id, u, port, &b.egress).await;
                        if let Some(why) = pause_after(outcome, is_only_seeding(&t)) {
                            backoff.record(key, why, std::time::Instant::now());
                        }
                    });
                }
            }
        });
    }
}

// client_from_peer_id lived here too, byte for byte the same as the copy in
// peer::choking. Both are gone: peer::peerclient is the one table now.

use crate::crypto::stream::CryptoStream;
use crate::peer::transport::PeerTransport;
#[cfg(unix)]
use tokio::net::TcpSocket;
use tokio::net::TcpStream;

/// One TCP connection to `dest`, leaving by the egress the engine was given.
///
/// `dest` is the peer itself, or the SOCKS5 proxy when the engine has one:
/// either way the socket that leaves this host is pinned and marked, so a
/// proxy reached through a tunnel is reached through THAT tunnel and not by
/// the default route.
async fn steered_connect(
    dest: std::net::SocketAddr,
    egress: &crate::netpin::Egress,
) -> Option<TcpStream> {
    #[cfg(unix)]
    use std::os::unix::io::AsRawFd;
    // Multi-tunnel path: set SO_MARK on the socket so the kernel's
    // `ip rule fwmark X lookup tableX` policy steers outbound through
    // the right WG interface. Source IP becomes 10.2.0.2 automatically
    // (the only address bound on every wg-hy* iface, per Proton's
    // shared-Address scheme).
    // A device pin and/or a fwmark both need the socket before connect().
    // The device is what steers a Proton-style setup, where every tunnel
    // shares 10.2.0.2 and a source address decides nothing.
    // Nothing can pin a socket here (Windows): a steered dial fails rather
    // than leave by the default route, which it silently did until 4.4.
    #[cfg(not(unix))]
    if egress.is_steered() {
        return None;
    }
    #[cfg(unix)]
    if egress.is_steered() {
        let socket = if dest.is_ipv4() {
            TcpSocket::new_v4().ok()?
        } else {
            TcpSocket::new_v6().ok()?
        };
        if crate::netpin::pin_fd(socket.as_raw_fd(), egress).is_err() {
            // Fail the dial rather than let it leave by the default route.
            return None;
        }
        #[cfg(target_os = "linux")]
        if egress.fwmark != 0 {
            let mark_val: libc::c_int = egress.fwmark as libc::c_int;
            let rc = unsafe {
                libc::setsockopt(
                    socket.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_MARK,
                    &mark_val as *const _ as *const libc::c_void,
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                )
            };
            if rc != 0 {
                return None;
            }
        }
        // No SO_MARK here: a mark that cannot be applied fails the dial
        // rather than being dropped on the floor.
        #[cfg(not(target_os = "linux"))]
        if egress.fwmark != 0 {
            return None;
        }
        return socket.connect(dest).await.ok();
    }
    TcpStream::connect(dest).await.ok()
}

/// A peer connection through the engine's SOCKS5 proxy.
///
/// None means the dial failed, and that is the WHOLE answer: the caller must
/// not try the peer any other way. The proxy is configured so that no peer
/// sees this host's address; a fallback to a direct dial when it is down
/// would show it to exactly the peers it was hiding it from, at the moment
/// nobody is watching.
async fn socks5_connect(
    addr: std::net::SocketAddr,
    proxy: &crate::peer::Socks5Config,
    egress: &crate::netpin::Egress,
) -> Option<TcpStream> {
    let (host, port, auth) = proxy;
    // The proxy's own name, resolved here: it is our infrastructure, not a
    // peer. A literal address (the usual case) costs no lookup at all.
    let proxy_addr = tokio::net::lookup_host((host.as_str(), *port))
        .await
        .ok()?
        .next()?;
    let to_proxy = steered_connect(proxy_addr, egress).await?;
    let target = (addr.ip(), addr.port());
    let stream = match auth {
        Some((u, pw)) => {
            tokio_socks::tcp::Socks5Stream::connect_with_password_and_socket(
                to_proxy, target, u, pw,
            )
            .await
        }
        None => tokio_socks::tcp::Socks5Stream::connect_with_socket(to_proxy, target).await,
    };
    match stream {
        Ok(s) => Some(s.into_inner()),
        Err(_) => {
            DIAL_SOCKS_REFUSED.fetch_add(1, AtomicOrdering::Relaxed);
            None
        }
    }
}

/// Peer dials the engine's SOCKS5 proxy did not carry: refused, or the proxy
/// itself unreachable. Each one is a dial that did NOT happen, by design.
pub static DIAL_SOCKS_REFUSED: AtomicU64 = AtomicU64::new(0);

// Try TCP first, fall back to uTP if it fails (NAT-bound peers). With a
// SOCKS5 proxy there is no fallback: see `open_peer`.
async fn try_tcp(
    addr: std::net::SocketAddr,
    egress: &crate::netpin::Egress,
) -> Option<PeerTransport> {
    // 3s — on a reachable LAN/WAN peer, TCP connect succeeds in ≤300ms.
    let i2p = egress
        .socks5
        .as_deref()
        .and_then(crate::i2p::for_socks)
        .is_some();
    let connect_fut = async move {
        // Every peer, v4 and v6, through the proxy when there is one. Never
        // a direct attempt after it: `socks5_connect` failing ends the dial.
        if let Some(proxy) = egress.socks5.as_deref() {
            return socks5_connect(addr, proxy, egress).await;
        }
        steered_connect(addr, egress).await
    };
    match tokio::time::timeout(Duration::from_secs(if i2p { 210 } else { 3 }), connect_fut).await {
        Ok(Some(s)) => {
            s.set_nodelay(true).ok();
            DIAL_TCP_OK.fetch_add(1, AtomicOrdering::Relaxed);
            Some(if i2p {
                PeerTransport::I2p(s)
            } else {
                PeerTransport::Tcp(s)
            })
        }
        _ => {
            DIAL_TCP_FAIL.fetch_add(1, AtomicOrdering::Relaxed);
            None
        }
    }
}
async fn try_utp(addr: std::net::SocketAddr, sock: &Arc<UtpSocketUdp>) -> Option<PeerTransport> {
    // The engine currently binds uTP to IPv4. Peers learned from trackers or
    // PEX may still be IPv6: TCP can try them, but this UDP socket cannot.
    // Reject before connection tracking and counters, not after a failed SYN.
    if sock.bind_addr().is_ipv4() != addr.is_ipv4() {
        return None;
    }
    if !utp_inflight().insert(addr) {
        DIAL_UTP_SKIPPED_INFLIGHT.fetch_add(1, AtomicOrdering::Relaxed);
        return None;
    }
    let _guard = UtpInflightGuard(addr);
    match tokio::time::timeout(Duration::from_secs(15), sock.connect(addr)).await {
        Ok(Ok(s)) => {
            DIAL_UTP_OK.fetch_add(1, AtomicOrdering::Relaxed);
            Some(PeerTransport::Utp(s))
        }
        Ok(Err(e)) => {
            DIAL_UTP_FAIL.fetch_add(1, AtomicOrdering::Relaxed);
            DIAL_UTP_FAIL_ERROR.fetch_add(1, AtomicOrdering::Relaxed);
            let es = format!("{}", e);
            if es.contains("too many active connections") {
                DIAL_UTP_ERR_TOO_MANY.fetch_add(1, AtomicOrdering::Relaxed);
            } else if es.contains("error sending SYN") {
                DIAL_UTP_ERR_SEND_SYN.fetch_add(1, AtomicOrdering::Relaxed);
                // Sample: warn first 20 unique errors to see actual io error
                static COUNT: AtomicU64 = AtomicU64::new(0);
                if COUNT.fetch_add(1, AtomicOrdering::Relaxed) < 20 {
                    warn!("[utp] ErrorSendingSyn to {}: {}", addr, e);
                }
            } else if es.contains("dispatcher dead") {
                DIAL_UTP_ERR_DISPATCHER.fetch_add(1, AtomicOrdering::Relaxed);
            } else {
                DIAL_UTP_ERR_OTHER.fetch_add(1, AtomicOrdering::Relaxed);
                static COUNT: AtomicU64 = AtomicU64::new(0);
                if COUNT.fetch_add(1, AtomicOrdering::Relaxed) < 20 {
                    warn!("[utp] other error to {}: {}", addr, e);
                }
            }
            None
        }
        Err(_) => {
            DIAL_UTP_FAIL.fetch_add(1, AtomicOrdering::Relaxed);
            DIAL_UTP_FAIL_TIMEOUT.fetch_add(1, AtomicOrdering::Relaxed);
            None
        }
    }
}

// Try the (transport, handshake-pair) combos in order: TCP-plain, TCP-MSE, uTP-plain, uTP-MSE.
/// Open a peer connection and complete the BitTorrent handshake, returning the
/// framed-ready stream plus what the handshake told us.
///
/// Shared by `dial_peer` (which then runs a full session) and magnet metadata
/// resolution (which only wants the extension handshake). It deliberately takes
/// an info hash rather than a TorrentState: resolving a magnet has no torrent
/// and no disk yet.
// Each combo returns the full handshake result so the session gets the remote peer_id.
/// Same 30 s the accept path allows. A peer that has not answered a handshake
/// in that time is not going to.
const DIAL_HS_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) async fn open_peer(
    addr: std::net::SocketAddr,
    utp_socket: &Option<Arc<UtpSocketUdp>>,
    info_hash: &[u8; 20],
    peer_id: &[u8; 20],
    egress: &crate::netpin::Egress,
    policy: &crate::peer::extension::PeerPolicy,
    traced: bool,
) -> Option<(CryptoStream, bool, bool, [u8; 20], bool)> {
    // 2.7.11: PLAINTEXT-FIRST outbound dial. Most peers only *prefer* MSE
    // (they accept plaintext too), so dialing plain first avoids the RC4
    // per-byte cost — measured single-conn: plain 619 MB/s vs MSE 280 MB/s.
    // MSE is kept as a FALLBACK for the minority that *require* encryption,
    // so connectivity is never lost. TYPHON_NO_MSE=1 also skips the MSE
    // fallback (pure-plaintext bench).
    // Every outbound connection comes through here -- tracker, DHT and PEX
    // peers, holepunch, metadata fetches -- so one check covers them all.
    if crate::ipfilter::blocked(addr.ip()) {
        crate::ipfilter::BLOCKED_OUT.fetch_add(1, AtomicOrdering::Relaxed);
        return None;
    }
    let skip_mse = std::env::var("TYPHON_NO_MSE")
        .map(|v| v == "1")
        .unwrap_or(false)
        || policy.block_mse();
    // Leg order. `allow`: plaintext, then MSE. `prefer`: MSE, then plaintext.
    // `require`: MSE only, and offered as RC4 only. A skipped MSE leg stays
    // skipped in every mode (block_mse, TYPHON_NO_MSE).
    let mode = policy.encryption();
    let plain_ok = mode != crate::peer::extension::Encryption::Require;
    let rc4_only = !plain_ok;
    let mse_first = mode != crate::peer::extension::Encryption::Allow;
    let legs: [bool; 2] = if mse_first {
        [true, false]
    } else {
        [false, true]
    }; // true = MSE
    for mse in legs {
        if mse {
            if skip_mse {
                MSE_OUTBOUND_SKIPPED.fetch_add(1, AtomicOrdering::Relaxed);
                continue;
            }
            if let Some(r) = dial_tcp_mse(addr, egress, info_hash, peer_id, rc4_only, traced).await
            {
                return Some(r);
            }
        } else if plain_ok {
            if let Some(r) = dial_tcp_plain(addr, egress, info_hash, peer_id, traced).await {
                return Some(r);
            }
        }
    }
    // Never uTP behind a SOCKS5 proxy. uTP is raw UDP from our own socket,
    // and SOCKS5 without UDP ASSOCIATE (tokio-socks has none) cannot carry
    // it: falling back to it after the proxied TCP legs failed was a direct
    // dial, showing this host's address to the very peer the proxy hid it
    // from. A dial the proxy cannot make is a dial that does not happen.
    if egress.socks5.is_some() {
        return None;
    }
    if let Some(sock) = utp_socket.as_ref() {
        for mse in legs {
            if mse {
                if skip_mse {
                    continue;
                }
                if let Some(mut t) = try_utp(addr, sock).await {
                    if let Ok(Ok((enc, dec, hs))) = tokio::time::timeout(
                        DIAL_HS_TIMEOUT,
                        crate::crypto::mse::handshake_outgoing_with(
                            &mut t, info_hash, peer_id, rc4_only,
                        ),
                    )
                    .await
                    {
                        return Some((
                            CryptoStream::new(t, Some(enc), Some(dec)),
                            hs.fast_extension,
                            hs.extended_protocol,
                            hs.peer_id,
                            true,
                        ));
                    }
                }
            } else if plain_ok {
                if let Some(mut t) = try_utp(addr, sock).await {
                    if let Ok(Ok(hs)) = tokio::time::timeout(
                        DIAL_HS_TIMEOUT,
                        crate::peer::handshake::outgoing(&mut t, info_hash, peer_id),
                    )
                    .await
                    {
                        return Some((
                            CryptoStream::plain(t),
                            hs.fast_extension,
                            hs.extended_protocol,
                            hs.peer_id,
                            false,
                        ));
                    }
                }
            }
        }
    }
    None
}

type Opened = (CryptoStream, bool, bool, [u8; 20], bool);

/// The TCP plaintext leg of `open_peer`.
async fn dial_tcp_plain(
    addr: std::net::SocketAddr,
    egress: &crate::netpin::Egress,
    info_hash: &[u8; 20],
    peer_id: &[u8; 20],
    traced: bool,
) -> Option<Opened> {
    let Some(mut t) = try_tcp(addr, egress).await else {
        if traced {
            info!("[dialtrace] {} tcp connect FAIL (plain leg)", addr);
        }
        return None;
    };
    let hs_res = match tokio::time::timeout(
        DIAL_HS_TIMEOUT,
        crate::peer::handshake::outgoing(&mut t, info_hash, peer_id),
    )
    .await
    {
        Ok(r) => r,
        Err(_) => {
            DIAL_HS_TIMED_OUT.fetch_add(1, AtomicOrdering::Relaxed);
            Err("handshake timeout".to_string())
        }
    };
    match hs_res {
        Ok(hs) => {
            DIAL_PLAIN_OK.fetch_add(1, AtomicOrdering::Relaxed);
            if traced {
                info!("[dialtrace] {} tcp/plain handshake OK", addr);
            }
            Some((
                CryptoStream::plain(t),
                hs.fast_extension,
                hs.extended_protocol,
                hs.peer_id,
                false,
            ))
        }
        Err(e) => {
            DIAL_PLAIN_FAIL.fetch_add(1, AtomicOrdering::Relaxed);
            if traced {
                info!("[dialtrace] {} tcp/plain handshake FAIL: {}", addr, e);
            }
            None
        }
    }
}

/// The TCP MSE leg of `open_peer`.
async fn dial_tcp_mse(
    addr: std::net::SocketAddr,
    egress: &crate::netpin::Egress,
    info_hash: &[u8; 20],
    peer_id: &[u8; 20],
    rc4_only: bool,
    traced: bool,
) -> Option<Opened> {
    let mut t = try_tcp(addr, egress).await?;
    DIAL_MSE_ATTEMPTED.fetch_add(1, AtomicOrdering::Relaxed);
    let mse_res = match tokio::time::timeout(
        DIAL_HS_TIMEOUT,
        crate::crypto::mse::handshake_outgoing_with(&mut t, info_hash, peer_id, rc4_only),
    )
    .await
    {
        Ok(r) => r,
        Err(_) => {
            DIAL_HS_TIMED_OUT.fetch_add(1, AtomicOrdering::Relaxed);
            Err("MSE handshake timeout".to_string())
        }
    };
    match mse_res {
        Ok((enc, dec, hs)) => {
            DIAL_MSE_OK.fetch_add(1, AtomicOrdering::Relaxed);
            if traced {
                info!("[dialtrace] {} tcp/MSE handshake OK", addr);
            }
            Some((
                CryptoStream::new(t, Some(enc), Some(dec)),
                hs.fast_extension,
                hs.extended_protocol,
                hs.peer_id,
                true,
            ))
        }
        Err(e) => {
            DIAL_MSE_FAIL.fetch_add(1, AtomicOrdering::Relaxed);
            if traced {
                info!("[dialtrace] {} tcp/MSE handshake FAIL: {}", addr, e);
            }
            None
        }
    }
}

pub async fn dial_peer(
    addr: std::net::SocketAddr,
    torrent: Arc<TorrentState>,
    disk: Arc<DiskManager>,
    peer_id: [u8; 20],
    utp_socket: Option<Arc<UtpSocketUdp>>,
    listen_port: u16,
    egress: &crate::netpin::Egress,
) -> DialOutcome {
    // The torrent's own id under the binding's fingerprint: the one its
    // trackers were told (`TorrentState::peer_id_or`).
    let peer_id = torrent.peer_id_or(peer_id);
    let traced = is_traced(&torrent.info_hash);
    if traced {
        info!("[dialtrace] {} dial_peer entered", addr);
    }

    // Skip dials to our own public IPs on our own port — tracker can hand us
    // back our VPS egress IP as a "peer" and we'd handshake ourselves through
    // haproxy. Cross-engine (hoard <-> race) dials through the public IP stay
    // allowed because the port differs.
    if is_self_dial(addr, listen_port) {
        DIAL_SKIPPED_SELF.fetch_add(1, AtomicOrdering::Relaxed);
        if traced {
            info!("[dialtrace] {} SKIPPED self-dial", addr);
        }
        return DialOutcome::Skipped;
    }
    // Skip if we're already connected to this peer on this torrent. The dial
    // queue checked this before pacing, but a session may have come up while
    // the dial waited, and other callers come straight here.
    if torrent.peers.contains_key(&addr) || torrent.peers.has_listen_addr(&addr) {
        DIAL_SKIPPED_CONNECTED.fetch_add(1, AtomicOrdering::Relaxed);
        if traced {
            info!("[dialtrace] {} SKIPPED already connected", addr);
        }
        return DialOutcome::Skipped;
    }
    // Skip if another dial_peer task is already in flight for (info_hash, addr).
    let inflight_key = (torrent.info_hash, addr);
    if !dial_inflight().insert(inflight_key) {
        DIAL_SKIPPED_INFLIGHT.fetch_add(1, AtomicOrdering::Relaxed);
        if traced {
            info!(
                "[dialtrace] {} SKIPPED inflight (stale entry never cleared?)",
                addr
            );
        }
        return DialOutcome::Skipped;
    }
    let _dial_guard = DialInflightGuard(inflight_key);

    DIAL_ATTEMPTED.fetch_add(1, AtomicOrdering::Relaxed);

    let (cs, fast_ext, lt_ext, remote_peer_id, is_encrypted) = match open_peer(
        addr,
        &utp_socket,
        &torrent.info_hash,
        &peer_id,
        egress,
        torrent.policy(),
        traced,
    )
    .await
    {
        Some(v) => {
            DIAL_HANDSHAKE_OK.fetch_add(1, AtomicOrdering::Relaxed);
            v
        }
        None => {
            DIAL_HANDSHAKE_FAIL.fetch_add(1, AtomicOrdering::Relaxed);
            if traced {
                info!("[dialtrace] {} all legs exhausted, no session", addr);
            }
            return DialOutcome::Failed;
        }
    };
    if traced {
        info!(
            "[dialtrace] {} session starting (encrypted={})",
            addr, is_encrypted
        );
    }
    let framed = crate::wire::codec::peer_framed(cs);
    let remote_seed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    crate::peer::session::run_noting_seed(
        framed,
        addr,
        torrent,
        disk,
        peer_id,
        remote_peer_id,
        is_encrypted,
        fast_ext,
        lt_ext,
        utp_socket,
        listen_port,
        true,
        Some(remote_seed.clone()),
    )
    .await;
    DialOutcome::SessionEnded {
        peer_was_seed: remote_seed.load(AtomicOrdering::Relaxed),
    }
}

/// ⚠️ SELF_IPS and OWN_IPS are process-wide and `cargo test` runs tests in
/// parallel: every test that writes either takes this one lock. Two modules
/// each had their own, so a test here could clear the set another was
/// asserting on.
#[cfg(test)]
static SELF_IP_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
fn self_ip_test_lock() -> std::sync::MutexGuard<'static, ()> {
    SELF_IP_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod self_ip_tests {
    use super::*;
    use std::net::IpAddr;

    /// ⭐ The regression of 2026-08-29: production held only the public IPv4 in
    /// the pushed set, so every address we held in v6 was invisible to the
    /// filter and the hoard dialled its own listener. The discovered set must
    /// cover us on its own, with nothing pushed at all.
    #[test]
    fn discovered_addresses_stand_alone_without_a_push() {
        let _g = self_ip_test_lock();
        set_self_ips(vec![]);
        let mine: IpAddr = "2a01:db8::200".parse().unwrap();
        *OWN_IPS.write().unwrap() = vec![mine];
        assert!(
            is_self_ip(mine),
            "a discovered address must be recognised as ours"
        );
        *OWN_IPS.write().unwrap() = vec![];
    }

    /// An agent must still be able to reach ANOTHER agent on the same host:
    /// the same address on a different port is not us. Two copies of one
    /// torrent across two engines share bandwidth that way.
    #[test]
    fn same_address_other_port_is_another_agent() {
        let _g = self_ip_test_lock();
        let mine: IpAddr = "2a01:db8::200".parse().unwrap();
        *OWN_IPS.write().unwrap() = vec![mine];
        let ours = std::net::SocketAddr::new(mine, 16172);
        let neighbour = std::net::SocketAddr::new(mine, 16171);
        assert!(
            is_self_dial(ours, 16172),
            "our own address on our own port is us"
        );
        assert!(
            !is_self_dial(neighbour, 16172),
            "another engine's port must stay dialable"
        );
        *OWN_IPS.write().unwrap() = vec![];
    }

    #[test]
    fn a_pushed_address_still_counts() {
        let _g = self_ip_test_lock();
        let pushed: IpAddr = "203.0.113.7".parse().unwrap();
        set_self_ips(vec![pushed]);
        assert!(is_self_ip(pushed));
        set_self_ips(vec![]);
    }

    /// Link-local and loopback are never reachable from a swarm, so they can
    /// never arrive as a peer; keeping them would only pad the list.
    #[cfg(target_os = "linux")]
    #[test]
    fn discovery_keeps_only_global_scope() {
        let _g = self_ip_test_lock();
        refresh_own_ips();
        for ip in OWN_IPS.read().unwrap().iter() {
            if let IpAddr::V6(v6) = ip {
                assert!(!v6.is_loopback(), "{v6} is loopback");
                assert!(v6.segments()[0] & 0xffc0 != 0xfe80, "{v6} is link-local");
            }
        }
    }
}

#[cfg(test)]
mod self_dial_tests {
    use super::*;
    use std::net::{IpAddr, SocketAddr};

    /// The lock every test writing SELF_IPS or OWN_IPS shares, the env-seed
    /// test included (`self_ip_test_lock`).
    fn ip_guard() -> std::sync::MutexGuard<'static, ()> {
        self_ip_test_lock()
    }

    ///
    /// This filter is the one that mattered: production ran with only the
    /// public IPv4 in the pushed set, so every v6 address the host held was
    /// invisible, and the hoard dialled its own listener 7342 times.
    #[test]
    fn the_self_dial_filter_covers_every_way_an_address_can_be_ours() {
        let _lock = ip_guard();
        let v4: IpAddr = "93.184.216.34".parse().unwrap();
        let v6: IpAddr = "2606:2800:220:1:248:1893:25c8:1946".parse().unwrap();
        let other: IpAddr = "45.33.32.156".parse().unwrap();

        set_self_ips(vec![v4, v6]);

        assert!(is_self_ip(v4), "a pushed v4 is ours");
        assert!(is_self_ip(v6), "a pushed v6 is ours");
        assert!(!is_self_ip(other), "somebody else is not ours");

        // ⭐ An IPv4-mapped v6 (::ffff:a.b.c.d) is the SAME host. A peer list
        // that hands it back in mapped form must still be filtered, or the
        // whole point of the filter is lost on a dual-stack box.
        let mapped: IpAddr = "::ffff:93.184.216.34".parse().unwrap();
        assert!(is_self_ip(mapped), "a v4-mapped v6 is the same address");

        // The port matters for a DIAL: our address on another port is another
        // service, not us. Only our own listen port is a self-dial.
        assert!(is_self_dial(SocketAddr::new(v4, 16371), 16371));
        assert!(
            !is_self_dial(SocketAddr::new(v4, 6881), 16371),
            "another port is not our listener"
        );
        assert!(
            !is_self_dial(SocketAddr::new(other, 16371), 16371),
            "another host is not us"
        );

        // What the panel shows: the pushed set and the observed set, apart.
        let (pushed, own) = self_ip_sets();
        assert!(
            pushed.iter().any(|s| s == "93.184.216.34"),
            "got {pushed:?}"
        );
        assert!(
            !own.iter().any(|s| s == "93.184.216.34"),
            "a pushed address is not reported as observed: {own:?}"
        );

        // Replacing the set REPLACES it: an address that is no longer ours
        // must stop being filtered, or a reassigned IP is unreachable forever.
        set_self_ips(vec![other]);
        assert!(is_self_ip(other));
        assert!(!is_self_ip(v4), "the old address is no longer ours");

        // An empty set filters nothing rather than everything.
        set_self_ips(vec![]);
        assert!(!is_self_ip(v4));
        assert!(!is_self_ip(other));
    }

    /// The env seed is how a container gets its own addresses before the
    /// control plane has said anything. Garbage entries are skipped rather
    /// than poisoning the list.
    #[test]
    fn the_env_seed_takes_the_addresses_it_can_parse_and_skips_the_rest() {
        let _lock = ip_guard();
        std::env::set_var("TYPHON_SELF_IPS", "93.184.216.34, not-an-ip ,45.33.32.156");
        seed_self_ips_from_env();
        let (pushed, _) = self_ip_sets();
        assert!(
            pushed.iter().any(|s| s == "93.184.216.34"),
            "got {pushed:?}"
        );
        assert!(pushed.iter().any(|s| s == "45.33.32.156"), "got {pushed:?}");
        assert!(!pushed.iter().any(|s| s == "not-an-ip"));
        std::env::remove_var("TYPHON_SELF_IPS");
        set_self_ips(vec![]);
    }

    /// ⭐ An empty env var must NOT wipe a set that was pushed in: the seed is
    /// a supplement, and clearing on empty would undo the control plane.
    #[test]
    fn an_empty_env_seed_leaves_the_pushed_set_alone() {
        let _lock = ip_guard();
        let pushed: std::net::IpAddr = "93.184.216.34".parse().unwrap();
        set_self_ips(vec![pushed]);
        std::env::remove_var("TYPHON_SELF_IPS");
        seed_self_ips_from_env();
        assert!(is_self_ip(pushed), "unset: the pushed address is kept");
        // Set and empty, or with nothing in it that is an address.
        for empty in ["", " , ", "not-an-ip"] {
            std::env::set_var("TYPHON_SELF_IPS", empty);
            seed_self_ips_from_env();
            assert!(is_self_ip(pushed), "{empty:?}: the pushed address is kept");
        }
        std::env::remove_var("TYPHON_SELF_IPS");
        set_self_ips(vec![]);
    }

    #[test]
    fn a_tracker_url_yields_its_host_for_the_counters() {
        assert_eq!(
            crate::rpc::dispatch::tracker_host_of("https://tracker.example/announce?passkey=x"),
            "tracker.example"
        );
    }
}

#[cfg(test)]
mod per_engine_dial_tests {
    use super::*;
    use crate::torrent::meta::{PeerStats, TorrentMeta};

    fn torrent_of(limiter: &Arc<dial_limiter::DialLimiter>, n: u8) -> Arc<TorrentState> {
        let t = Arc::new(TorrentState::new(
            TorrentMeta {
                info_hash: [n; 20],
                name: "t".into(),
                num_pieces: 1,
                piece_length: 16384,
                total_size: 16384,
                files: Vec::new(),
                trackers: Vec::new(),
                url_list: Vec::new(),
                private: false,
                multi_file: false,
                info_dict_len: 0,
                v2: false,
                renames: Default::default(),
            },
            std::path::PathBuf::from("/tmp"),
            false,
        ));
        let _ = t.limiter.set(limiter.clone());
        t
    }

    /// ⭐ An engine's dial queue is bounded: peers pushed faster than the pacer
    /// lets them out are dropped and counted, not held without limit. Here the
    /// pacer lets one dial out every 1000 s and 10 000 are pushed.
    #[tokio::test]
    async fn a_dial_queue_fed_faster_than_it_drains_drops_the_excess() {
        let limiter = engine(0.001);
        let t = torrent_of(&limiter, 9);
        let before = DIAL_ENQUEUE_DROPPED.load(AtomicOrdering::Relaxed);
        for i in 0..10_000u32 {
            let peer = std::net::SocketAddr::from(([192, 0, 2, 1], 1024 + (i % 60000) as u16));
            enqueue_dial(peer, t.clone());
        }
        let dropped = DIAL_ENQUEUE_DROPPED.load(AtomicOrdering::Relaxed) - before;
        assert!(
            dropped >= 5000,
            "only {dropped} of 10000 dropped: the queue kept the rest"
        );
    }

    /// An engine with its dial queue running at `rate` dials/s.
    fn engine(rate: f64) -> Arc<dial_limiter::DialLimiter> {
        let root = std::env::temp_dir().join(format!("typhon-dialq-{}", std::process::id()));
        std::fs::create_dir_all(root.join("r")).unwrap();
        let disk = Arc::new(crate::disk::DiskManager::new(1));
        let mgr = Arc::new(crate::torrent::TorrentManager::new(
            root.to_string_lossy().into_owned(),
            root.join("r").to_string_lossy().into_owned(),
            disk.clone(),
        ));
        let limiter = Arc::new(dial_limiter::DialLimiter::default());
        limiter.set_max_dials_per_sec(rate);
        start_announce_loop(
            disk,
            Vec::new(),
            crate::peer::UtpHandle::off(),
            rate,
            limiter.clone(),
            mgr,
        );
        limiter
    }

    /// Wait until `done` holds, or fail after `secs`.
    async fn until(secs: u64, what: &str, done: impl Fn() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
        while !done() {
            assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn peer(n: u16) -> std::net::SocketAddr {
        std::net::SocketAddr::from(([192, 0, 2, 50], 2000 + n))
    }

    /// ⭐ A re-announce mostly returns peers we already hold. Those are dropped
    /// before the pacer, so they cost no slot: here the pacer lets one dial
    /// out every 1000 s, and fifty connected peers still clear the queue.
    /// Taking the slot first parks the queue on the first of them.
    #[tokio::test]
    async fn a_peer_already_connected_does_not_spend_a_pacing_slot() {
        let limiter = engine(0.001);
        let t = torrent_of(&limiter, 31);
        for n in 0..50 {
            let s = PeerStats::new(peer(n), [7; 20], "test".into(), false, false);
            t.peers.insert(peer(n), Arc::new(s));
        }
        let before = DIAL_SKIPPED_CONNECTED.load(AtomicOrdering::Relaxed);
        for n in 0..50 {
            enqueue_dial(peer(n), t.clone());
        }
        until(10, "the connected peers to be skipped", || {
            DIAL_SKIPPED_CONNECTED.load(AtomicOrdering::Relaxed) - before >= 50
        })
        .await;
        assert_eq!(limiter.delayed(), 0, "a connected peer waited on the pacer");
    }

    /// A peer that dialled us sits under an ephemeral port; its listen port
    /// is where a dial would go, and would only make the duplicate again.
    #[tokio::test]
    async fn a_dial_to_a_connected_peers_listen_port_does_not_spend_a_pacing_slot() {
        let limiter = engine(0.001);
        let t = torrent_of(&limiter, 34);
        let s = PeerStats::new(
            "203.0.113.1:51000".parse().unwrap(),
            [7; 20],
            "test".into(),
            false,
            false,
        );
        s.listen_port.store(6881, AtomicOrdering::Relaxed);
        t.peers.insert(s.addr, Arc::new(s));
        let before = DIAL_SKIPPED_CONNECTED.load(AtomicOrdering::Relaxed);
        enqueue_dial("203.0.113.1:6881".parse().unwrap(), t.clone());
        until(10, "the listen port to be skipped", || {
            DIAL_SKIPPED_CONNECTED.load(AtomicOrdering::Relaxed) > before
        })
        .await;
        assert_eq!(limiter.delayed(), 0, "a connected peer waited on the pacer");
    }

    /// A duplicate dropped at the start of its session ends the dial as a
    /// session that ran, never as a failure, so a download backs nothing off.
    #[test]
    fn a_download_backs_off_only_a_failed_dial() {
        assert_eq!(pause_after(DialOutcome::Failed, false), Some(Pause::Failed));
        for peer_was_seed in [false, true] {
            let ended = DialOutcome::SessionEnded { peer_was_seed };
            assert_eq!(pause_after(ended, false), None);
        }
        assert_eq!(pause_after(DialOutcome::Skipped, false), None);
        assert_eq!(pause_after(DialOutcome::Skipped, true), None);
    }

    /// A seed backs off a peer that was a seed itself, and no other: one still
    /// downloading from us is dialled again at once.
    #[test]
    fn a_seed_backs_off_only_a_peer_that_was_a_seed() {
        let ended = |peer_was_seed| DialOutcome::SessionEnded { peer_was_seed };
        assert_eq!(pause_after(ended(true), true), Some(Pause::NothingToTake));
        assert_eq!(pause_after(ended(false), true), None);
    }

    /// Complete by status, not by `seed_mode`, which stays set after a recheck
    /// finds pieces missing; stopped or removed torrents are not seeding.
    #[tokio::test]
    async fn only_a_complete_running_torrent_is_seeding() {
        use crate::torrent::meta::TorrentStatus;
        let limiter = engine(0.0);
        let t = torrent_of(&limiter, 36);
        let set = |s: TorrentStatus| t.status.store(s as u8, AtomicOrdering::Relaxed);
        set(TorrentStatus::Downloading);
        assert!(!is_only_seeding(&t));
        // A seed-only torrent never asks for a piece, complete or not: it is
        // `Downloading` while it is incomplete, and takes nothing from a seed.
        t.seed_only.store(true, AtomicOrdering::Relaxed);
        assert!(is_only_seeding(&t), "seed-only, incomplete");
        t.seed_only.store(false, AtomicOrdering::Relaxed);
        set(TorrentStatus::Seeding);
        assert!(is_only_seeding(&t));
        t.is_paused.store(true, AtomicOrdering::Relaxed);
        assert!(!is_only_seeding(&t), "stopped");
        t.is_paused.store(false, AtomicOrdering::Relaxed);
        t.is_removed.store(true, AtomicOrdering::Relaxed);
        assert!(!is_only_seeding(&t), "removed");
        t.is_removed.store(false, AtomicOrdering::Relaxed);
        // A recheck that found pieces missing: seed_mode is left set.
        set(TorrentStatus::Downloading);
        assert!(!is_only_seeding(&t), "no longer complete");
    }

    /// Dials `n` as a seeding torrent, has the peer hang up after its
    /// handshake (a bitfield first when `peer_has_all`), then dials it again.
    /// Whether the second dial reached the peer.
    async fn seed_redials(n: u8, peer_has_all: bool) -> bool {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let limiter = engine(0.0);
        let mut t = torrent_of(&limiter, n);
        Arc::get_mut(&mut t).expect("not shared yet").seed_mode = true;
        t.status.store(
            crate::torrent::meta::TorrentStatus::Seeding as u8,
            AtomicOrdering::Relaxed,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        enqueue_dial(addr, t.clone());
        let (mut s, _) = tokio::time::timeout(Duration::from_secs(30), listener.accept())
            .await
            .expect("never dialled")
            .unwrap();
        // A handshake, then the peer hangs up: a session that ran.
        let mut hello = [0u8; 68];
        s.read_exact(&mut hello).await.unwrap();
        hello[48..].copy_from_slice(&[7; 20]);
        s.write_all(&hello).await.unwrap();
        if peer_has_all {
            // One piece, and the peer has it: a seed.
            s.write_all(&[0, 0, 0, 2, 5, 0x80]).await.unwrap();
        }
        // Let the engine read what was sent before the hang-up.
        tokio::time::sleep(Duration::from_millis(300)).await;
        s.shutdown().await.unwrap();
        // Read until the engine closes its end: the session is over.
        let mut rest = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut rest)).await;
        tokio::time::sleep(Duration::from_millis(500)).await;

        enqueue_dial(addr, t.clone());
        tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .is_ok()
    }

    /// ⭐ A seeding torrent does not dial another seed again as soon as its
    /// session ends, however often the DHT names it.
    #[tokio::test]
    async fn a_seed_does_not_redial_a_seed_whose_session_just_ended() {
        assert!(
            !seed_redials(35, true).await,
            "the seed was dialled again at once"
        );
    }

    /// ⭐ A seed left alone because the torrent only served is dialled as soon as
    /// the torrent may download: lifting seed-only must not leave it without the
    /// seeds it just hung up on until a later announce names them again.
    #[tokio::test]
    async fn lifting_seed_only_dials_the_seeds_it_had_left_alone() {
        use crate::torrent::meta::TorrentStatus;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let limiter = engine(0.0);
        let t = torrent_of(&limiter, 38);
        t.status
            .store(TorrentStatus::Downloading as u8, AtomicOrdering::Relaxed);
        t.seed_only.store(true, AtomicOrdering::Relaxed);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        enqueue_dial(addr, t.clone());
        let (mut s, _) = tokio::time::timeout(Duration::from_secs(30), listener.accept())
            .await
            .expect("never dialled")
            .unwrap();
        let mut hello = [0u8; 68];
        s.read_exact(&mut hello).await.unwrap();
        hello[48..].copy_from_slice(&[7; 20]);
        s.write_all(&hello).await.unwrap();
        // One piece, and the peer has it: a seed, which the engine hangs up on.
        s.write_all(&[0, 0, 0, 2, 5, 0x80]).await.unwrap();
        let mut rest = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut rest)).await;
        tokio::time::sleep(Duration::from_millis(500)).await;

        enqueue_dial(addr, t.clone());
        assert!(
            tokio::time::timeout(Duration::from_secs(2), listener.accept())
                .await
                .is_err(),
            "control: still seed-only, the seed is left alone"
        );
        t.seed_only.store(false, AtomicOrdering::Relaxed);
        enqueue_dial(addr, t.clone());
        assert!(
            tokio::time::timeout(Duration::from_secs(10), listener.accept())
                .await
                .is_ok(),
            "the torrent downloads now, and its seed was still left alone"
        );
    }

    /// A peer that still lacks pieces is not one to wait on: it is dialled
    /// again at once, as a download would.
    #[tokio::test]
    async fn a_seed_redials_a_peer_that_is_still_downloading() {
        assert!(
            seed_redials(37, false).await,
            "a peer that still wants pieces was left alone"
        );
    }

    /// The same for a peer whose dial is already in flight.
    #[tokio::test]
    async fn a_peer_already_being_dialled_does_not_spend_a_pacing_slot() {
        let limiter = engine(0.001);
        let t = torrent_of(&limiter, 32);
        let guards: Vec<_> = (0..50)
            .map(|n| {
                let key = (t.info_hash, peer(n));
                dial_inflight().insert(key);
                DialInflightGuard(key)
            })
            .collect();
        let before = DIAL_SKIPPED_INFLIGHT.load(AtomicOrdering::Relaxed);
        for n in 0..50 {
            enqueue_dial(peer(n), t.clone());
        }
        until(10, "the in-flight peers to be skipped", || {
            DIAL_SKIPPED_INFLIGHT.load(AtomicOrdering::Relaxed) - before >= 50
        })
        .await;
        assert_eq!(
            limiter.delayed(),
            0,
            "an in-flight peer waited on the pacer"
        );
        drop(guards);
    }

    /// ⭐ A peer whose dial failed is not dialled again when the next tracker,
    /// DHT or LSD answer hands it back. Nothing listens on port 1, so the
    /// first dial fails; the repeats that follow are skipped and counted.
    #[tokio::test]
    async fn a_peer_that_failed_is_not_redialled_by_the_next_repeat() {
        let limiter = engine(0.0);
        let t = torrent_of(&limiter, 33);
        let dead: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let before = DIAL_SKIPPED_BACKOFF.load(AtomicOrdering::Relaxed);
        enqueue_dial(dead, t.clone());
        until(30, "the failed peer to be skipped on a repeat", || {
            // Repeats arrive while the first dial is in flight (skipped as
            // in flight) and after it failed (skipped as backing off).
            enqueue_dial(dead, t.clone());
            DIAL_SKIPPED_BACKOFF.load(AtomicOrdering::Relaxed) > before
        })
        .await;
    }

    /// ⭐ A peer an operator names again is dialled again, backoff or not:
    /// whatever made it fail may be what they just fixed.
    #[tokio::test]
    async fn a_peer_named_on_purpose_is_dialled_despite_its_backoff() {
        let limiter = engine(0.0);
        let t = torrent_of(&limiter, 34);
        // Bound and not listening: the first dial fails, and no other test can
        // take the port before the peer comes up on it.
        let peer = tokio::net::TcpSocket::new_v4().unwrap();
        peer.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = peer.local_addr().unwrap();
        let before = DIAL_SKIPPED_BACKOFF.load(AtomicOrdering::Relaxed);
        enqueue_dial(addr, t.clone());
        until(30, "the failed peer to be skipped on a repeat", || {
            enqueue_dial(addr, t.clone());
            DIAL_SKIPPED_BACKOFF.load(AtomicOrdering::Relaxed) > before
        })
        .await;
        // Backing off now. The peer comes up, and is named again on purpose.
        let listener = peer.listen(16).unwrap();
        enqueue_explicit_dial(addr, t.clone());
        let accepted = tokio::time::timeout(Duration::from_secs(30), listener.accept()).await;
        assert!(
            matches!(accepted, Ok(Ok(_))),
            "the explicit dial was held back by the backoff"
        );
    }

    /// Each engine's torrents reach that engine's queue, so a dial leaves with
    /// that engine's binding. 4.3 sent every engine's dials to the first one.
    #[test]
    fn a_torrent_dials_through_its_own_engine() {
        let (a, b) = (
            Arc::new(dial_limiter::DialLimiter::default()),
            Arc::new(dial_limiter::DialLimiter::default()),
        );
        let (tx_a, mut rx_a) = tokio::sync::mpsc::channel(8);
        let (tx_b, mut rx_b) = tokio::sync::mpsc::channel(8);
        {
            let mut map = ENGINE_DIAL_TX
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            map.insert(Arc::as_ptr(&a) as usize, tx_a);
            map.insert(Arc::as_ptr(&b) as usize, tx_b);
        }
        let _keys = dial_keys_guard(&[Arc::as_ptr(&a) as usize, Arc::as_ptr(&b) as usize]);
        let peer: std::net::SocketAddr = "192.0.2.1:6881".parse().unwrap();
        enqueue_dial(peer, torrent_of(&b, 2));
        assert!(rx_a.try_recv().is_err(), "engine A got B's dial");
        assert_eq!(rx_b.try_recv().unwrap().1.info_hash, [2u8; 20]);
        enqueue_dial(peer, torrent_of(&a, 1));
        assert_eq!(rx_a.try_recv().unwrap().1.info_hash, [1u8; 20]);
    }
}

#[cfg(test)]
mod socks_dial_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A SOCKS5 server on loopback that records every CONNECT target and
    /// answers each with `reply` (0 = granted, anything else = refused).
    /// Granted connections are held open and never spoken to again.
    async fn fake_socks5(
        reply: u8,
    ) -> (
        std::net::SocketAddr,
        Arc<std::sync::Mutex<Vec<std::net::SocketAddr>>>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen: Arc<std::sync::Mutex<Vec<std::net::SocketAddr>>> = Default::default();
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    return;
                };
                let log = log.clone();
                tokio::spawn(async move {
                    let mut hdr = [0u8; 2];
                    s.read_exact(&mut hdr).await.ok()?;
                    let mut methods = vec![0u8; hdr[1] as usize];
                    s.read_exact(&mut methods).await.ok()?;
                    s.write_all(&[5, 0]).await.ok()?;
                    let mut req = [0u8; 4];
                    s.read_exact(&mut req).await.ok()?;
                    let ip: std::net::IpAddr = match req[3] {
                        1 => {
                            let mut b = [0u8; 4];
                            s.read_exact(&mut b).await.ok()?;
                            b.into()
                        }
                        4 => {
                            let mut b = [0u8; 16];
                            s.read_exact(&mut b).await.ok()?;
                            b.into()
                        }
                        _ => return None,
                    };
                    let mut port = [0u8; 2];
                    s.read_exact(&mut port).await.ok()?;
                    log.lock()
                        .unwrap()
                        .push((ip, u16::from_be_bytes(port)).into());
                    s.write_all(&[5, reply, 0, 1, 0, 0, 0, 0, 0, 0])
                        .await
                        .ok()?;
                    if reply == 0 {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                    Some(())
                });
            }
        });
        (addr, seen)
    }

    fn proxied(proxy: std::net::SocketAddr) -> crate::netpin::Egress {
        crate::netpin::Egress {
            socks5: Some(Arc::new((proxy.ip().to_string(), proxy.port(), None))),
            ..Default::default()
        }
    }

    /// ⭐ The dial reaches the peer THROUGH the proxy: the proxy is asked for
    /// the peer's address, and no socket goes to the peer itself. v4 and v6
    /// alike -- this was documented as "v6 dials" and never wired at all.
    #[tokio::test]
    async fn a_peer_dial_goes_through_the_proxy() {
        let (proxy, seen) = fake_socks5(0).await;
        for peer in ["203.0.113.9:6881", "[2001:db8::9]:6881"] {
            let peer: std::net::SocketAddr = peer.parse().unwrap();
            let t = try_tcp(peer, &proxied(proxy)).await;
            assert!(
                t.is_some(),
                "the proxy granted {peer}, the dial must succeed"
            );
            assert!(
                seen.lock().unwrap().contains(&peer),
                "the proxy was asked for {peer}: {:?}",
                seen.lock().unwrap()
            );
        }
    }

    /// A TCP listener and a UDP socket on the same loopback port.
    ///
    /// Windows keeps whole ranges of ports from one protocol and not from the
    /// other (WSAEACCES), and may hand out neighbouring ports one after the
    /// other, so asking the same protocol again can stay inside the range. The
    /// two take turns choosing the port.
    async fn tcp_and_udp_on_one_port() -> (tokio::net::TcpListener, tokio::net::UdpSocket) {
        let mut last = None;
        for i in 0..100 {
            let refused = if i % 2 == 0 {
                let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
                match tokio::net::TcpListener::bind(udp.local_addr().unwrap()).await {
                    Ok(tcp) => return (tcp, udp),
                    Err(e) => e,
                }
            } else {
                let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                match tokio::net::UdpSocket::bind(tcp.local_addr().unwrap()).await {
                    Ok(udp) => return (tcp, udp),
                    Err(e) => e,
                }
            };
            last = Some(refused);
        }
        panic!("no port takes both TCP and UDP: {last:?}");
    }

    /// ⭐⭐ Fail closed. The proxy refuses, and NOTHING leaves for the peer
    /// directly: no TCP connection reaches its listener, no uTP SYN reaches
    /// its UDP port. Before 4.4 a refused SOCKS dial fell through to uTP in
    /// the clear -- the home address handed to exactly the peers the proxy
    /// was hiding it from.
    #[tokio::test]
    async fn a_refused_dial_is_never_retried_directly() {
        let (proxy, seen) = fake_socks5(2).await;
        // The peer: a TCP listener and a UDP socket on one port, both counting.
        let (tcp, udp) = tcp_and_udp_on_one_port().await;
        let peer = tcp.local_addr().unwrap();
        let utp = librqbit_utp::UtpSocketUdp::new_udp("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();

        let policy = crate::peer::extension::PeerPolicy::default();
        let out = open_peer(
            peer,
            &Some(utp),
            &[7u8; 20],
            &[8u8; 20],
            &proxied(proxy),
            &policy,
            false,
        )
        .await;
        assert!(out.is_none(), "the proxy refused: the dial has failed");
        assert!(
            !seen.lock().unwrap().is_empty(),
            "the attempt went to the proxy"
        );

        let quiet = Duration::from_millis(500);
        assert!(
            tokio::time::timeout(quiet, tcp.accept()).await.is_err(),
            "a direct TCP dial reached the peer"
        );
        let mut buf = [0u8; 64];
        assert!(
            tokio::time::timeout(quiet, udp.recv_from(&mut buf))
                .await
                .is_err(),
            "a direct uTP packet reached the peer"
        );
    }

    /// The control for the test above: the same peer, no proxy, and the
    /// listener DOES see the dial. Without it, "nothing arrived" could just
    /// mean the fixture cannot receive anything.
    #[tokio::test]
    async fn without_a_proxy_the_same_peer_is_dialled_directly() {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = tcp.local_addr().unwrap();
        let dial = tokio::spawn(async move {
            try_tcp(peer, &crate::netpin::Egress::default())
                .await
                .is_some()
        });
        assert!(tokio::time::timeout(Duration::from_secs(3), tcp.accept())
            .await
            .is_ok());
        assert!(dial.await.unwrap());
    }

    /// Only the Linux device-pin test below uses this.
    #[cfg(target_os = "linux")]
    fn on_device(device: &str) -> crate::netpin::Egress {
        crate::netpin::Egress {
            device: device.into(),
            ..Default::default()
        }
    }

    /// ⭐⭐ Fail closed on the device. The peer is on loopback and answers: only
    /// the pin can stop the dial. A device that does not exist (interface
    /// down, renamed, tunnel gone) must end the dial with no connection made,
    /// not leave by the default route. The control pins to `lo`, which exists,
    /// and the same listener DOES see the dial -- so "nothing arrived" is the
    /// pin's doing and not a fixture that cannot receive.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_dial_pinned_to_a_missing_device_makes_no_connection() {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = tcp.local_addr().unwrap();

        let dial = tokio::spawn(async move { try_tcp(peer, &on_device("lo")).await.is_some() });
        assert!(
            tokio::time::timeout(Duration::from_secs(3), tcp.accept())
                .await
                .is_ok(),
            "control: a dial pinned to lo reaches the loopback peer"
        );
        assert!(dial.await.unwrap());

        let gone = on_device("hy-nodev0");
        assert!(try_tcp(peer, &gone).await.is_none(), "dial succeeded");
        assert!(
            tokio::time::timeout(Duration::from_millis(500), tcp.accept())
                .await
                .is_err(),
            "a socket for a missing device reached the peer"
        );
    }

    /// Through a SOCKS5 proxy the first hop is pinned too: with the device
    /// gone the proxy is never contacted, and nothing goes to the peer.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_proxied_dial_on_a_missing_device_reaches_neither_proxy_nor_peer() {
        let (proxy, seen) = fake_socks5(0).await;
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = tcp.local_addr().unwrap();
        let egress = crate::netpin::Egress {
            device: "hy-nodev0".into(),
            ..proxied(proxy)
        };
        assert!(try_tcp(peer, &egress).await.is_none());
        assert!(
            seen.lock().unwrap().is_empty(),
            "the proxy was reached on a missing device"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(500), tcp.accept())
                .await
                .is_err(),
            "a direct dial reached the peer"
        );
        // Control: pinned to lo, the proxy is reached.
        let egress = crate::netpin::Egress {
            device: "lo".into(),
            ..proxied(proxy)
        };
        assert!(try_tcp(peer, &egress).await.is_some());
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// What each connection to a fake peer opened with: `true` = the plaintext
    /// BitTorrent handshake, `false` = anything else (an MSE key exchange).
    /// Every connection is read once and dropped, so the dial moves to its next
    /// leg at once.
    async fn dial_openings(mode: &str) -> Vec<bool> {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = tcp.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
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
                    let plain = matches!(n, Ok(Ok(20))) && buf == *b"\x13BitTorrent protocol";
                    log.lock().unwrap().push(plain);
                });
            }
        });
        let policy = crate::peer::extension::PeerPolicy::default();
        policy.set_encryption(mode);
        let out = open_peer(
            peer,
            &None,
            &[7u8; 20],
            &[8u8; 20],
            &crate::netpin::Egress::default(),
            &policy,
            false,
        )
        .await;
        assert!(out.is_none(), "the fake peer completes no handshake");
        tokio::time::sleep(Duration::from_millis(200)).await;
        let v = seen.lock().unwrap().clone();
        v
    }

    /// `peer_encryption = allow` is what every install has run with: plaintext
    /// first, MSE only as the fallback.
    #[tokio::test]
    async fn encryption_allow_dials_plaintext_then_mse() {
        assert_eq!(dial_openings("allow").await, vec![true, false]);
        assert_eq!(dial_openings("").await, vec![true, false], "absent = allow");
        assert_eq!(
            dial_openings("nonsense").await,
            vec![true, false],
            "a typo is allow, not require"
        );
    }

    /// `prefer` tries MSE first and falls back to plaintext.
    #[tokio::test]
    async fn encryption_prefer_dials_mse_then_plaintext() {
        assert_eq!(dial_openings("prefer").await, vec![false, true]);
    }

    /// `require` never puts a plaintext handshake on the wire.
    #[tokio::test]
    async fn encryption_require_never_dials_plaintext() {
        assert_eq!(dial_openings("require").await, vec![false]);
    }

    /// Parent-compatible control: with the default policy a dial opens in the
    /// clear and falls back to MSE ([plain, mse]). Uses no `peer_encryption`
    /// symbol, so it also runs on the code before the option existed.
    #[tokio::test]
    async fn the_default_policy_dials_plaintext_then_mse() {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = tcp.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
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
        let policy = crate::peer::extension::PeerPolicy::default();
        let out = open_peer(
            peer,
            &None,
            &[7u8; 20],
            &[8u8; 20],
            &crate::netpin::Egress::default(),
            &policy,
            false,
        )
        .await;
        assert!(out.is_none());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(*seen.lock().unwrap(), vec![true, false]);
    }
}

#[cfg(test)]
mod audit_v_d107 {
    use super::*;
    use crate::torrent::meta::TorrentMeta;

    fn torrent_of(limiter: Option<&Arc<dial_limiter::DialLimiter>>, n: u8) -> Arc<TorrentState> {
        let t = Arc::new(TorrentState::new(
            TorrentMeta {
                info_hash: [n; 20],
                name: "t".into(),
                num_pieces: 1,
                piece_length: 16384,
                total_size: 16384,
                files: Vec::new(),
                trackers: Vec::new(),
                url_list: Vec::new(),
                private: false,
                multi_file: false,
                info_dict_len: 0,
                v2: false,
                renames: Default::default(),
            },
            std::path::PathBuf::from("/tmp"),
            false,
        ));
        if let Some(l) = limiter {
            let _ = t.limiter.set(l.clone());
        }
        t
    }

    /// A torrent whose engine has no registered queue is refused, never
    /// routed through the process-wide fallback queue.
    #[test]
    fn a_blocked_engines_dial_is_refused_not_rerouted() {
        let allowed = Arc::new(dial_limiter::DialLimiter::default());
        let blocked = Arc::new(dial_limiter::DialLimiter::default());
        let (tx_allowed, _rx_a) = tokio::sync::mpsc::channel(8);
        let (fallback, _rx_f) = tokio::sync::mpsc::channel(8);
        {
            let mut map = ENGINE_DIAL_TX
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            map.insert(Arc::as_ptr(&allowed) as usize, tx_allowed.clone());
            // `blocked` is meant to have no queue. Clear any orphan an earlier
            // test left at the address the allocator may have reused for it.
            map.remove(&(Arc::as_ptr(&blocked) as usize));
        }
        let _keys = dial_keys_guard(&[Arc::as_ptr(&allowed) as usize]);
        let _ = DIAL_TX.set(fallback);
        assert!(DIAL_TX.get().is_some());

        let got = dial_tx_for(&torrent_of(Some(&allowed), 1)).expect("allowed engine has a queue");
        assert!(got.same_channel(&tx_allowed));
        assert!(
            dial_tx_for(&torrent_of(Some(&blocked), 2)).is_none(),
            "a torrent of an unregistered engine borrowed another queue"
        );
    }

    /// Single-engine case: a torrent whose limiter is not set yet (just
    /// added) still dials through the process-wide queue.
    #[test]
    fn a_torrent_without_limiter_keeps_the_single_engine_queue() {
        let (only, _rx) = tokio::sync::mpsc::channel(8);
        let _ = DIAL_TX.set(only);
        let fallback = DIAL_TX.get().unwrap();
        let got = dial_tx_for(&torrent_of(None, 4)).expect("no limiter: fallback kept");
        assert!(got.same_channel(fallback));
    }
}

#[cfg(test)]
mod audit_d98 {
    use super::*;

    /// One torrent's DHT/LSD peers stop entering the shared queue at the
    /// quota, leaving room for another torrent's peers.
    #[test]
    fn swarm_peers_of_one_torrent_are_bounded_in_the_dial_queue() {
        let limiter = Arc::new(dial_limiter::DialLimiter::default());
        let (tx, mut rx) = tokio::sync::mpsc::channel(8192);
        ENGINE_DIAL_TX
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(Arc::as_ptr(&limiter) as usize, tx);
        let _keys = dial_keys_guard(&[Arc::as_ptr(&limiter) as usize]);
        let mk = |n: u8| {
            let t = Arc::new(TorrentState::new(
                crate::torrent::meta::TorrentMeta {
                    info_hash: [n; 20],
                    name: "t".into(),
                    num_pieces: 1,
                    piece_length: 16384,
                    total_size: 16384,
                    files: Vec::new(),
                    trackers: Vec::new(),
                    url_list: Vec::new(),
                    private: false,
                    multi_file: false,
                    info_dict_len: 0,
                    v2: false,
                    renames: Default::default(),
                },
                std::path::PathBuf::from("/tmp"),
                false,
            ));
            let _ = t.limiter.set(limiter.clone());
            t
        };
        let a = mk(0x98);
        for n in 0..3000u32 {
            let addr = std::net::SocketAddr::from((
                [198, 51, 100, (n % 250) as u8],
                1024 + (n / 250) as u16,
            ));
            enqueue_swarm_dial(addr, a.clone());
        }
        let mut queued = 0;
        while rx.try_recv().is_ok() {
            queued += 1;
        }
        assert_eq!(queued, SWARM_DIAL_QUOTA as usize, "flood not bounded");
    }

    /// ⭐ Twenty sessions of one torrent each announcing fifty peers by PEX:
    /// the per-session budgets alone would let a thousand dials into the
    /// engine's queue; the torrent's swarm quota holds them to its size.
    #[test]
    fn pex_from_many_sessions_stays_inside_the_swarm_quota() {
        let limiter = Arc::new(dial_limiter::DialLimiter::default());
        let (tx, mut rx) = tokio::sync::mpsc::channel(8192);
        ENGINE_DIAL_TX
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(Arc::as_ptr(&limiter) as usize, tx);
        let _keys = dial_keys_guard(&[Arc::as_ptr(&limiter) as usize]);
        let t = Arc::new(TorrentState::new(
            crate::torrent::meta::TorrentMeta {
                info_hash: [0x99; 20],
                name: "t".into(),
                num_pieces: 1,
                piece_length: 16384,
                total_size: 16384,
                files: Vec::new(),
                trackers: Vec::new(),
                url_list: Vec::new(),
                private: false,
                multi_file: false,
                info_dict_len: 0,
                v2: false,
                renames: Default::default(),
            },
            std::path::PathBuf::from("/tmp"),
            false,
        ));
        let _ = t.limiter.set(limiter.clone());
        let now = std::time::Instant::now();
        for session in 0..20u8 {
            let sender: std::net::IpAddr = [198, 51, 100, 200 + session % 50].into();
            let named: Vec<std::net::SocketAddr> = (0..50u16)
                .map(|n| ([198, 51, 100, session].into(), 2000 + n))
                .map(|(ip, port): (std::net::Ipv4Addr, u16)| std::net::SocketAddr::from((ip, port)))
                .collect();
            let mut budget = crate::peer::extension::PexDialBudget::default();
            crate::peer::extension::queue_pex_dials(named, sender, &t, &mut budget, now);
        }
        let mut queued = 0;
        while rx.try_recv().is_ok() {
            queued += 1;
        }
        assert_eq!(
            queued, SWARM_DIAL_QUOTA as usize,
            "1000 PEX dials from 20 sessions were not held to the torrent's quota"
        );
    }
}

#[cfg(test)]
mod dial_queue_share_tests {
    use super::*;

    type Queued = tokio::sync::mpsc::Receiver<(std::net::SocketAddr, Arc<TorrentState>, DialAsk)>;

    /// An engine whose queue, of the real size, nobody drains.
    fn stalled_engine() -> (Arc<dial_limiter::DialLimiter>, Queued, DialKeyGuard) {
        let limiter = Arc::new(dial_limiter::DialLimiter::default());
        let (tx, rx) = tokio::sync::mpsc::channel(DIAL_QUEUE_CAP);
        let key = Arc::as_ptr(&limiter) as usize;
        ENGINE_DIAL_TX
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key, tx);
        (limiter, rx, dial_keys_guard(&[key]))
    }

    fn torrent(
        limiter: &Arc<dial_limiter::DialLimiter>,
        n: u8,
        private: bool,
    ) -> Arc<TorrentState> {
        let t = Arc::new(TorrentState::new(
            crate::torrent::meta::TorrentMeta {
                info_hash: [n; 20],
                name: "t".into(),
                num_pieces: 1,
                piece_length: 16384,
                total_size: 16384,
                files: Vec::new(),
                trackers: Vec::new(),
                url_list: Vec::new(),
                private,
                multi_file: false,
                info_dict_len: 0,
                v2: false,
                renames: Default::default(),
            },
            std::path::PathBuf::from("/tmp"),
            false,
        ));
        let _ = t.limiter.set(limiter.clone());
        t
    }

    /// The IPv4 documentation ranges are refused before the queue
    /// (`may_dial_discovered`), the IPv6 one is not.
    fn addr(n: u32) -> std::net::SocketAddr {
        let ip = [0x2001, 0xdb8, 0, 0, 0, 0, (n >> 16) as u16, n as u16];
        (ip, 6881).into()
    }

    fn queued_of(rx: &mut Queued, n: u8) -> usize {
        let mut found = 0;
        while let Ok((_, t, _)) = rx.try_recv() {
            found += (t.info_hash == [n; 20]) as usize;
        }
        found
    }

    /// The peers trackers return for one torrent leave room in the engine's
    /// queue for the peers of the others. A long answer meeting a queue with
    /// room is taken whole.
    #[test]
    fn tracker_peers_of_one_torrent_leave_room_for_the_others() {
        let (limiter, mut rx, _key) = stalled_engine();
        let a = torrent(&limiter, 0xA7, false);
        for n in 0..1000 {
            enqueue_tracker_dial(addr(n), a.clone());
        }
        assert_eq!(queued_of(&mut rx, 0xA7), 1000, "one answer, room for it");
        for n in 0..20_000 {
            enqueue_tracker_dial(addr(n), a.clone());
        }
        let b = torrent(&limiter, 0xB7, true);
        for n in 0..50 {
            enqueue_tracker_dial(addr(n), b.clone());
        }
        assert_eq!(queued_of(&mut rx, 0xB7), 50, "the other torrent's peers");
    }

    /// Torrents each inside their DHT/PEX quota do not fill the queue together:
    /// a tracker's peers still enter.
    #[test]
    fn swarm_peers_of_many_torrents_leave_room_for_a_trackers() {
        let (limiter, mut rx, _key) = stalled_engine();
        for t in 0..11 {
            let t = torrent(&limiter, 0x10 + t, false);
            for n in 0..SWARM_DIAL_QUOTA {
                enqueue_swarm_dial(addr(n), t.clone());
            }
        }
        let b = torrent(&limiter, 0xB8, true);
        for n in 0..50 {
            enqueue_tracker_dial(addr(n), b.clone());
        }
        assert_eq!(queued_of(&mut rx, 0xB8), 50, "the private torrent's peers");
    }
}

#[cfg(test)]
mod unit_tests;

#[cfg(test)]
mod utp_address_family_tests {
    use super::*;
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn ipv6_is_skipped_before_dispatch_on_an_ipv4_socket() {
        let sock = UtpSocketUdp::new_udp("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        for peer in ["[2001:db8::1]:6881", "[::ffff:192.0.2.1]:6881"] {
            let addr = peer.parse().unwrap();
            let mut dial = std::pin::pin!(try_utp(addr, &sock));
            // A real connect queues work to the dispatcher and yields. A
            // family mismatch must finish before any such work is scheduled.
            assert!(matches!(
                dial.as_mut().poll(&mut Context::from_waker(Waker::noop())),
                Poll::Ready(None)
            ));
            assert!(!utp_inflight().contains(&addr));
        }
    }

    #[tokio::test]
    async fn ipv4_utp_still_connects_and_transfers() {
        let client = UtpSocketUdp::new_udp("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let server = UtpSocketUdp::new_udp("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            let (out, incoming) =
                tokio::join!(try_utp(server.bind_addr(), &client), server.accept());
            let mut out = out.expect("IPv4 uTP must remain available");
            let mut incoming = incoming.unwrap();
            out.write_all(b"utp4").await.unwrap();
            let mut bytes = [0; 4];
            incoming.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"utp4");
        })
        .await
        .expect("loopback uTP exchange timed out");
    }
}
