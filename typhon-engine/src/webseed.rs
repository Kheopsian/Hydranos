//! BEP 19 webseed — "GetRight" style HTTP seeding from the `url-list` key.
//!
//! Some publishers ship torrents that have **no BitTorrent seeder at all**:
//! the tracker only exists so downloaders find each other, and the bytes come
//! from an HTTP mirror named in `url-list`. Internet Archive is the canonical
//! case — every one of its ~88M items carries a `url-list` pointing at
//! `archive.org/download/<item>/`, and none of them has a seed. Without this
//! module such a torrent sits at 0% for ever, with no error to explain it.
//!
//! Shape: a small fixed pool of workers, NOT one task per torrent. A catalogue
//! of a million torrents cannot afford a task each, and the useful parallelism
//! is bounded by the HTTP origin anyway (measured against archive.org: 2.4 MB/s
//! at one stream, 51 MB/s at 32 — still climbing, so the cap is a courtesy as
//! much as a limit).
//!
//! Each worker claims a torrent, drives it as far as it can, and releases it.
//! Claims live in `CLAIMED` so two workers never fight over the same picker.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dashmap::{DashMap, DashSet};
use futures::stream::StreamExt;
use tracing::{info, warn};

use crate::config::EngineConfig;
use crate::disk::DiskManager;
use crate::torrent::meta::{FileEntry, InfoHash, TorrentMeta, TorrentState, TorrentStatus};
use crate::torrent::ratelimit::{self, Dir};
use crate::torrent::TorrentManager;

/// Same block size the peer path uses. Pieces are handed to the picker in
/// these units so webseed data goes through the exact bounds/alignment checks
/// that guard `receive_block` — a short or overlong HTTP body must not be able
/// to complete a piece with a hole in it.
const BLOCK_SIZE: u32 = 16384;

/// Bytes one HTTP round trip should aim to carry.
///
/// Latency against archive.org is ~2.5 s per request whatever its size, while a
/// single stream then carries 2.4-4 MB/s. A lone 512 KB piece therefore spends
/// roughly 80% of its life waiting for headers. 8 MB is the knee: transfer time
/// comes back to the same order as the latency, and 16 workers hold at most
/// 128 MB of piece buffers between them. Beyond it the curve flattens while the
/// memory keeps growing.
///
/// Most Internet Archive items are smaller than this (median 2.2 MB), so the
/// common case collapses to ONE request for the entire torrent.
const SPAN_TARGET_BYTES: u64 = 8 * 1024 * 1024;

/// Hard ceiling on pieces per span, for torrents whose piece_length is tiny
/// enough that 8 MB would mean thousands of them.
const SPAN_MAX_PIECES: usize = 64;

/// Most files (one ranged GET each) a run of pieces may touch before it stops
/// growing. A torrent of thousands of tiny files would otherwise turn one run
/// into thousands of requests to a host it does not control. A single piece
/// that straddles more files than this is still fetched: it cannot be cut
/// smaller, and the first failure ends it (see `fetch_span`).
const SPAN_MAX_FILES: usize = 64;

/// How many of a span's per-file requests may be in flight together.
///
/// BEP 19 gives one URL per file and a byte range cannot straddle two of
/// them, so a 2.2 MB Internet Archive item spread over its median 10 files
/// costs ten requests however the pieces are grouped. Measured in production:
/// issuing them in sequence gave 2.07 MB/s, matching ten round trips of
/// ~2.5 s per torrent almost exactly. Overlapping them turns those ten
/// latencies back into roughly one.
///
/// 6 keeps the engine-wide ceiling near 96 in-flight requests at the default
/// 16 workers — the neighbourhood of the 32-stream bench that reached
/// 51 MB/s without finding a limit, rather than a leap past anything
/// measured.
const SPAN_FILE_PARALLEL: usize = 6;

/// How many pieces one worker pulls before releasing a torrent back to the
/// pool. Most webseed torrents are small (Internet Archive median: 2.2 MB,
/// about 5 pieces), so this finishes the typical torrent in a single claim
/// while still letting a 20 GB item share the pool.
const MAX_PIECES_PER_CLAIM: u32 = 64;

/// Consecutive failures before a torrent is parked. A deleted or renamed item
/// answers 404 for ever; at catalogue scale that must not become a permanent
/// retry storm against the origin.
/// Refill the work queue once it drops below this.
const QUEUE_LOW: usize = 64;
/// How many candidates one walk of the catalogue gathers.
const QUEUE_TARGET: usize = 2048;

const MAX_FAILS: u32 = 5;
const PARK_SECS: u64 = 3600;

/// Wall-clock nanoseconds spent in each phase of the worker loop, summed
/// across every worker. Ratios between them are what matter: they say which
/// phase actually owns the throughput, which six rounds of reasoning about the
/// design did not manage to establish.
/// Everything the webseed workers of ONE engine share.
///
/// These were statics, which described reality while one engine meant one
/// process. In Hydra 4 race and hoard share a process: a shared claim set and
/// a shared queue would have let a hoard worker claim a race torrent, and the
/// timing counters would have reported the two engines added together under
/// whichever one was asked.
#[derive(Default)]
pub struct WebseedState {
    /// Claims, so two workers never fight over the same picker.
    claimed: DashSet<InfoHash>,
    /// Per-torrent failure count and the time to retry after.
    backoff: DashMap<InfoHash, (u32, u64)>,
    /// Candidates the scanner found, waiting for a worker.
    queue: std::sync::Mutex<VecDeque<InfoHash>>,
    t_wait: std::sync::atomic::AtomicU64,
    t_pick: std::sync::atomic::AtomicU64,
    t_fetch: std::sync::atomic::AtomicU64,
    t_feed: std::sync::atomic::AtomicU64,
    t_commit: std::sync::atomic::AtomicU64,
    n_spans: std::sync::atomic::AtomicU64,
    n_reqs: std::sync::atomic::AtomicU64,
    n_bytes: std::sync::atomic::AtomicU64,
    /// `webseed_private = false`: a private torrent never contacts the mirrors
    /// of its `url-list`. Inverted so the Default (false) is the behaviour so
    /// far; `start` sets it from the config.
    no_private: std::sync::atomic::AtomicBool,
    /// `webseed_allow_internal`: a mirror may be an internal address. Off by
    /// default; `start` sets it from the config.
    allow_internal: std::sync::atomic::AtomicBool,
    /// A mirror or redirect given by a NAME is not followed: the engine's proxy
    /// is on a local address and resolves the name where internal services
    /// are. `start` sets it from the config (`names_refused_behind_proxy`).
    names_refused: std::sync::atomic::AtomicBool,
    /// Whose turn it is to book under the engine's or the client's download
    /// cap: one torrent at a time (see `book`).
    booking: tokio::sync::Mutex<()>,
}

impl WebseedState {
    pub fn set_private_allowed(&self, allowed: bool) {
        self.no_private.store(!allowed, Ordering::Relaxed);
    }
}

fn add_ns(c: &std::sync::atomic::AtomicU64, t: std::time::Instant) {
    c.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

// info_hash -> (consecutive failures, unix time before which not to retry)

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Percent-encode one path segment. `url-list` values are directory prefixes
/// and the rest of the URL is built from torrent-supplied names, which routinely
/// contain spaces, accents and `#`. Encoding per segment (not over the whole
/// string) keeps the `/` separators intact.
fn enc_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

#[cfg(test)]
thread_local! {
    /// How many file addresses this thread has built.
    static URLS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// BEP 19 URL for one file of the torrent.
///
/// Multi-file: the `url-list` entry is a directory, and the file sits at
/// `<base>/<name>/<path...>`. Single-file: a base ending in `/` is a directory
/// holding `<name>`; anything else IS the file itself.
fn file_url(base: &str, meta: &TorrentMeta, f: &FileEntry) -> String {
    #[cfg(test)]
    URLS_BUILT.with(|n| n.set(n.get() + 1));
    let trimmed = base.trim_end_matches('/');
    if meta.multi_file {
        let mut u = format!("{}/{}", trimmed, enc_segment(&meta.name));
        for c in f.path.components() {
            u.push('/');
            u.push_str(&enc_segment(&c.as_os_str().to_string_lossy()));
        }
        u
    } else if base.ends_with('/') {
        format!("{}/{}", trimmed, enc_segment(&meta.name))
    } else {
        base.to_string()
    }
}

/// A mirror URL as an error may name it: scheme, host and port. Some sites put
/// a per-user key in the path, the query or the user name, and these errors
/// are logged.
fn shown_url(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(u) => {
            let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
            format!(
                "{}://{}{port}",
                u.scheme(),
                u.host_str().unwrap_or_default()
            )
        }
        Err(_) => "<webseed url>".into(),
    }
}

/// GET one byte range. `to` is inclusive, as in the HTTP header.
///
/// A server that ignores `Range` answers 200 with the whole file. Accepting
/// that would pull a multi-gigabyte body to satisfy a 512 KB piece, so it is
/// only tolerated when the range asked for happens to be the entire file.
///
/// The bytes of the body are counted in `MOVED` as they come.
async fn fetch_range(
    client: &reqwest::Client,
    url: &str,
    from: u64,
    to: u64,
    file_len: u64,
) -> Result<Vec<u8>, String> {
    let want = (to - from + 1) as usize;
    let shown = shown_url(url);
    let resp = client
        .get(url)
        .header("Range", format!("bytes={}-{}", from, to))
        .send()
        .await
        .map_err(|e| {
            // reqwest's own text repeats the URL.
            let why = crate::tracker::http::fmt_err_chain(&e.without_url());
            format!("GET {shown}: {why}")
        })?;

    let status = resp.status();
    let whole_file = from == 0 && to + 1 >= file_len;
    if status.as_u16() != 206 && !(status.is_success() && whole_file) {
        return Err(format!("{shown} answered {status} for bytes={from}-{to}"));
    }
    // Never more than the range asked for: a mirror that keeps sending is cut
    // off at `want` bytes, not read to the end of the 120 s timeout.
    let body = crate::tracker::http::read_capped_noting(resp, want, |n| {
        // Nothing to count outside `drive_torrent`.
        let _ = MOVED.try_with(|m| m.set(m.get() + n as u64));
    })
    .await
    .map_err(|e| format!("body {shown}: {e}"))?;
    if body.len() != want {
        return Err(format!(
            "{shown} returned {} bytes for a {want}-byte range",
            body.len()
        ));
    }
    Ok(body)
}

/// Whether `host` (a URL's `host_str`) names something only this machine or
/// its LAN can reach: `localhost`, or an address `is_internal_ip` refuses.
pub fn is_internal_host(host: &str) -> bool {
    let h = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") {
        return true;
    }
    match h.parse::<std::net::IpAddr>() {
        Ok(ip) => is_internal_ip(ip),
        Err(_) => false,
    }
}

/// The IPv4 addresses an IPv6 address carries inside it: a translator or a
/// tunnel on the way delivers the packet to them. IPv4-compatible, NAT64
/// (`64:ff9b::/96`), 6to4 (`2002::/16`) and Teredo (`2001::/32`, its server
/// and its client, the client's bits inverted).
fn embedded_v4(v6: std::net::Ipv6Addr) -> Vec<std::net::Ipv4Addr> {
    let s = v6.segments();
    let v4 = |a: u16, b: u16| std::net::Ipv4Addr::from(((a as u32) << 16) | b as u32);
    match s {
        [0, 0, 0, 0, 0, 0, a, b] => vec![v4(a, b)],
        [0x64, 0xff9b, 0, 0, 0, 0, a, b] => vec![v4(a, b)],
        // NAT64 for a network's own use (`64:ff9b:1::/48`).
        [0x64, 0xff9b, 1, _, _, _, a, b] => vec![v4(a, b)],
        [0x2002, a, b, ..] => vec![v4(a, b)],
        [0x2001, 0, a, b, _, _, c, d] => vec![v4(a, b), v4(!c, !d)],
        _ => Vec::new(),
    }
}

/// Whether `ip` is an address of this machine or its LAN: loopback, private,
/// link-local, CGNAT, unique-local or unspecified, IPv4-mapped forms included.
///
/// The narrow list, for what LIFTS a check: a fetch that began on one of these
/// may be redirected anywhere (`StartGuard`). To refuse an address, ask
/// `is_internal_ip`.
fn is_lan_ip(ip: std::net::IpAddr) -> bool {
    let ip = match ip {
        std::net::IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(std::net::IpAddr::V4)
            .unwrap_or(std::net::IpAddr::V6(v6)),
        ip => ip,
    };
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        std::net::IpAddr::V6(v6) => {
            let s0 = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || (s0 & 0xfe00) == 0xfc00
                || (s0 & 0xffc0) == 0xfe80
        }
    }
}

/// Whether `ip` is refused as an internal address but is not one of the LAN's
/// own (`is_lan_ip`): it never counts as where a fetch began.
pub(crate) fn is_refused_only(ip: std::net::IpAddr) -> bool {
    is_internal_ip(ip) && !is_lan_ip(ip)
}

/// Whether a fetch must not be sent to `ip`: the LAN's own addresses
/// (`is_lan_ip`), site-local, "this network" (`0.0.0.0/8`), and an IPv6
/// address that carries an internal IPv4 one.
pub fn is_internal_ip(ip: std::net::IpAddr) -> bool {
    if is_lan_ip(ip) {
        return true;
    }
    match ip.to_canonical() {
        std::net::IpAddr::V4(v4) => v4.octets()[0] == 0,
        std::net::IpAddr::V6(v6) => {
            let s = v6.segments();
            // The old site-local (fec0::/10).
            (s[0] & 0xffc0) == 0xfec0
                || embedded_v4(v6)
                    .into_iter()
                    .any(|v4| is_internal_ip(v4.into()))
        }
    }
}

/// Whether a mirror written as `url` may be contacted at all: it has to name a
/// host, and an address written as an internal one is not, unless
/// `allow_internal`.
///
/// A base with no host (`http://`, `http:`) is not harmless: the file's URL is
/// built by appending to it, and the parser then takes the torrent's name for
/// the host.
fn mirror_allowed(url: &str, allow_internal: bool) -> Result<(), String> {
    let Some(host) = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .filter(|h| !h.is_empty())
    else {
        return Err("webseed mirror is not a URL with a host".into());
    };
    if !allow_internal && is_internal_host(&host) {
        return Err("webseed mirror is an internal address (webseed_allow_internal is off)".into());
    }
    Ok(())
}

/// Whether a proxy URL names a local address: loopback, private, link-local,
/// `localhost`, or a name with no dot (a container or host name of the local
/// network). Such a proxy resolves a mirror's name next to internal services.
pub(crate) fn proxy_is_local(proxy_url: &str) -> bool {
    let Some(host) = reqwest::Url::parse(proxy_url.trim())
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
    else {
        return false;
    };
    let h = host.trim_start_matches('[').trim_end_matches(']');
    is_internal_host(h)
        || (h.parse::<std::net::IpAddr>().is_err() && !h.trim_end_matches('.').contains('.'))
}

/// Whether the engine fetches mirrors through a proxy on a local address while
/// internal mirrors are not allowed: then a mirror or a redirect given by a
/// NAME is refused (the proxy would resolve it among internal services), an
/// address written as such stays judged by `is_internal_host`. A remote proxy
/// changes nothing; neither does the I2P proxy, which resolves in its own network.
pub(crate) fn names_refused_behind_proxy(cfg: &EngineConfig) -> bool {
    if cfg.webseed_allow_internal || !cfg.i2p_sam.is_empty() {
        return false;
    }
    crate::tracker::http::effective_proxy(&cfg.http_proxy())
        .map(|u| proxy_is_local(&u))
        .unwrap_or(false)
}

/// Whether `host` (a URL's `host_str`) is a name and not an address.
fn host_is_a_name(host: &str) -> bool {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .is_err()
}

/// True the first time this host is refused, false after: one log line per host.
fn first_name_refusal(host: &str) -> bool {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SEEN.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(host.to_ascii_lowercase())
}

/// `Err` when `names_refused` and the mirror's host is a name.
fn mirror_name_allowed(url: &str, names_refused: bool) -> Result<(), String> {
    if !names_refused {
        return Ok(());
    }
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    if host_is_a_name(&host) {
        if first_name_refusal(&host) {
            warn!("[webseed] {host}: not fetched, the proxy is on a local address and would resolve this name there (use an https mirror through a remote proxy, or set webseed_allow_internal)");
        }
        return Err("webseed mirror is a name behind a proxy on a local address".into());
    }
    Ok(())
}

/// The redirect policy behind a proxy on a local address: a redirect is
/// followed only to an address written as a public one, never to a name.
fn redirect_policy_literal_only() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        let to = attempt.url();
        if !matches!(to.scheme(), "http" | "https") {
            return attempt.error("redirect to a scheme other than http(s)");
        }
        let host = to.host_str().unwrap_or("").to_string();
        if is_internal_host(&host) {
            return attempt.error("redirect to an internal address");
        }
        if host_is_a_name(&host) {
            if first_name_refusal(&host) {
                warn!("[webseed] redirect to {host}: not followed, the proxy is on a local address and would resolve this name there");
            }
            return attempt.error("redirect to a name behind a proxy on a local address");
        }
        attempt.follow()
    })
}

/// Mirrors redirect: archive.org sends every download to a storage node. A
/// redirect may not lead to an internal host (`is_internal_host`) unless it
/// stays on the host it came from, so a mirror named in a torrent cannot send
/// our GETs on to the LAN or the machine itself.
fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        let to = attempt.url();
        if !matches!(to.scheme(), "http" | "https") {
            return attempt.error("redirect to a scheme other than http(s)");
        }
        let from = attempt
            .previous()
            .last()
            .and_then(|u| u.host_str().map(str::to_string));
        let to_host = to.host_str().unwrap_or("");
        if is_internal_host(to_host) && from.as_deref() != Some(to_host) {
            return attempt.error("redirect to an internal address");
        }
        attempt.follow()
    })
}

/// Where a one-shot fetch began: on an internal host (a tracker, `prowlarr`,
/// `jackett` on the local network) or on a public one. Decided from the
/// ADDRESS the first host has, never from how its name is written: a Docker
/// service name looks like any other name and resolves to a private address.
///
/// A URL whose host is written as an address, or as `localhost`, is decided at
/// once. A URL whose host is a name is decided by the client's resolver the
/// first time it resolves one, which is that host (see
/// `egress::client_resolving`): internal when EVERY address it answers is
/// internal. A name that also answers a public address counts as public, so a
/// public server cannot pass as internal by adding one private record.
pub struct StartGuard(std::sync::atomic::AtomicU8);

const START_UNDECIDED: u8 = 0;
const START_INTERNAL: u8 = 1;
const START_PUBLIC: u8 = 2;

impl StartGuard {
    /// Decided now when the URL's host is an address or `localhost`.
    pub fn for_url(url: &str) -> Self {
        let parsed = reqwest::Url::parse(url).ok();
        let decided = |internal: bool| {
            if internal {
                START_INTERNAL
            } else {
                START_PUBLIC
            }
        };
        let state = match parsed.as_ref().and_then(|u| u.host()) {
            Some(url::Host::Domain(d)) if is_internal_host(d) => START_INTERNAL,
            Some(url::Host::Ipv4(ip)) => decided(is_lan_ip(ip.into())),
            Some(url::Host::Ipv6(ip)) => decided(is_lan_ip(ip.into())),
            _ => START_UNDECIDED,
        };
        StartGuard(std::sync::atomic::AtomicU8::new(state))
    }

    /// A start that is public from the outset: every address an internal one
    /// is refused, on the first request and on every redirect.
    pub fn public() -> Self {
        StartGuard(std::sync::atomic::AtomicU8::new(START_PUBLIC))
    }

    /// Whether the start is still to be decided.
    pub fn is_undecided(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire) == START_UNDECIDED
    }

    /// Record where the fetch began, if it has not been recorded yet.
    pub fn decide(&self, internal: bool) {
        let to = if internal {
            START_INTERNAL
        } else {
            START_PUBLIC
        };
        let _ = self.0.compare_exchange(
            START_UNDECIDED,
            to,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        );
    }

    /// Whether the fetch began on an internal host. Undecided counts as public.
    pub fn began_internal(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire) == START_INTERNAL
    }
}

/// The redirect policy of a fetch the operator pointed at one URL (a
/// `.torrent` link): redirects are followed, ten at most, over http(s), except
/// that a fetch which began on a public host is not sent on to an address
/// written as an internal one (`is_internal_host`; a NAME that resolves to
/// one is refused by the client's resolver). A fetch that began on an internal
/// host may go on to any host, as before.
pub fn redirect_policy_from_start(guard: std::sync::Arc<StartGuard>) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        let to = attempt.url();
        if !matches!(to.scheme(), "http" | "https") {
            return attempt.error("redirect to a scheme other than http(s)");
        }
        if !guard.began_internal() && is_internal_host(to.host_str().unwrap_or("")) {
            return attempt.error("redirect to an internal address");
        }
        attempt.follow()
    })
}

/// Byte window covered by pieces `first..=last`, as a half-open range.
///
/// Pulled out as a plain function so the span arithmetic is testable without a
/// torrent, an engine or a network.
fn span_byte_range(meta: &TorrentMeta, first: u32, last: u32) -> (u64, u64) {
    let start = first as u64 * meta.piece_length as u64;
    let end = last as u64 * meta.piece_length as u64 + meta.piece_size(last) as u64;
    (start, end)
}

/// The per-file ranged requests a span resolves to, in stream order: the index
/// of the file, the first and last byte asked for, the file's length.
///
/// The index and not the address: one piece may hold tens of thousands of
/// files, and an address each, built up front, is memory the torrent's author
/// chooses. `fetch_span` builds each as its request goes out.
///
/// Split out as a pure function: this is where an off-by-one silently corrupts
/// a piece, and it can be checked without a network.
fn span_file_ranges(meta: &TorrentMeta, first: u32, last: u32) -> Vec<(usize, u64, u64, u64)> {
    let (span_start, span_end) = span_byte_range(meta, first, last);
    let mut reqs = Vec::new();
    for (i, f) in meta.files.iter().enumerate() {
        if f.length == 0 {
            continue; // a zero-length file occupies no range: skip, never GET
        }
        let f_end = f.offset + f.length;
        if f.offset >= span_end || f_end <= span_start {
            continue;
        }
        let from = span_start.max(f.offset) - f.offset;
        let to = span_end.min(f_end) - f.offset - 1; // inclusive
        reqs.push((i, from, to, f.length));
    }
    reqs
}

/// Where in the stream each of `span_file_ranges`' requests starts.
fn span_file_starts(meta: &TorrentMeta, first: u32, last: u32) -> Vec<u64> {
    let (span_start, span_end) = span_byte_range(meta, first, last);
    meta.files
        .iter()
        .filter(|f| f.length > 0 && f.offset < span_end && f.offset + f.length > span_start)
        .map(|f| span_start.max(f.offset))
        .collect()
}

/// Assemble a run of contiguous pieces from the HTTP mirror.
///
/// The span is a window over the concatenated file stream, so it can straddle
/// several files, and BEP 19 forces one request per file it touches. Those
/// requests go out together rather than one after another: `buffered` keeps
/// the responses in stream order, which is what lets the pieces be cut back
/// out of the assembled buffer afterwards.
async fn fetch_span(
    client: &reqwest::Client,
    meta: &TorrentMeta,
    base: &str,
    first: u32,
    last: u32,
) -> Result<Vec<u8>, String> {
    let (span_start, span_end) = span_byte_range(meta, first, last);
    let want = span_end - span_start;
    let reqs = span_file_ranges(meta, first, last);

    // Laid out at their place in the stream rather than appended: between two
    // files there may be alignment padding (BEP 47, v2) that no mirror
    // serves and that reads as zeros.
    let starts: Vec<u64> = span_file_starts(meta, first, last);
    let mut out: Vec<u8> = vec![0u8; want as usize];

    // Read in stream order and stop at the first failure: dropping the stream
    // cancels the requests still in flight and starts no more. Collecting
    // every response first sent a request per file to a host that had already
    // refused the first.
    let mut chunks = futures::stream::iter(reqs.into_iter().map(|(i, from, to, len)| {
        let client = client.clone();
        let url = file_url(base, meta, &meta.files[i]);
        async move { fetch_range(&client, &url, from, to, len).await }
    }))
    .buffered(SPAN_FILE_PARALLEL);
    let mut starts = starts.into_iter();
    while let Some(c) = chunks.next().await {
        let c = c?;
        let Some(at) = starts.next() else {
            break;
        };
        let from = (at - span_start) as usize;
        let to = from + c.len();
        if to > out.len() {
            return Err(format!(
                "pieces {first}..={last}: a file range overran the span"
            ));
        }
        out[from..to].copy_from_slice(&c);
    }

    if out.len() as u64 != want {
        return Err(format!(
            "pieces {}..={} assembled to {} bytes, expected {}",
            first,
            last,
            out.len(),
            want
        ));
    }
    Ok(out)
}

/// How long one span may spend walking the mirror list. Its pieces stay
/// reserved, and counted in the engine's download memory, for the whole walk:
/// mirrors that accept and stall must not hold them for a request timeout each.
const MIRROR_WALK_DEADLINE: Duration = Duration::from_secs(180);

/// Under a download cap, a torrent whose next slot is further away than this
/// leaves its worker to another one.
const CAP_PATIENCE: Duration = Duration::from_secs(30);

tokio::task_local! {
    /// Bytes the mirrors of the span being fetched sent, those of a mirror that
    /// then failed included: what the download caps are charged.
    static MOVED: std::cell::Cell<u64>;
}

/// Book `bytes` on the download caps of `t`, half a second's worth at a time,
/// each waited for before the next is booked, as long as `keep` says so.
/// Answers how many were booked.
///
/// A peer waits behind whatever is booked, and gives its pieces back after
/// `PIECE_STALL_TIMEOUT` without a block. Whatever the size of a piece, all it
/// ever finds ahead of it here is one such step.
///
/// Under a cap shared with other torrents they book in turn: together they
/// would put a step each in front of the peers, and all wait for their first
/// piece until every one of them had enough for its own.
async fn book(t: &TorrentState, ws: &WebseedState, bytes: u64, keep: impl Fn() -> bool) -> u64 {
    let Some(rate) = t.rate_chain(Dir::Down).narrowest() else {
        return 0;
    };
    let _turn = if bytes == 0 || t.rate_limits().1 == rate {
        None
    } else {
        Some(ws.booking.lock().await)
    };
    let mut booked = 0;
    while booked < bytes && keep() {
        // Read anew at each step: a cap may be set, changed or lifted meanwhile.
        let chain = t.rate_chain(Dir::Down);
        let Some(rate) = chain.narrowest() else {
            break;
        };
        let step = (rate / 2).clamp(1, SPAN_TARGET_BYTES).min(bytes - booked);
        ratelimit::acquire(step, &chain).await;
        booked += step;
    }
    booked
}

/// Why a walk of the mirrors ended without the span.
struct WalkEnd {
    err: String,
    /// The torrent no longer wants a webseed (paused, removed, complete): not
    /// a failure of any mirror.
    stopped: bool,
}

/// Fetch pieces `first..=last` from the first mirror that serves them,
/// rotating the start over the list so a multi-host `url-list` spreads load.
/// The whole walk is bounded by `deadline`, and `wanted` is asked before each
/// mirror.
#[allow(clippy::too_many_arguments)]
async fn fetch_from_mirrors(
    client: &reqwest::Client,
    meta: &TorrentMeta,
    first: u32,
    last: u32,
    allow_internal: bool,
    names_refused: bool,
    deadline: Duration,
    wanted: impl Fn() -> bool,
) -> Result<Vec<u8>, WalkEnd> {
    let began = std::time::Instant::now();
    let mut last_err = String::new();
    let n = meta.url_list.len();
    for k in 0..n {
        if !wanted() {
            return Err(WalkEnd {
                err: "no longer wanted".into(),
                stopped: true,
            });
        }
        let remaining = deadline.saturating_sub(began.elapsed());
        if remaining.is_zero() {
            last_err =
                format!("pieces {first}..={last}: the mirrors took longer than {deadline:?}");
            break;
        }
        let base = &meta.url_list[(first as usize + k) % n];
        if let Err(e) = mirror_allowed(base, allow_internal)
            .and_then(|()| mirror_name_allowed(base, names_refused))
        {
            last_err = e;
            continue;
        }
        match tokio::time::timeout(remaining, fetch_span(client, meta, base, first, last)).await {
            Ok(Ok(d)) => return Ok(d),
            Ok(Err(e)) => last_err = e,
            Err(_) => {
                last_err =
                    format!("pieces {first}..={last}: the mirrors took longer than {deadline:?}");
                break;
            }
        }
    }
    Err(WalkEnd {
        err: last_err,
        stopped: false,
    })
}

/// True when this torrent still wants webseed help right now.
fn wants_webseed(t: &TorrentState) -> bool {
    if t.meta.url_list.is_empty() || t.is_seed_only() {
        return false;
    }
    if t.is_removed.load(Ordering::Relaxed) || t.is_paused.load(Ordering::Relaxed) {
        return false;
    }
    if t.status.load(Ordering::Relaxed) != TorrentStatus::Downloading as u8 {
        return false;
    }
    match t.picker.get() {
        Some(p) => !p.lock().unwrap().is_complete(),
        None => false,
    }
}

/// `wants_webseed`, and the engine's `webseed_private` setting.
fn wants_webseed_in(t: &TorrentState, ws: &WebseedState) -> bool {
    if t.meta.private && ws.no_private.load(Ordering::Relaxed) {
        return false;
    }
    wants_webseed(t)
}

/// How many ranged requests pieces `first..=last` resolve to, without building
/// them: the files are in stream order, so the candidates are found by
/// bisection and only those are looked at.
fn files_in_span(meta: &TorrentMeta, first: u32, last: u32) -> usize {
    let (span_start, span_end) = span_byte_range(meta, first, last);
    let lo = meta
        .files
        .partition_point(|f| f.offset + f.length <= span_start);
    let hi = meta.files.partition_point(|f| f.offset < span_end);
    if lo >= hi {
        return 0;
    }
    meta.files[lo..hi].iter().filter(|f| f.length > 0).count()
}

/// Under a download cap: the byte target of a run that starts at `first`, and
/// the most such a run can take. `slice` bytes rounded up to whole pieces, a
/// piece being the least a run can be.
fn run_cost(meta: &TorrentMeta, first: Option<u32>, max_pieces: u32, slice: u64) -> (u64, u64) {
    let piece = (meta.piece_length as u64).max(1);
    let pieces = slice
        .clamp(1, SPAN_TARGET_BYTES)
        .div_ceil(piece)
        .min(max_pieces as u64)
        .min(SPAN_MAX_PIECES as u64);
    let target = pieces * piece;
    let left = first.map_or(0, |i| meta.total_size.saturating_sub(i as u64 * piece));
    (target, target.min(left))
}

/// `reserve_run_of` with the usual byte target.
#[cfg(test)]
fn reserve_run(
    p: &mut crate::torrent::piece_picker::PiecePicker,
    meta: &TorrentMeta,
    owner: crate::torrent::piece_picker::Owner,
    max_pieces: u32,
) -> Vec<u32> {
    reserve_run_of(p, meta, owner, max_pieces, SPAN_TARGET_BYTES)
}

/// Reserve a contiguous run of pieces for `owner`. The picker chooses the head;
/// the run then walks forward over pieces we neither hold nor have already
/// reserved, until `target` bytes are met or `max_pieces` is reached.
fn reserve_run_of(
    p: &mut crate::torrent::piece_picker::PiecePicker,
    meta: &TorrentMeta,
    owner: crate::torrent::piece_picker::Owner,
    max_pieces: u32,
    target: u64,
) -> Vec<u32> {
    // NOT pick_piece: rarest-first tie-breaks at random, and every
    // piece is equally rare on a torrent with no peers. A random start
    // truncates the run, because a run only grows forwards.
    let first = match p.first_missing() {
        Some(i) => i,
        None => return Vec::new(),
    };
    let mut run = Vec::new();
    let mut bytes = meta.piece_size(first) as u64;
    // The engine's download memory is the peers' as much as the mirror's:
    // with it spent, start nothing, and grow the run only as far as it admits.
    // The check and the reservation are one step (see `start_piece_within_budget`).
    if p.start_piece_within_budget(first, meta.piece_size(first), BLOCK_SIZE, owner)
        .is_none()
    {
        return Vec::new();
    }
    run.push(first);

    let mut next = first + 1;
    while bytes < target
        && run.len() < SPAN_MAX_PIECES
        && (run.len() as u32) < max_pieces
        && next < meta.num_pieces()
        && files_in_span(meta, first, next) <= SPAN_MAX_FILES
    {
        if p.has_piece(next) || p.is_pending(next) {
            break;
        }
        let sz = meta.piece_size(next);
        if p.start_piece_within_budget(next, sz, BLOCK_SIZE, owner)
            .is_none()
        {
            break;
        }
        run.push(next);
        bytes += sz as u64;
        next += 1;
    }
    run
}

/// Pull pieces for one torrent until it completes, stalls, or hits the claim
/// budget. Returns how many pieces were verified and written.
async fn drive_torrent(
    client: &reqwest::Client,
    t: &Arc<TorrentState>,
    disk: &Arc<DiskManager>,
    ws: &WebseedState,
) -> Result<u32, String> {
    let mut owed = 0;
    let out = drive_runs(client, t, disk, ws, &mut owed).await;
    book(t, ws, owed, || !is_stopped(t)).await;
    out
}

/// Paused or removed: what it still owes the caps is let go. Paying would hold
/// a worker, and the turn of every other torrent under a shared cap, for one
/// that fetches nothing any more.
fn is_stopped(t: &TorrentState) -> bool {
    t.is_paused.load(Ordering::Relaxed) || t.is_removed.load(Ordering::Relaxed)
}

/// The runs of `drive_torrent`. `owed` is what the mirrors sent beyond what was
/// booked for it (a mirror that failed midway, then another one): it
/// is booked once no piece is held.
async fn drive_runs(
    client: &reqwest::Client,
    t: &Arc<TorrentState>,
    disk: &Arc<DiskManager>,
    ws: &WebseedState,
    owed: &mut u64,
) -> Result<u32, String> {
    // Availability is deliberately NOT incremented anywhere for a webseed:
    // the swarm availability figure describes peers, and an HTTP mirror is
    // not one.
    let mut done = 0u32;
    let mut budget = MAX_PIECES_PER_CLAIM;
    // This run's identity on the picker, as a peer session has one: its
    // releases cannot take a piece away from a peer that joined it.
    let owner = crate::torrent::piece_picker::new_owner();
    // How long the last run waited for its bytes under a download cap.
    let mut waited = Duration::ZERO;

    while budget > 0 {
        if !wants_webseed_in(t, ws) {
            break;
        }
        let picker = match t.picker.get() {
            Some(p) => p,
            None => break,
        };

        // The download caps, as the peers have them: what the run will take is
        // booked and waited for BEFORE any piece is reserved, so a wait holds
        // no piece and no memory, and no debt is left for the peers to sit
        // out. The booking is then corrected to the run, and to what the
        // mirrors sent.
        let chain = t.rate_chain(Dir::Down);
        let (target, mut booked) = match chain.narrowest() {
            Some(rate) => {
                if done > 0 && (waited > CAP_PATIENCE || chain.behind() > CAP_PATIENCE) {
                    break;
                }
                let began = tokio::time::Instant::now();
                book(t, ws, std::mem::take(owed), || !is_stopped(t)).await;
                let first = picker.lock().unwrap().first_missing();
                let (target, need) = run_cost(&t.meta, first, budget, rate / 2);
                let booked = book(t, ws, need, || wants_webseed_in(t, ws)).await;
                waited = began.elapsed();
                if !wants_webseed_in(t, ws) {
                    chain.give_back(booked);
                    break;
                }
                (target, Some(booked))
            }
            None => (SPAN_TARGET_BYTES, None),
        };

        // Reserve a contiguous run of pieces. The picker chooses the head; the
        // run then walks forward over pieces we neither hold nor have already
        // reserved, until the byte target is met. The lock is released before
        // any await: holding a std Mutex across .await would poison the whole
        // download path.
        let run: Vec<u32> = {
            let mut p = picker.lock().unwrap();
            reserve_run_of(&mut p, &t.meta, owner, budget, target)
        };
        let span: u64 = run.iter().map(|&i| t.meta.piece_size(i) as u64).sum();
        if let Some(b) = booked.as_mut() {
            let kept = span.min(*b);
            chain.settle(*b, kept);
            *b = kept;
        }
        if run.is_empty() {
            // Nothing missing, or the engine's budget is spent: come back when
            // pieces in flight have been written, not in a tight loop.
            tokio::time::sleep(Duration::from_millis(500)).await;
            break;
        }

        let first = run[0];
        let last = *run.last().unwrap();

        // Rotate over the mirrors so a multi-host url-list spreads load, and
        // fall through to the next one when a host is down.
        let t_fetch = std::time::Instant::now();
        ws.n_spans.fetch_add(1, Ordering::Relaxed);
        ws.n_reqs.fetch_add(
            files_in_span(&t.meta, first, last) as u64,
            Ordering::Relaxed,
        );
        let (walked, moved) = MOVED
            .scope(std::cell::Cell::new(0), async {
                let walked = fetch_from_mirrors(
                    client,
                    &t.meta,
                    first,
                    last,
                    ws.allow_internal.load(Ordering::Relaxed),
                    ws.names_refused.load(Ordering::Relaxed),
                    MIRROR_WALK_DEADLINE,
                    || wants_webseed_in(t, ws),
                )
                .await;
                (walked, MOVED.with(|m| m.get()))
            })
            .await;
        *owed += moved.saturating_sub(booked.unwrap_or(span));
        chain.give_back(booked.unwrap_or(0).saturating_sub(moved));
        let (data, last_err, stopped) = match walked {
            Ok(d) => (Some(d), String::new(), false),
            Err(end) => (None, end.err, end.stopped),
        };
        add_ns(&ws.t_fetch, t_fetch);
        let data = match data {
            Some(d) => d,
            None => {
                let mut p = picker.lock().unwrap();
                for &i in &run {
                    p.release(i, owner);
                }
                if stopped {
                    return Ok(done);
                }
                return Err(last_err);
            }
        };
        ws.n_bytes.fetch_add(data.len() as u64, Ordering::Relaxed);

        // Cut the span back into pieces and commit them one by one, each
        // through the same block-level checks and completion sequence a peer
        // download uses.
        let mut off = 0usize;
        for (n, &index) in run.iter().enumerate() {
            let psz = t.meta.piece_size(index) as usize;
            let piece_bytes = &data[off..off + psz];
            off += psz;

            let t_feed = std::time::Instant::now();
            let complete = {
                let mut p = picker.lock().unwrap();
                let mut c = false;
                let mut b = 0u32;
                while (b as usize) < piece_bytes.len() {
                    let end = (b as usize + BLOCK_SIZE as usize).min(piece_bytes.len());
                    // Any block may be the one that completes it: a peer
                    // racing for the same piece in endgame may have filled
                    // the rest, and those come back as duplicates.
                    c |= p.receive_block(index, b, &piece_bytes[b as usize..end])
                        == crate::torrent::piece_picker::Block::Complete;
                    b = end as u32;
                }
                c
            };
            add_ns(&ws.t_feed, t_feed);
            if !complete {
                let mut p = picker.lock().unwrap();
                for &i in &run[n..] {
                    p.release(i, owner);
                }
                return Err(format!("piece {} refused by the picker", index));
            }

            let taken = { picker.lock().unwrap().take_piece(index) };
            let mut taken = match taken {
                Some(d) => d,
                None => continue,
            };
            let piece_data = std::mem::take(&mut taken.data);
            // Peers may have stored blocks of this piece while the run was in
            // flight: the bytes are then partly theirs, and a bad hash is
            // judged as the peer path judges it. A copy is kept for that, and
            // for a piece that failed before (a good copy convicts).
            let shared = !taken.senders.is_empty();
            let keep = if shared || picker.lock().unwrap().has_failed_record(index) {
                Some(piece_data.clone())
            } else {
                None
            };
            let t_commit = std::time::Instant::now();
            let outcome =
                crate::peer::download::commit_piece_outcome(t, disk, index, piece_data).await;
            add_ns(&ws.t_commit, t_commit);
            use crate::peer::download::Commit;
            match outcome {
                Commit::Owned => {
                    done += 1;
                    budget = budget.saturating_sub(1);
                    let mut p = picker.lock().unwrap();
                    p.end_parole(index);
                    if let Some(good) = &keep {
                        p.convict(index, good, taken.block_size);
                    }
                }
                // A peer's blocks are in it: the failure is theirs to answer
                // for, not the mirror's. The piece is on parole and the run
                // goes on.
                Commit::BadHash if shared => {
                    if let Some(bad) = keep {
                        taken.data = bad;
                    }
                    picker.lock().unwrap().webseed_failed(index, &taken);
                }
                _ => {
                    // SHA1 mismatch or write error: this piece already left
                    // the picker when it was taken for the write. Release the
                    // rest of the run too — a mirror serving wrong bytes is a
                    // real failure, not a retry loop.
                    let mut p = picker.lock().unwrap();
                    for &i in &run[n + 1..] {
                        p.release(i, owner);
                    }
                    return Err(format!("piece {} failed verification", index));
                }
            }
        }
    }
    Ok(done)
}

/// One worker: find an unclaimed torrent that wants webseed help, drive it,
/// release it.
async fn worker(mgr: Arc<TorrentManager>, disk: Arc<DiskManager>, client: reqwest::Client) {
    let ws = mgr.webseed();
    loop {
        let t_pick = std::time::Instant::now();
        let candidate = next_candidate(&mgr);
        add_ns(&ws.t_pick, t_pick);
        let t = match candidate {
            Some(t) => t,
            None => {
                // The scanner refills every 500 ms; waiting longer than
                // that just idles a worker.
                let t_wait = std::time::Instant::now();
                tokio::time::sleep(Duration::from_millis(500)).await;
                add_ns(&ws.t_wait, t_wait);
                continue;
            }
        };
        let ih = t.info_hash;
        let res = drive_torrent(&client, &t, &disk, ws).await;
        ws.claimed.remove(&ih);

        match res {
            Ok(_) => {
                ws.backoff.remove(&ih);
            }
            Err(e) => {
                let mut entry = ws.backoff.entry(ih).or_insert((0, 0));
                entry.0 += 1;
                if entry.0 >= MAX_FAILS {
                    entry.1 = now_secs() + PARK_SECS;
                    entry.0 = 0;
                    warn!(
                        "[webseed] {} parked for {}s after {} failures: {}",
                        crate::torrent::hex_encode(&ih)[..8].to_string(),
                        PARK_SECS,
                        MAX_FAILS,
                        e
                    );
                } else {
                    tracing::debug!(
                        "[webseed] {} failed: {}",
                        crate::torrent::hex_encode(&ih)[..8].to_string(),
                        e
                    );
                }
            }
        }
    }
}

// Work waiting to be claimed, filled by the scanner, drained by the workers.

/// Refill the queue when it runs low, in ONE walk of the catalogue.
///
/// Every worker used to walk all 243k torrents itself, once per torrent it
/// claimed, taking the picker mutex on each of the ~2000 downloading ones for
/// an `is_complete()` in O(pieces). At 48 workers that walk became the engine's
/// main occupation: tripling the workers tripled the CPU (87% -> 223%) and left
/// throughput exactly where it was. One scanner amortises the walk over a whole
/// batch, and it runs on a blocking thread because it is a long synchronous
/// scan that has no business sitting on a runtime worker.
async fn scanner(mgr: Arc<TorrentManager>) {
    let ws = mgr.webseed();
    loop {
        let queued = ws.queue.lock().map(|q| q.len()).unwrap_or(0);
        if queued < QUEUE_LOW {
            let mgr2 = mgr.clone();
            let found = tokio::task::spawn_blocking(move || {
                let now = now_secs();
                // Borrowed inside the closure, not captured from the loop: the
                // blocking task must own everything it touches.
                let ws = mgr2.webseed();
                // Walk the incomplete index, not the catalogue. A webseed is
                // a mirror to DOWNLOAD from, so a finished torrent can never
                // be a candidate -- yet this scan used to read all 293k of
                // them twice a second to select ~17, which measured at ~19% of
                // the process CPU (2026-09-14). See
                // TorrentManager::collect_incomplete.
                mgr2.collect_incomplete(QUEUE_TARGET, |t| {
                    // Cheap, allocation-free rejects first. `wants_webseed`
                    // opens on `url_list.is_empty()`, so the two DashMap
                    // lookups below -- two SipHash rounds each -- are now paid
                    // only for torrents that could actually use a mirror.
                    if !wants_webseed_in(t, ws) {
                        return false;
                    }
                    let ih = t.info_hash;
                    if let Some(b) = ws.backoff.get(&ih) {
                        if b.1 > now {
                            return false;
                        }
                    }
                    !ws.claimed.contains(&ih)
                })
            })
            .await
            .unwrap_or_default();

            if let Ok(mut q) = ws.queue.lock() {
                for ih in found {
                    q.push_back(ih);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Take the next piece of work off the queue, claiming it on the way out.
fn next_candidate(mgr: &TorrentManager) -> Option<Arc<TorrentState>> {
    let ws = mgr.webseed();
    loop {
        let ih = {
            let mut q = ws.queue.lock().ok()?;
            q.pop_front()?
        };
        if !ws.claimed.insert(ih) {
            continue; // another worker got there first
        }
        match mgr.get(&ih) {
            Some(t)
                if wants_webseed_in(&t, ws) && t.rate_chain(Dir::Down).behind() <= CAP_PATIENCE =>
            {
                return Some(t)
            }
            _ => {
                // Gone or finished between the scan and now, or held back by a
                // download cap: the scanner offers it again.
                ws.claimed.remove(&ih);
                continue;
            }
        }
    }
}

/// Log the phase breakdown once a minute, then reset it. Deltas rather than
/// totals: a running average hides a regime change.
async fn reporter(mgr: Arc<TorrentManager>) {
    let ws = mgr.webseed();
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let w = ws.t_wait.swap(0, Ordering::Relaxed) / 1_000_000;
        let p = ws.t_pick.swap(0, Ordering::Relaxed) / 1_000_000;
        let f = ws.t_fetch.swap(0, Ordering::Relaxed) / 1_000_000;
        let d = ws.t_feed.swap(0, Ordering::Relaxed) / 1_000_000;
        let c = ws.t_commit.swap(0, Ordering::Relaxed) / 1_000_000;
        let spans = ws.n_spans.swap(0, Ordering::Relaxed);
        let reqs = ws.n_reqs.swap(0, Ordering::Relaxed);
        let bytes = ws.n_bytes.swap(0, Ordering::Relaxed);
        info!(
            "[webseed] 60s: wait={}ms pick={}ms fetch={}ms feed={}ms commit={}ms | \
             spans={} reqs={} ({:.1}/s) MB={:.1} ({:.2} MB/s) | ms_per_req={:.0}",
            w,
            p,
            f,
            d,
            c,
            spans,
            reqs,
            reqs as f64 / 60.0,
            bytes as f64 / 1e6,
            bytes as f64 / 60.0 / 1e6,
            if reqs > 0 {
                f as f64 / reqs as f64
            } else {
                0.0
            }
        );
    }
}

/// Build the HTTP client used for every webseed fetch.
///
/// Unless `webseed_allow_internal`, it reaches public addresses only: a name
/// that resolves to an internal one is refused by its resolver, and a redirect
/// to an address written as an internal one is not followed (a mirror written
/// as an internal address is refused before the request, `mirror_allowed`).
/// Behind a proxy the proxy resolves the name, so only written addresses can
/// be judged.
///
/// It deliberately reuses the engine's announce proxy (`http_proxy`, with
/// the `TYPHON_ANNOUNCE_PROXY` fallback): a webseed GET is an outbound request
/// carrying our IP to a third party, exactly like an announce, so it must
/// leave by the same door. Anything else would re-open the leak the announce
/// proxy exists to close.
fn build_client(cfg: &EngineConfig) -> Result<reqwest::Client, String> {
    build_client_hosts(cfg, &[])
}

/// What the internal-address guard cannot see behind a proxy: the proxy
/// resolves the mirror's name, so only an address written in the `url-list`
/// or in a redirect is judged. Nothing to say when internal mirrors are allowed.
fn proxied_names_note(allow_internal: bool) -> Option<String> {
    if allow_internal {
        return None;
    }
    Some(
        "behind a proxy on a remote address, mirrors and redirects are checked as written: a name that \
         the proxy resolves to an internal address is not refused; behind a proxy on a local \
         address, a mirror or redirect given by a name is not followed"
            .into(),
    )
}

/// `build_client` with `hosts` names resolved to fixed addresses instead of by
/// DNS (the seam a test uses to give a name a local address).
fn build_client_hosts(
    cfg: &EngineConfig,
    hosts: &[(&str, std::net::IpAddr)],
) -> Result<reqwest::Client, String> {
    let mut b = reqwest::Client::builder()
        .user_agent(cfg.user_agent.clone())
        // A redirect to another host would otherwise be told the whole URL it
        // came from, key and all.
        .referer(false)
        .timeout(Duration::from_secs(120))
        .connect_timeout(Duration::from_secs(20))
        .pool_idle_timeout(Duration::from_secs(90))
        .redirect(if cfg.webseed_allow_internal {
            redirect_policy()
        } else if names_refused_behind_proxy(cfg) {
            redirect_policy_literal_only()
        } else {
            redirect_policy_from_start(Arc::new(StartGuard::public()))
        })
        // HTTP/1.1 ONLY, and this is the whole performance story.
        //
        // archive.org negotiates h2 (verified: ALPN returns `h2`), and reqwest
        // then multiplexes every concurrent request to a host onto ONE TCP
        // connection. Streams on that single connection share its bandwidth, so
        // a span's file requests serialised no matter what: instrumentation
        // measured 9.25 requests per span taking 11.2 s at 1.21 s each -- the
        // exact sum, i.e. no overlap at all -- while worker count, span length
        // and slot budget all moved without shifting the 2.7 MB/s ceiling.
        // A plain HTTP/1.1 benchmark from the same host at the same moment
        // pulled 20.78 MB/s, because urllib opens one socket per thread.
        // Forcing h1 gives each in-flight request its own connection, which is
        // what the parallelism was written to exploit.
        .http1_only()
        // With one connection per in-flight request, the pool has to be allowed
        // to keep them: the default would re-handshake TLS constantly at this
        // request rate.
        .pool_max_idle_per_host(256);
    if let Some(url) = crate::tracker::http::effective_proxy(&cfg.http_proxy()) {
        let shown = crate::tracker::http::redact_proxy(&url);
        let p = reqwest::Proxy::all(&url).map_err(|e| format!("proxy {}: {}", shown, e))?;
        b = b.proxy(p);
        info!("[webseed] fetches proxied via {}", shown);
        if let Some(note) = proxied_names_note(cfg.webseed_allow_internal) {
            info!("[webseed] {}", note);
        }
    }
    // Pinned like the announces: the connection (to the mirror, or to the
    // proxy) is bound to the engine's device, and in a managed tunnel the
    // mirror's name is resolved by the tunnel's DNS server. Refused, not
    // unpinned, where the platform cannot bind a request to a device.
    b = crate::tracker::http::pin_builder(b, &cfg.bind_device)?;
    if !cfg.webseed_allow_internal
        && crate::tracker::http::effective_proxy(&cfg.http_proxy()).is_none()
    {
        b = b.dns_resolver(crate::egress::public_only_resolver(&cfg.bind_device, hosts));
    } else {
        for (name, ip) in hosts {
            b = b.resolve(name, std::net::SocketAddr::new(*ip, 0));
        }
    }
    b.build().map_err(|e| e.to_string())
}

/// Start the webseed pool. Does nothing when disabled, and refuses to run
/// rather than leak when the engine is pinned to a device it cannot honour.
pub fn start(mgr: Arc<TorrentManager>, cfg: &EngineConfig) {
    if !cfg.enable_webseed {
        info!("[webseed] disabled by config: url-list is parsed but never fetched");
        return;
    }
    // The client is bound to the engine's device (`build_client`), so a
    // pinned engine fetches from inside its tunnel. It used to be disabled
    // outright: reqwest opened its own unpinned sockets, which would have
    // published the host address to the mirror. Where a request cannot be
    // pinned, `build_client` fails and the webseeds stay off.
    let client = match build_client(cfg) {
        Ok(c) => c,
        Err(e) => {
            warn!("[webseed] DISABLED: cannot build HTTP client: {}", e);
            return;
        }
    };
    mgr.webseed().set_private_allowed(cfg.webseed_private);
    mgr.webseed()
        .allow_internal
        .store(cfg.webseed_allow_internal, Ordering::Relaxed);
    mgr.webseed()
        .names_refused
        .store(names_refused_behind_proxy(cfg), Ordering::Relaxed);
    let workers = cfg.webseed_max_concurrent.max(1);
    let disk = mgr.disk().clone();
    {
        let mgr = mgr.clone();
        tokio::spawn(async move { scanner(mgr).await });
    }
    {
        let mgr = mgr.clone();
        tokio::spawn(async move { reporter(mgr).await });
    }
    info!("[webseed] BEP 19 enabled, {} concurrent fetches", workers);
    for _ in 0..workers {
        let mgr = mgr.clone();
        let disk = disk.clone();
        let client = client.clone();
        tokio::spawn(async move { worker(mgr, disk, client).await });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn client() -> reqwest::Client {
        build_client(&toml::from_str::<EngineConfig>("").expect("default config")).expect("client")
    }

    /// A mirror on `ip` that answers `/r` with a redirect to `to` and `/x`
    /// with the 4 bytes asked for, counting the `/x` it serves.
    async fn mirror(ip: &str, to: String) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = hits.clone();
        let app = axum::Router::new()
            .route(
                "/r",
                axum::routing::get(move || async move {
                    (axum::http::StatusCode::FOUND, [("location", to)])
                }),
            )
            .route(
                "/x",
                axum::routing::get(move || async move {
                    h.fetch_add(1, Ordering::Relaxed);
                    (axum::http::StatusCode::PARTIAL_CONTENT, b"abcd".to_vec())
                }),
            );
        let listener = tokio::net::TcpListener::bind(format!("{ip}:0"))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), hits)
    }

    /// ⭐ A mirror that keeps sending past the range is cut off at the range,
    /// not read into memory until the 120 s timeout.
    #[tokio::test]
    async fn a_mirror_sending_past_the_range_is_cut_off_at_it() {
        let (base, _) =
            crate::tracker::http::endless::server("206 Partial Content", vec![], b'x').await;
        let out = tokio::time::timeout(
            Duration::from_secs(5),
            fetch_range(&client(), &format!("{base}/f"), 0, 16383, 1 << 30),
        )
        .await
        .expect("the fetch gave up on its own, well before its timeout");
        let e = out.expect_err("refused");
        assert!(e.contains("larger than"), "refused for its size: {e}");
    }

    /// ⭐ A mirror cannot redirect our GET to another internal host: the
    /// target, on 127.0.0.2, is never reached.
    #[tokio::test]
    async fn a_redirect_to_another_internal_host_is_not_followed() {
        let (inner, hits) = mirror("127.0.0.2", String::new()).await;
        let (outer, _) = mirror("127.0.0.1", format!("{inner}/x")).await;
        let out = fetch_range(&client(), &format!("{outer}/r"), 0, 3, 4).await;
        assert!(out.is_err(), "the redirect was refused: {out:?}");
        assert_eq!(
            hits.load(Ordering::Relaxed),
            0,
            "the internal target was never asked"
        );
    }

    /// A redirect that stays on the mirror's host is still followed: a LAN
    /// mirror moving a file to another port keeps working.
    #[tokio::test]
    async fn a_redirect_on_the_same_host_is_still_followed() {
        let (inner, hits) = mirror("127.0.0.1", String::new()).await;
        let (outer, _) = mirror("127.0.0.1", format!("{inner}/x")).await;
        let client = build_client(&cfg_internal(true)).expect("client");
        let out = fetch_range(&client, &format!("{outer}/r"), 0, 3, 4).await;
        assert_eq!(out.expect("followed"), b"abcd".to_vec());
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }

    /// Behind a proxy the guard judges addresses as written, and the operator
    /// is told so once, only when the guard is on.
    #[test]
    fn the_proxied_client_says_names_are_not_judged() {
        let note = proxied_names_note(false).expect("a note when the guard is on");
        assert!(note.contains("name") && note.contains("proxy"), "{note}");
        assert!(proxied_names_note(true).is_none());
    }

    /// The setting's doc no longer promises names are caught behind a proxy.
    #[test]
    fn the_allow_internal_doc_names_the_proxy_exception() {
        let doc = include_str!("config.rs");
        assert!(doc.contains("the proxy resolves the names"));
        assert!(doc.contains("is not caught"));
    }

    fn cfg_internal(allow: bool) -> EngineConfig {
        toml::from_str(&format!("webseed_allow_internal = {allow}")).expect("config")
    }

    /// A mirror NAMED in a torrent that resolves to this machine is not
    /// contacted by default.
    #[tokio::test]
    async fn a_mirror_name_that_resolves_to_loopback_is_not_contacted() {
        let (base, hits) = mirror("127.0.0.1", String::new()).await;
        let port = base.rsplit(':').next().unwrap();
        let client = build_client_hosts(
            &cfg_internal(false),
            &[("mirror.test", "127.0.0.1".parse().unwrap())],
        )
        .expect("client");
        let out = fetch_range(&client, &format!("http://mirror.test:{port}/x"), 0, 3, 4).await;
        assert!(out.is_err(), "refused: {out:?}");
        assert_eq!(
            hits.load(Ordering::Relaxed),
            0,
            "the mirror was never asked"
        );
    }

    /// With `webseed_allow_internal` the same name is fetched from.
    #[tokio::test]
    async fn a_mirror_name_that_resolves_to_loopback_is_contacted_when_allowed() {
        let (base, hits) = mirror("127.0.0.1", String::new()).await;
        let port = base.rsplit(':').next().unwrap();
        let client = build_client_hosts(
            &cfg_internal(true),
            &[("mirror.test", "127.0.0.1".parse().unwrap())],
        )
        .expect("client");
        let out = fetch_range(&client, &format!("http://mirror.test:{port}/x"), 0, 3, 4).await;
        assert_eq!(out.expect("fetched"), b"abcd".to_vec());
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }

    /// A mirror written as an internal address is refused by default, allowed
    /// with the option; a public one is untouched.
    #[test]
    fn a_mirror_written_as_an_internal_address_is_refused_by_default() {
        for u in [
            "http://127.0.0.1:8080/f",
            "http://192.168.99.5/f",
            "http://[::1]/f",
            "http://[::ffff:192.168.99.5]/f",
            "http://localhost/f",
        ] {
            assert!(mirror_allowed(u, false).is_err(), "{u} refused");
            assert!(mirror_allowed(u, true).is_ok(), "{u} allowed on request");
        }
        for u in ["http://mirror.example.org/f", "https://93.184.216.34/f"] {
            assert!(mirror_allowed(u, false).is_ok(), "{u} untouched");
        }
    }

    /// Behind a proxy on a local address (loopback, private, a name with no
    /// dot) a mirror given by a name is not fetched; behind a remote proxy, or
    /// with `webseed_allow_internal`, nothing changes.
    #[test]
    fn a_proxy_on_a_local_address_refuses_mirrors_given_by_a_name() {
        for u in [
            "socks5h://127.0.0.1:1080",
            "socks5h://user:pw@10.0.0.7:1080",
            "socks5h://[::1]:1080",
            "http://localhost:8888",
            "socks5h://vpn:1080",
        ] {
            assert!(proxy_is_local(u), "{u} is local");
        }
        for u in [
            "socks5h://203.0.113.9:1080",
            "http://proxy.example:3128",
            "socks5h://[2001:db8::1]:1080",
        ] {
            assert!(!proxy_is_local(u), "{u} is remote");
        }
        let cfg = |toml: &str| -> EngineConfig { toml::from_str(toml).expect("config") };
        assert!(names_refused_behind_proxy(&cfg(
            "announce_proxy = \"socks5h://127.0.0.1:1080\""
        )));
        assert!(!names_refused_behind_proxy(&cfg(
            "announce_proxy = \"socks5h://203.0.113.9:1080\""
        )));
        assert!(!names_refused_behind_proxy(&cfg(
            "announce_proxy = \"socks5h://127.0.0.1:1080\"\nwebseed_allow_internal = true"
        )));
        assert!(mirror_name_allowed("http://mirror.example/d/", false).is_ok());
        assert!(mirror_name_allowed("http://mirror.example/d/", true).is_err());
        assert!(mirror_name_allowed("http://203.0.113.5/d/", true).is_ok());
        assert!(mirror_name_allowed("http://[2001:db8::5]/d/", true).is_ok());
    }

    /// The walk over the mirrors skips a name when the proxy is local, and asks
    /// it otherwise.
    #[tokio::test]
    async fn the_walk_does_not_ask_a_mirror_name_behind_a_local_proxy() {
        let (base, hits) = mirror("127.0.0.1", String::new()).await;
        let port = base.rsplit(':').next().unwrap();
        let mut m = meta(false, "w", vec![("x", 4)]);
        m.url_list = vec![format!("http://mirror.test:{port}/")];
        let client = build_client_hosts(
            &cfg_internal(true),
            &[("mirror.test", "127.0.0.1".parse().unwrap())],
        )
        .expect("client");
        let end = fetch_from_mirrors(
            &client,
            &m,
            0,
            0,
            true,
            true,
            Duration::from_secs(5),
            || true,
        )
        .await
        .expect_err("refused");
        assert!(end.err.contains("local address"), "{}", end.err);
        assert_eq!(
            hits.load(Ordering::Relaxed),
            0,
            "the mirror was never asked"
        );
    }

    /// Behind a proxy on a local address a redirect to a name is not followed.
    #[tokio::test]
    async fn a_redirect_to_a_name_is_not_followed_behind_a_local_proxy() {
        let (inner, hits) = mirror("127.0.0.1", String::new()).await;
        let port = inner.rsplit(':').next().unwrap();
        let (outer, _) = mirror("127.0.0.1", format!("http://redirect.test:{port}/x")).await;
        let addr: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let client = |policy| {
            reqwest::Client::builder()
                .redirect(policy)
                .resolve("redirect.test", addr)
                .build()
                .expect("client")
        };
        let out = fetch_range(
            &client(redirect_policy_literal_only()),
            &format!("{outer}/r"),
            0,
            3,
            4,
        )
        .await;
        assert!(out.is_err(), "refused: {out:?}");
        assert_eq!(hits.load(Ordering::Relaxed), 0);
        let out = fetch_range(&client(redirect_policy()), &format!("{outer}/r"), 0, 3, 4).await;
        assert_eq!(out.expect("followed without the guard"), b"abcd".to_vec());
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }

    /// The client `build_client` makes for an engine whose proxy is on a local
    /// address does not follow a redirect to a name; with
    /// `webseed_allow_internal` it does.
    #[tokio::test]
    async fn a_client_behind_a_local_proxy_does_not_follow_a_redirect_to_a_name() {
        use axum::response::IntoResponse;
        let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let log = seen.clone();
        let app =
            axum::Router::new().fallback(move |req: axum::http::Request<axum::body::Body>| {
                let uri = req.uri().to_string();
                log.lock().unwrap().push(uri.clone());
                async move {
                    if uri.contains("redirect.test") {
                        (axum::http::StatusCode::PARTIAL_CONTENT, b"abcd".to_vec()).into_response()
                    } else {
                        (
                            axum::http::StatusCode::FOUND,
                            [("location", "http://redirect.test/x")],
                        )
                            .into_response()
                    }
                }
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let proxy = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let cfg = |extra: &str| -> EngineConfig {
            toml::from_str(&format!("announce_proxy = \"http://{proxy}\"\n{extra}"))
                .expect("config")
        };
        let client = build_client(&cfg("")).expect("client");
        let out = fetch_range(&client, "http://203.0.113.5/r", 0, 3, 4).await;
        assert!(out.is_err(), "refused: {out:?}");
        assert!(
            !seen
                .lock()
                .unwrap()
                .iter()
                .any(|u| u.contains("redirect.test")),
            "the name was never asked: {:?}",
            seen.lock().unwrap()
        );
        let client = build_client(&cfg("webseed_allow_internal = true")).expect("client");
        let out = fetch_range(&client, "http://203.0.113.5/r", 0, 3, 4).await;
        assert_eq!(out.expect("followed"), b"abcd".to_vec());
    }

    /// By default even a redirect on the same internal host is not followed.
    #[tokio::test]
    async fn a_redirect_to_an_internal_address_is_refused_by_default() {
        let (inner, hits) = mirror("127.0.0.1", String::new()).await;
        let (outer, _) = mirror("127.0.0.1", format!("{inner}/x")).await;
        let client = build_client(&cfg_internal(false)).expect("client");
        let out = fetch_range(&client, &format!("{outer}/r"), 0, 3, 4).await;
        assert!(out.is_err(), "refused: {out:?}");
        assert_eq!(hits.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn internal_hosts_are_recognised_in_every_spelling() {
        for h in [
            "localhost",
            "a.localhost",
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.99.1",
            "169.254.169.254",
            "100.64.0.1", // leak-ok: CGNAT, internal by definition
            "0.0.0.0",
            "[::1]",
            "[fc00::1]",
            "[fe80::1]",
            "[::ffff:127.0.0.1]",
            "[::ffff:192.168.0.1]",
        ] {
            assert!(is_internal_host(h), "{h} is internal");
        }
        for h in [
            "archive.org",
            "[2001:db8::1]",
            "93.184.216.34", // leak-ok: public address, a counter-example
            "100.128.0.1",   // leak-ok: public address, a counter-example
            "1.1.1.1",       // leak-ok: public addresses, the counter-examples
        ] {
            assert!(!is_internal_host(h), "{h} is not");
        }
    }

    /// Alignment padding between two files (BEP 47, v2): the mirror is asked
    /// for the two files only, and each lands at its place in the stream.
    #[test]
    fn a_padded_span_asks_for_the_files_and_places_them() {
        let mut m = meta(true, "set", vec![("a.bin", 100), ("b.bin", 50)]);
        m.files[1].offset = 16384; // a.bin, then padding to the next piece
        m.total_size = 16384 + 50;
        m.num_pieces = 2;
        let reqs = span_file_ranges(&m, 0, 1);
        assert_eq!(
            reqs.iter().map(|r| (r.1, r.2)).collect::<Vec<_>>(),
            vec![(0, 99), (0, 49)]
        );
        assert_eq!(span_file_starts(&m, 0, 1), vec![0, 16384]);
        assert_eq!(span_byte_range(&m, 0, 1), (0, 16384 + 50));
    }

    fn meta(multi: bool, name: &str, files: Vec<(&str, u64)>) -> TorrentMeta {
        let mut offset = 0u64;
        let files = files
            .into_iter()
            .map(|(p, len)| {
                let f = FileEntry {
                    path: PathBuf::from(p),
                    offset,
                    length: len,
                };
                offset += len;
                f
            })
            .collect();
        TorrentMeta {
            info_hash: [0u8; 20],
            name: name.to_string(),
            num_pieces: 1,
            piece_length: 16384,
            total_size: offset,
            files,
            trackers: vec![],
            url_list: vec![],
            private: false,
            multi_file: multi,
            info_dict_len: 0,
            v2: false,
            renames: Default::default(),
        }
    }

    /// The Internet Archive shape: a directory base, a multi-file torrent whose
    /// name is the item identifier.
    #[test]
    fn multi_file_url_is_base_name_path() {
        let m = meta(true, "my-item", vec![("a/b.txt", 10)]);
        assert_eq!(
            file_url("https://archive.org/download/", &m, &m.files[0]),
            "https://archive.org/download/my-item/a/b.txt"
        );
    }

    /// A base with no trailing slash still separates cleanly.
    #[test]
    fn multi_file_url_tolerates_missing_slash() {
        let m = meta(true, "item", vec![("f.bin", 4)]);
        assert_eq!(
            file_url("http://h/items", &m, &m.files[0]),
            "http://h/items/item/f.bin"
        );
    }

    /// Single-file, base is a directory -> append the torrent name.
    #[test]
    fn single_file_directory_base_appends_name() {
        let m = meta(false, "movie.mkv", vec![("movie.mkv", 100)]);
        assert_eq!(
            file_url("http://h/d/", &m, &m.files[0]),
            "http://h/d/movie.mkv"
        );
    }

    /// Single-file, base is the file itself -> use it verbatim. Appending the
    /// name here would produce `.../movie.mkv/movie.mkv` and 404 every fetch.
    #[test]
    fn single_file_direct_base_is_used_as_is() {
        let m = meta(false, "movie.mkv", vec![("movie.mkv", 100)]);
        assert_eq!(
            file_url("http://h/d/movie.mkv", &m, &m.files[0]),
            "http://h/d/movie.mkv"
        );
    }

    /// A single-piece span covers exactly that piece.
    #[test]
    fn span_of_one_piece_is_that_piece() {
        let mut m = meta(true, "i", vec![("f", 40000)]);
        m.piece_length = 16384;
        m.num_pieces = 3;
        m.total_size = 40000;
        assert_eq!(span_byte_range(&m, 1, 1), (16384, 32768));
    }

    /// A multi-piece span runs from the first piece's start to the last one's
    /// end — the whole point of the batch.
    #[test]
    fn span_covers_first_start_to_last_end() {
        let mut m = meta(true, "i", vec![("f", 40000)]);
        m.piece_length = 16384;
        m.num_pieces = 3;
        m.total_size = 40000;
        assert_eq!(span_byte_range(&m, 0, 2), (0, 40000));
    }

    /// The last piece is short, and the span must stop at the real end of the
    /// torrent rather than at a rounded piece boundary — asking archive.org for
    /// bytes past EOF is how you earn a 416 on every final span.
    #[test]
    fn span_stops_at_the_short_tail_piece() {
        let mut m = meta(true, "i", vec![("f", 40000)]);
        m.piece_length = 16384;
        m.num_pieces = 3;
        m.total_size = 40000;
        let (_, end) = span_byte_range(&m, 2, 2);
        assert_eq!(end, 40000);
        assert!(end < 3 * 16384);
    }

    /// A span that straddles three files resolves to three requests, each
    /// clipped to its own file's coordinates. Getting these offsets wrong is
    /// how a span silently assembles corrupt bytes that then fail SHA1.
    #[test]
    fn span_splits_into_one_request_per_file_touched() {
        let mut m = meta(true, "it", vec![("a", 100), ("b", 100), ("c", 100)]);
        m.piece_length = 150;
        m.num_pieces = 2;
        m.total_size = 300;
        // pieces 0..=1 cover bytes 0..300 = all three files
        let r = span_file_ranges(&m, 0, 1);
        assert_eq!(r.len(), 3);
        assert_eq!((r[0].1, r[0].2), (0, 99));
        assert_eq!((r[1].1, r[1].2), (0, 99));
        assert_eq!((r[2].1, r[2].2), (0, 99));
    }

    /// A span covering only the middle of the stream must not request the
    /// files it does not touch, and must clip the ones it partially covers.
    #[test]
    fn span_clips_partial_files_and_skips_untouched_ones() {
        let mut m = meta(true, "it", vec![("a", 100), ("b", 100), ("c", 100)]);
        m.piece_length = 50;
        m.num_pieces = 6;
        m.total_size = 300;
        // piece 2 = bytes 100..150 -> file b only, its first 50 bytes
        let r = span_file_ranges(&m, 2, 2);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, 1, "file b");
        assert_eq!((r[0].1, r[0].2), (0, 49));
    }

    /// A zero-length file sits at an offset but owns no bytes; requesting a
    /// range on it would be a guaranteed 416.
    #[test]
    fn zero_length_files_are_never_requested() {
        let mut m = meta(true, "it", vec![("a", 100), ("empty", 0), ("b", 100)]);
        m.piece_length = 200;
        m.num_pieces = 1;
        m.total_size = 200;
        let r = span_file_ranges(&m, 0, 0);
        assert_eq!(r.len(), 2);
        assert!(r.iter().all(|x| x.0 != 1), "file `empty` was asked for");
    }

    /// Names routinely carry spaces and accents; each segment is encoded on its
    /// own so the separators survive.
    #[test]
    fn segments_are_percent_encoded_but_slashes_survive() {
        let m = meta(true, "a b", vec![("dir/é f.txt", 3)]);
        assert_eq!(
            file_url("http://h/", &m, &m.files[0]),
            "http://h/a%20b/dir/%C3%A9%20f.txt"
        );
    }

    /// A four-piece torrent whose picker counts in an engine budget of `budget` bytes.
    fn budgeted(budget: u64) -> (TorrentMeta, crate::torrent::piece_picker::PiecePicker) {
        use crate::torrent::piece_picker::{PieceMem, PiecePicker};
        let mut m = meta(false, "w", vec![("a.bin", 4 * 16384)]);
        m.num_pieces = 4;
        let mem = Arc::new(PieceMem::default());
        mem.set_budget(budget);
        let mut p = PiecePicker::new(4);
        p.attach_mem(mem);
        (m, p)
    }

    /// ⭐ A webseed spends the same download memory a peer does: with the
    /// engine's budget used up by a piece in flight, it starts nothing.
    #[test]
    fn a_webseed_starts_no_piece_when_the_budget_is_spent() {
        let (m, mut p) = budgeted(16384);
        assert!(p
            .start_piece_within_budget(3, 16384, BLOCK_SIZE, 1)
            .is_some());
        let run = reserve_run(&mut p, &m, 2, 64);
        assert!(run.is_empty(), "no room, no run: {run:?}");
        assert!(!p.is_pending(0), "and nothing was reserved behind its back");
    }

    /// ⭐ A run stops growing where the budget runs out, instead of reserving
    /// every piece up to the byte target regardless of it.
    #[test]
    fn a_webseed_run_stops_where_the_budget_runs_out() {
        let (m, mut p) = budgeted(2 * 16384);
        let run = reserve_run(&mut p, &m, 2, 64);
        assert_eq!(run, vec![0, 1], "two pieces fit the budget, not four");
    }

    /// A torrent of `n` one-byte files whose pieces are 16 bytes.
    fn many_tiny_files(n: usize) -> TorrentMeta {
        let names: Vec<String> = (0..n).map(|i| format!("f{i}")).collect();
        let files: Vec<(&str, u64)> = names.iter().map(|s| (s.as_str(), 1u64)).collect();
        let mut m = meta(true, "t", files);
        m.piece_length = 16;
        m.num_pieces = (n as u32).div_ceil(16);
        m
    }

    /// ⭐ A run does not grow into thousands of requests to a host the torrent
    /// chose: it stops at the file cap.
    #[test]
    fn a_run_over_many_tiny_files_stops_at_the_request_cap() {
        let m = many_tiny_files(5000);
        let mut p = crate::torrent::piece_picker::PiecePicker::new(m.num_pieces);
        let run = reserve_run(&mut p, &m, 2, 64);
        assert!(!run.is_empty());
        let reqs = span_file_ranges(&m, run[0], *run.last().unwrap()).len();
        assert!(
            reqs <= SPAN_MAX_FILES,
            "one span asked for {reqs} files ({} pieces)",
            run.len()
        );
    }

    /// ⭐ Mirrors that accept and then say nothing do not hold a span's pieces
    /// (and the engine's download memory behind them) for a request timeout
    /// each: the whole walk has a deadline.
    #[tokio::test]
    async fn stalling_mirrors_are_given_up_on_at_the_walk_deadline() {
        let app = axum::Router::new().fallback(|| async {
            std::future::pending::<()>().await;
            axum::http::StatusCode::OK
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut m = meta(false, "w", vec![("a.bin", 4)]);
        m.url_list = (0..4)
            .map(|i| format!("http://{addr}/m{i}/a.bin"))
            .collect();
        let c = client();
        let walk = fetch_from_mirrors(
            &c,
            &m,
            0,
            0,
            true,
            false,
            Duration::from_millis(500),
            || true,
        );
        let out = tokio::time::timeout(Duration::from_secs(10), walk)
            .await
            .expect("the walk ended at its deadline, not after a request timeout per mirror");
        let end = out.expect_err("nothing was served");
        assert!(!end.stopped, "a stall is a failure, not a stop");
    }

    /// A torrent that stops wanting a webseed is not asked of the next mirror.
    #[tokio::test]
    async fn a_walk_stops_when_the_torrent_no_longer_wants_it() {
        let m = {
            let mut m = meta(false, "w", vec![("a.bin", 4)]);
            m.url_list = vec!["http://127.0.0.1:9/a.bin".into()];
            m
        };
        let end = fetch_from_mirrors(
            &client(),
            &m,
            0,
            0,
            true,
            false,
            Duration::from_secs(5),
            || false,
        )
        .await
        .expect_err("stopped");
        assert!(end.stopped);
    }

    /// ⭐ A host that refuses the first request of a span is not asked for the
    /// other ninety-nine.
    #[tokio::test]
    async fn a_span_stops_at_its_first_refused_request() {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = hits.clone();
        let app = axum::Router::new().fallback(move || {
            let h = h.clone();
            async move {
                h.fetch_add(1, Ordering::Relaxed);
                axum::http::StatusCode::NOT_FOUND
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let names: Vec<String> = (0..100).map(|i| format!("f{i}")).collect();
        let files: Vec<(&str, u64)> = names.iter().map(|s| (s.as_str(), 1u64)).collect();
        let m = meta(true, "t", files);
        let out = fetch_span(&client(), &m, &format!("http://{addr}/"), 0, 0).await;
        assert!(out.is_err(), "a 404 is a failure");
        let n = hits.load(Ordering::Relaxed);
        assert!(
            n <= 2 * SPAN_FILE_PARALLEL,
            "{n} requests went out after a refusal"
        );
    }

    /// ⭐ The addresses of a piece's files are built as the requests go out,
    /// not all of them before the first: one piece may hold thousands of files.
    #[tokio::test]
    async fn file_addresses_are_built_as_the_requests_go_out() {
        let app = axum::Router::new().fallback(|| async { axum::http::StatusCode::NOT_FOUND });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut m = many_tiny_files(5000);
        m.piece_length = 16384;
        m.num_pieces = 1;
        URLS_BUILT.with(|n| n.set(0));
        let out = fetch_span(&client(), &m, &format!("http://{addr}/"), 0, 0).await;
        assert!(out.is_err(), "a 404 is a failure");
        let built = URLS_BUILT.with(|n| n.get());
        assert!(
            built <= 2 * SPAN_FILE_PARALLEL,
            "{built} addresses built for a mirror that refused the first request"
        );
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;
    use crate::torrent::TorrentManager;

    fn manager(tag: &str) -> (Arc<TorrentManager>, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "typhon-ws-{tag}-{}-{:?}",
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
            Arc::new(crate::disk::DiskManager::new(16)),
        ));
        (mgr, root)
    }

    /// Bencode lengths are COMPUTED. `url-list` is what makes a torrent
    /// webseedable at all.
    fn torrent_bytes(name: &str, webseed: Option<&str>) -> Vec<u8> {
        torrent_bytes_with(name, webseed, false)
    }

    fn torrent_bytes_with(name: &str, webseed: Option<&str>, private: bool) -> Vec<u8> {
        let mut info = Vec::new();
        info.extend_from_slice(format!("d6:lengthi16384e4:name{}:{name}", name.len()).as_bytes());
        info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
        let mut piece = [0xABu8; 20];
        piece[0] = name.as_bytes()[0];
        piece[1] = name.len() as u8;
        info.extend_from_slice(&piece);
        if private {
            info.extend_from_slice(b"7:privatei1e");
        }
        info.push(b'e');

        let announce = "https://tracker.example/announce";
        let mut out = Vec::new();
        out.extend_from_slice(format!("d8:announce{}:{announce}", announce.len()).as_bytes());
        out.extend_from_slice(b"4:info");
        out.extend_from_slice(&info);
        if let Some(u) = webseed {
            out.extend_from_slice(format!("8:url-list{}:{u}", u.len()).as_bytes());
        }
        out.push(b'e');
        out
    }

    fn torrent(
        mgr: &Arc<TorrentManager>,
        name: &str,
        webseed: Option<&str>,
        seed_mode: bool,
    ) -> Arc<TorrentState> {
        let (ih, _) = mgr
            .add_torrent_bytes(&torrent_bytes(name, webseed), "/tmp", true, seed_mode)
            .unwrap_or_else(|e| panic!("add {name}: {e}"));
        mgr.get(&ih).expect("just added")
    }

    /// ⭐ A torrent with no `url-list` has no webseed to pull from. Trying
    /// anyway is a request to nowhere on every tick.
    #[test]
    fn a_torrent_without_a_url_list_is_not_a_webseed_candidate() {
        let (mgr, root) = manager("nolist");
        let t = torrent(&mgr, "plain", None, false);
        assert!(!wants_webseed(&t));
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ Seed mode means the data is already here. Pulling it from a webseed
    /// would re-download a library the operator told us to take on trust --
    /// and pay for the bandwidth twice.
    #[test]
    fn a_seed_mode_torrent_never_pulls_from_a_webseed() {
        let (mgr, root) = manager("seedmode");
        let t = torrent(&mgr, "seeded", Some("https://archive.example/files/"), true);
        assert!(!wants_webseed(&t), "seed mode has nothing to fetch");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Once pieces of it are known to be missing, it is a download like any
    /// other.
    #[test]
    fn a_seed_mode_torrent_found_incomplete_pulls_from_its_webseed() {
        let (mgr, root) = manager("seedmodegap");
        let t = torrent(&mgr, "gap", Some("https://archive.example/files/"), true);
        t.retract_pieces(&[0], "found missing");
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        t.is_paused.store(false, Ordering::Relaxed);
        assert!(wants_webseed(&t));
        let _ = std::fs::remove_dir_all(root);
    }

    /// A seed-only torrent takes nothing from a webseed either.
    #[test]
    fn a_seed_only_torrent_never_pulls_from_a_webseed() {
        let (mgr, root) = manager("seedonly");
        let t = torrent(&mgr, "held", Some("https://archive.example/files/"), false);
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        t.is_paused.store(false, Ordering::Relaxed);
        assert!(wants_webseed(&t), "an ordinary download does want it");
        t.seed_only.store(true, Ordering::Relaxed);
        assert!(!wants_webseed(&t), "seed only has nothing to fetch");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A paused or removed torrent is not fetched: pausing must actually stop
    /// the traffic, not just the peer connections.
    #[test]
    fn a_paused_or_removed_torrent_is_not_fetched() {
        let (mgr, root) = manager("paused");
        let t = torrent(
            &mgr,
            "paused",
            Some("https://archive.example/files/"),
            false,
        );

        t.is_paused.store(true, Ordering::Relaxed);
        assert!(!wants_webseed(&t), "a paused torrent pulls nothing");

        t.is_paused.store(false, Ordering::Relaxed);
        t.is_removed.store(true, Ordering::Relaxed);
        assert!(!wants_webseed(&t), "a removed torrent pulls nothing");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Only a DOWNLOADING torrent pulls. A seeding one has everything, and a
    /// stopped one was told not to.
    #[test]
    fn only_a_downloading_torrent_pulls_from_a_webseed() {
        let (mgr, root) = manager("status");
        let t = torrent(
            &mgr,
            "status",
            Some("https://archive.example/files/"),
            false,
        );
        for status in [
            TorrentStatus::Seeding,
            TorrentStatus::Stopped,
            TorrentStatus::Error,
        ] {
            t.status.store(status as u8, Ordering::Relaxed);
            assert!(!wants_webseed(&t), "{status:?} must not pull");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// Default unchanged (no new symbol, so it also compiles on the parent): a
    /// private torrent with a `url-list` still wants its webseeds.
    #[test]
    fn a_private_torrent_with_a_url_list_still_pulls_by_default() {
        let (mgr, root) = manager("privdefault");
        let bytes = torrent_bytes_with("privdef", Some("https://archive.example/files/"), true);
        let (ih, _) = mgr.add_torrent_bytes(&bytes, "/tmp", false, false).unwrap();
        let t = mgr.get(&ih).unwrap();
        assert!(t.meta.private, "the fixture must really be private");
        assert!(wants_webseed(&t));
        let _ = std::fs::remove_dir_all(root);
    }

    /// With `webseed_private = false` a private torrent never contacts the
    /// mirrors its `url-list` names; a public one is unaffected, and the
    /// default (private allowed) is the behaviour so far.
    #[test]
    fn a_private_torrent_skips_its_webseeds_when_the_option_says_so() {
        let (mgr, root) = manager("privopt");
        let mut ids = Vec::new();
        for (name, private) in [("pub", false), ("priv", true)] {
            let bytes = torrent_bytes_with(name, Some("https://archive.example/files/"), private);
            let (ih, _) = mgr.add_torrent_bytes(&bytes, "/tmp", false, false).unwrap();
            ids.push(mgr.get(&ih).unwrap());
        }
        let (public, private) = (&ids[0], &ids[1]);
        assert!(private.meta.private, "the fixture must really be private");
        let ws = mgr.webseed();
        assert!(
            wants_webseed_in(public, ws) && wants_webseed_in(private, ws),
            "default: both pull"
        );
        ws.set_private_allowed(false);
        assert!(wants_webseed_in(public, ws), "a public torrent still pulls");
        assert!(
            !wants_webseed_in(private, ws),
            "a private torrent no longer does"
        );
        ws.set_private_allowed(true);
        assert!(wants_webseed_in(private, ws));
        let _ = std::fs::remove_dir_all(root);
    }

    /// The queue is empty on a fresh engine, and asking for a candidate must
    /// answer None rather than spin.
    #[test]
    fn an_empty_queue_yields_no_candidate() {
        let (mgr, root) = manager("emptyq");
        assert!(next_candidate(&mgr).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A hash queued for a torrent that has since gone is dropped rather
    /// than claimed forever -- otherwise the claim leaks and that hash can
    /// never be webseeded again.
    #[test]
    fn a_queued_hash_whose_torrent_vanished_is_dropped_not_claimed() {
        let (mgr, root) = manager("ghostq");
        let absent = [7u8; 20];
        mgr.webseed().queue.lock().unwrap().push_back(absent);

        assert!(next_candidate(&mgr).is_none(), "nothing to hand out");
        assert!(
            !mgr.webseed().claimed.contains(&absent),
            "the claim was released rather than leaked"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A queued candidate that IS eligible comes back, and comes back claimed
    /// so a second worker does not take it too.
    #[test]
    fn an_eligible_candidate_is_handed_out_once() {
        let (mgr, root) = manager("claim");
        let t = torrent(
            &mgr,
            "pullme",
            Some("https://archive.example/files/"),
            false,
        );
        // The fixture adds it stopped.
        t.is_paused.store(false, Ordering::Relaxed);
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);

        mgr.webseed().queue.lock().unwrap().push_back(t.info_hash);
        let got = next_candidate(&mgr).expect("an eligible torrent is handed out");
        assert_eq!(got.info_hash, t.info_hash);
        assert!(
            mgr.webseed().claimed.contains(&t.info_hash),
            "it is claimed"
        );
        // Queued again while the first worker has it: nobody else takes it.
        mgr.webseed().queue.lock().unwrap().push_back(t.info_hash);
        assert!(next_candidate(&mgr).is_none(), "handed out twice");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐⭐ HTTP/1.1 ONLY, and this is the whole performance story: archive.org
    /// negotiates h2, and reqwest then multiplexes every concurrent request
    /// onto ONE TCP connection -- 2.7 MB/s against 20.78 MB/s for the same
    /// host over h1. The client must build, with the configured user agent.
    #[test]
    fn the_webseed_client_builds_from_the_engine_config() {
        let cfg: EngineConfig =
            toml::from_str("").expect("every EngineConfig field has a serde default");
        assert!(
            build_client(&cfg).is_ok(),
            "the client must build on a default config"
        );
    }

    /// A URL segment is percent-encoded so a file with a space or an accent
    /// resolves. Leaving it raw produces a 404 on the one file that needed it.
    #[test]
    fn a_url_segment_is_percent_encoded() {
        assert_eq!(enc_segment("plain"), "plain");
        assert_eq!(enc_segment("a b"), "a%20b");
        assert_eq!(enc_segment("caf\u{e9}"), "caf%C3%A9");
        assert_eq!(
            enc_segment("a/b"),
            "a%2Fb",
            "a separator inside a name is escaped"
        );
    }

    /// The unreserved set is left alone -- escaping it would still resolve but
    /// produces URLs nobody can read, and some servers compare literally.
    #[test]
    fn unreserved_characters_are_left_alone() {
        assert_eq!(enc_segment("A-Z_a-z.0-9~"), "A-Z_a-z.0-9~");
    }

    /// Counting a run's requests does not build their addresses.
    #[tokio::test]
    async fn a_run_is_counted_without_building_its_addresses() {
        let (mgr, root) = manager("countonly");
        let mut t = b"d4:infod5:filesl".to_vec();
        for i in 0..2000 {
            t.extend_from_slice(format!("d6:lengthi1e4:pathl4:{i:04}ee").as_bytes());
        }
        t.extend_from_slice(b"e4:name4:many12:piece lengthi16384e6:pieces20:");
        t.extend_from_slice(&[7u8; 20]);
        // An internal address: refused before any request.
        t.extend_from_slice(b"e8:url-list19:http://127.0.0.1:9/e");
        let (ih, _) = mgr.add_torrent_bytes(&t, "/tmp", false, false).unwrap();
        let t = mgr.get(&ih).unwrap();
        assert!(wants_webseed(&t), "the fixture must want its web seed");
        let ws = WebseedState::default();
        let disk = Arc::new(DiskManager::new(16));
        URLS_BUILT.with(|n| n.set(0));
        let out = drive_torrent(&reqwest::Client::new(), &t, &disk, &ws).await;
        assert!(out.unwrap_err().contains("internal address"));
        assert_eq!(ws.n_reqs.load(Ordering::Relaxed), 2000, "still counted");
        assert_eq!(URLS_BUILT.with(|n| n.get()), 0, "addresses built to count");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A torrent of one file cut in `piece`-byte pieces, with these mirrors.
    fn mirrored(
        mgr: &Arc<TorrentManager>,
        name: &str,
        (pieces, piece): (usize, usize),
        urls: &[String],
    ) -> Arc<TorrentState> {
        let mut t = format!(
            "d4:infod6:lengthi{}e4:name{}:{name}12:piece lengthi{piece}e6:pieces{}:",
            pieces * piece,
            name.len(),
            pieces * 20
        )
        .into_bytes();
        t.extend(std::iter::repeat_n(7u8, pieces * 20));
        t.extend_from_slice(b"e8:url-listl");
        for u in urls {
            t.extend_from_slice(format!("{}:{u}", u.len()).as_bytes());
        }
        t.extend_from_slice(b"ee");
        let (ih, _) = mgr.add_torrent_bytes(&t, "/tmp", false, false).unwrap();
        let t = mgr.get(&ih).unwrap();
        assert!(wants_webseed(&t), "the fixture must want its web seed");
        t
    }

    /// The longest a peer's next block would have had to wait, looked at for
    /// `during`.
    async fn worst_wait(t: &TorrentState, during: Duration) -> Duration {
        let began = std::time::Instant::now();
        let mut worst = Duration::ZERO;
        while began.elapsed() < during {
            worst = worst.max(t.rate_chain(Dir::Down).behind());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        worst
    }

    /// Far below the delay after which a peer gives its pieces back.
    const SHORT: Duration =
        Duration::from_secs(crate::peer::download::PIECE_STALL_TIMEOUT.as_secs() / 8);

    /// ⭐ Pieces that take minutes under the cap do not put the peers minutes
    /// behind, however many torrents pull from a mirror.
    #[tokio::test]
    async fn large_pieces_do_not_put_the_peers_behind() {
        // Connects, and never answers.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = [format!("http://{}/f", listener.local_addr().unwrap())];
        let (mgr, root) = manager("largepieces");
        mgr.rates().engine.down.set_rate(8 * 1024);
        mgr.webseed().allow_internal.store(true, Ordering::Relaxed);
        let disk = Arc::new(DiskManager::new(16));
        let all: Vec<_> = (0..8)
            .map(|i| mirrored(&mgr, &format!("large{i}"), (4, 1 << 20), &url))
            .collect();
        let mut tasks = tokio::task::JoinSet::new();
        for t in all.clone() {
            let (mgr, disk) = (mgr.clone(), disk.clone());
            tasks.spawn(async move {
                let _ = drive_torrent(&reqwest::Client::new(), &t, &disk, mgr.webseed()).await;
            });
        }
        let worst = worst_wait(&all[0], Duration::from_secs(2)).await;
        assert!(worst < SHORT, "a peer's next block would wait {worst:?}");
        drop(tasks);
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ What a list of failing mirrors sent is charged to the cap a little at
    /// a time too.
    #[tokio::test]
    async fn failing_mirrors_do_not_put_the_peers_behind() {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = hits.clone();
        // Agrees to send the range, and sends all of it but a byte.
        let app = axum::Router::new().fallback(move || {
            h.fetch_add(1, Ordering::Relaxed);
            async { (axum::http::StatusCode::PARTIAL_CONTENT, vec![0u8; 32767]) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let urls: Vec<_> = (0..8).map(|i| format!("http://{addr}/m{i}")).collect();
        let (mgr, root) = manager("failingmirrors");
        mgr.rates().engine.down.set_rate(1024);
        mgr.webseed().allow_internal.store(true, Ordering::Relaxed);
        let t = mirrored(&mgr, "failing", (1, 32768), &urls);
        let (m, u) = (mgr.clone(), t.clone());
        let drive = tokio::spawn(async move {
            let disk = Arc::new(DiskManager::new(16));
            drive_torrent(&reqwest::Client::new(), &u, &disk, m.webseed()).await
        });
        let worst = worst_wait(&t, Duration::from_secs(3)).await;
        assert_eq!(hits.load(Ordering::Relaxed), 8, "every mirror was asked");
        assert!(worst < SHORT, "a peer's next block would wait {worst:?}");
        assert!(!drive.is_finished(), "what was sent is still to be paid");
        assert!(!t.picker.get().unwrap().lock().unwrap().is_pending(0));

        // Paused, it pays no more: its worker, and the turn it holds under a
        // shared cap, go to the others.
        t.is_paused.store(true, Ordering::Relaxed);
        let out = tokio::time::timeout(Duration::from_secs(5), drive).await;
        assert!(out.expect("a paused torrent still pays").unwrap().is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ A mirror that agrees to send a range and sends a byte of it is charged
    /// that byte, not the range.
    #[tokio::test]
    async fn what_a_mirror_did_not_send_is_not_charged() {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = hits.clone();
        let app = axum::Router::new().fallback(move || {
            h.fetch_add(1, Ordering::Relaxed);
            async { (axum::http::StatusCode::PARTIAL_CONTENT, "x") }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let urls: Vec<_> = (0..8).map(|i| format!("http://{addr}/m{i}")).collect();
        let (mgr, root) = manager("unsentbytes");
        mgr.rates().engine.down.set_rate(1024);
        mgr.webseed().allow_internal.store(true, Ordering::Relaxed);
        let t = mirrored(&mgr, "unsent", (1, 32768), &urls);
        let disk = Arc::new(DiskManager::new(16));
        let client = reqwest::Client::new();
        let drive = drive_torrent(&client, &t, &disk, mgr.webseed());
        let out = tokio::time::timeout(Duration::from_secs(10), drive).await;
        assert!(out.expect("it pays for bytes nobody sent").is_err());
        assert_eq!(hits.load(Ordering::Relaxed), 8, "every mirror was asked");
        let _ = std::fs::remove_dir_all(root);
    }

    /// ⭐ Mirrors that book large pieces under a shared cap keep to it, and a
    /// peer goes on getting its blocks. A torrent waiting on a cap of its own
    /// does not hold the others up.
    #[tokio::test(start_paused = true)]
    async fn mirrors_book_in_turn_and_a_peer_keeps_its_share() {
        use crate::torrent::ratelimit::{Admit, Gate};
        const RATE: u64 = 100 * 1024;
        const PIECE: u64 = 4 << 20;
        let (mgr, root) = manager("bookinturn");
        mgr.rates().engine.down.set_rate(RATE);
        let url = ["http://127.0.0.1:9/f".to_string()];
        let slow = mirrored(&mgr, "slow", (1, PIECE as usize), &url);
        slow.set_rate_limits(None, Some(1024));
        let began = tokio::time::Instant::now();
        let mut tasks = tokio::task::JoinSet::new();
        let mut own = tokio::task::JoinSet::new();
        let m = mgr.clone();
        own.spawn(async move { book(&slow, m.webseed(), PIECE, || true).await });
        tokio::task::yield_now().await;
        for i in 0..4 {
            let t = mirrored(&mgr, &format!("turn{i}"), (1, PIECE as usize), &url);
            let m = mgr.clone();
            tasks.spawn(async move { book(&t, m.webseed(), PIECE, || true).await });
        }
        let t = mirrored(&mgr, "peer", (1, PIECE as usize), &url);
        let (mut gate, mut last, mut gap, mut got) = (Gate::default(), began, Duration::ZERO, 0u64);
        while !tasks.is_empty() {
            match gate.admit(16384, &t.rate_chain(Dir::Down)) {
                Admit::Now => {
                    got += 16384;
                    gap = gap.max(last.elapsed());
                    last = tokio::time::Instant::now();
                }
                Admit::Wait(at) => tokio::time::sleep_until(at).await,
            }
            while let Some(n) = tasks.try_join_next() {
                assert_eq!(n.unwrap(), PIECE);
            }
        }
        assert!(gap < Duration::from_secs(5), "a block came after {gap:?}");
        let (moved, took) = (4 * PIECE + got, began.elapsed().as_secs_f64());
        assert!(
            moved as f64 <= RATE as f64 * (took + 1.0),
            "{moved} bytes in {took} s"
        );
        assert!(own.try_join_next().is_none(), "the slow one still waits");
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod embedded_address_tests {
    use super::*;

    fn internal(s: &str) -> bool {
        is_internal_ip(s.parse().unwrap())
    }

    #[test]
    fn an_internal_address_in_another_form_is_still_internal() {
        for a in [
            "64:ff9b::127.0.0.1",
            "64:ff9b:1::192.168.50.1",
            "64:ff9b:1:ffff::10.0.0.1",
            "::10.0.0.1",
            "2002:c0a8:1::",
            // Teredo: client 192.168.0.1, written inverted.
            "2001:0:808:808:0:0:3f57:fffe",
            // Teredo: server 10.0.0.1.
            "2001:0:a00:1:0:0:f7f7:f7f7",
            "fec0::1",
            "febf::1",
            "0.1.2.3",
        ] {
            assert!(internal(a), "{a}");
        }
    }

    /// The wider list refuses; it does not let a fetch count as one that
    /// began on the LAN, which would lift the check on its redirects.
    #[test]
    fn a_fetch_does_not_begin_inside_on_the_wider_list() {
        let began_inside =
            |host: &str| StartGuard::for_url(&format!("http://{host}/")).began_internal();
        for h in [
            "0.1.2.3",
            "[fec0::1]",
            "[64:ff9b::a00:1]",
            "[2002:c0a8:1::]",
        ] {
            assert!(!began_inside(h), "{h}");
            assert!(is_internal_host(h), "{h} is still refused");
        }
        for h in [
            "127.0.0.1",
            "192.168.50.1",
            "100.64.0.1", // leak-ok
            "[fd00::1]",
            "localhost",
        ] {
            assert!(began_inside(h), "{h}");
        }
    }

    #[test]
    fn a_public_address_in_those_forms_stays_public() {
        for a in [
            "64:ff9b::8.8.8.8",
            "2002:808:808::",
            "2001:0:808:808:0:0:f7f7:f7f7",
            "2001:db8::1",
            "2606:4700::1111",
            "64:ff9b:1::8.8.8.8",
            // What a "fake-ip" DNS answers: refusing it would break every
            // fetch by name behind one.
            "198.18.0.1", // leak-ok
            "1.0.0.1",
        ] {
            assert!(!internal(a), "{a}");
        }
    }
}

#[cfg(test)]
mod hostless_mirror_tests {
    use super::*;

    /// With any of these as the base, a torrent named `192.0.2.1` would have
    /// had its files fetched from that address.
    #[test]
    fn a_mirror_without_a_host_is_refused() {
        for base in [
            "http://",
            "http:",
            "http:/",
            "https://",
            "https:",
            "http://\t/",
            "",
            "not a url",
        ] {
            assert!(mirror_allowed(base, false).is_err(), "{base:?}");
            assert!(mirror_allowed(base, true).is_err(), "{base:?}");
        }
        assert!(mirror_allowed("https://mirror.example/d/", false).is_ok());
    }
}

#[cfg(test)]
mod url_masking_tests {
    use super::*;

    const URL: &str = "http://user:hunter2@127.0.0.1:1/SECRETPATH/f?passkey=SECRETQUERY";

    #[test]
    fn a_mirror_is_named_by_its_scheme_host_and_port() {
        assert_eq!(shown_url(URL), "http://127.0.0.1:1");
        assert_eq!(shown_url("https://m.example/k/f"), "https://m.example");
        assert_eq!(shown_url("nonsense SECRETPATH"), "<webseed url>");
    }

    #[tokio::test]
    async fn a_failed_fetch_does_not_repeat_the_url() {
        let client = reqwest::Client::new();
        let e = fetch_range(&client, URL, 0, 3, 4)
            .await
            .expect_err("nothing listens on port 1");
        for secret in ["hunter2", "SECRETPATH", "SECRETQUERY"] {
            assert!(!e.contains(secret), "{e}");
        }
        assert!(e.contains("127.0.0.1:1"), "{e}");
    }
}
