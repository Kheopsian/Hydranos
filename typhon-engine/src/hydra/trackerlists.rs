//! Tracker lists fetched from a URL, for the "add trackers" workflow action.
//!
//! A list like ngosang/trackerslist is a text file, one announce URL per line.
//! It is NOT a tracker: put as one, it answers its own text to every announce
//! (`unexpected byte 'h' at 0`). The action takes the list's URL, fetches it,
//! and adds what it contains.
//!
//! Fetched at most once a day per URL and kept in memory. A list that cannot
//! be fetched falls back to the last copy that could; with none, the action
//! fails out loud rather than adding nothing and reporting success.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a fetched list is used before being fetched again.
const TTL: Duration = Duration::from_secs(24 * 3600);
/// More than this is not a tracker list: ngosang's biggest is under 200.
const MAX_URLS: usize = 500;
/// URLs taken for one host. A tracker is listed under a few schemes and ports;
/// hundreds of URLs on one host would aim every torrent's announces at it.
const MAX_URLS_PER_HOST: usize = 8;
/// Nor is a body past this.
const MAX_BYTES: usize = 1 << 20;

// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
static CACHE: Mutex<Option<HashMap<String, (Instant, Vec<String>)>>> = Mutex::new(None);

/// Is this an announce URL a torrent can carry? `http(s)://` or `udp://`,
/// with a host.
pub fn is_announce_url(u: &str) -> bool {
    let l = u.trim().to_ascii_lowercase();
    let rest = ["http://", "https://", "udp://"]
        .iter()
        .find_map(|p| l.strip_prefix(p));
    matches!(rest, Some(r) if !r.is_empty() && !r.starts_with('/') && !r.starts_with(':'))
}

/// The host an announce URL names, lowercase, read the way the announcer reads
/// it: `udp://` hosts by `udp::split_url`, the rest as URLs. An address written
/// short or as one number (`127.1`, `2130706433`, `0x7f.1`) comes out as the
/// dotted address it names, since that is where a `udp://` announce would go.
/// `None` when it cannot be read.
fn host_of(u: &str) -> Option<String> {
    let host = if typhon_engine::tracker::udp::is_udp(u) {
        typhon_engine::tracker::udp::split_url(u)?.0
    } else {
        reqwest::Url::parse(u).ok()?.host_str()?.to_string()
    };
    let host = host.to_ascii_lowercase();
    // Only a plain host, whatever the announcer and this would each make of
    // anything else: spaces, a zone (`%1`), a user, escapes.
    if !is_plain_host(&host) {
        return None;
    }
    Some(match legacy_ipv4(host.trim_end_matches('.')) {
        Some(ip) => ip.to_string(),
        None => host,
    })
}

/// A host of letters, digits, `.` and `-`, or an IPv6 address (brackets
/// optional) of hex digits, `:` and `.` with no zone.
fn is_plain_host(h: &str) -> bool {
    let bare = h
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(h);
    if bare.is_empty() {
        return false;
    }
    if bare.contains(':') {
        return bare
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.');
    }
    bare.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

/// An IPv4 address as `inet_aton` reads it: one to four parts, each decimal,
/// octal (`0` first) or hex (`0x` first), the last one filling the bytes left.
fn legacy_ipv4(h: &str) -> Option<std::net::Ipv4Addr> {
    let parts: Vec<&str> = h.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut nums = Vec::with_capacity(parts.len());
    for p in &parts {
        let (digits, radix) = if let Some(x) = p.strip_prefix("0x").or_else(|| p.strip_prefix("0X"))
        {
            (x, 16)
        } else if p.len() > 1 && p.starts_with('0') {
            (&p[1..], 8)
        } else {
            (*p, 10)
        };
        if digits.is_empty() && radix == 16 {
            return None;
        }
        nums.push(u64::from_str_radix(digits, radix).ok()?);
    }
    let (last, init) = nums.split_last()?;
    if init.iter().any(|n| *n > 255) || *last >= 1u64 << (8 * (5 - nums.len())) {
        return None;
    }
    let mut v = *last;
    for (i, n) in init.iter().enumerate() {
        v |= n << (8 * (3 - i));
    }
    Some(std::net::Ipv4Addr::from(v as u32))
}

/// The announce URLs in a list's body: one per line, blank lines and `#`
/// comments skipped, anything that is not an announce URL dropped, each kept
/// once, in order, and no more than `MAX_URLS_PER_HOST` for one host.
pub fn parse(body: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut per_host: HashMap<String, usize> = HashMap::new();
    for line in body.lines() {
        let u = line.trim();
        if u.is_empty() || u.starts_with('#') || !is_announce_url(u) {
            continue;
        }
        if !out.iter().any(|x| x == u) {
            let n = per_host.entry(host_of(u).unwrap_or_default()).or_default();
            if *n < MAX_URLS_PER_HOST {
                *n += 1;
                out.push(u.to_string());
            }
        }
        if out.len() >= MAX_URLS {
            break;
        }
    }
    out
}

/// The list as last fetched, if it was, however old. For the convergence
/// check, which must not wait on the network.
pub fn cached(url: &str) -> Option<Vec<String>> {
    CACHE
        .lock()
        .ok()?
        .as_ref()?
        .get(url)
        .map(|(_, v)| v.clone())
}

/// The list, fetched when the cached copy is missing or older than a day.
pub fn get(url: &str) -> Result<Vec<String>, String> {
    if let Some((at, v)) = CACHE
        .lock()
        .ok()
        .and_then(|c| c.as_ref()?.get(url).cloned())
    {
        if at.elapsed() < TTL {
            return Ok(v);
        }
    }
    match fetch(url) {
        Ok(v) => {
            if let Ok(mut c) = CACHE.lock() {
                c.get_or_insert_with(HashMap::new)
                    .insert(url.to_string(), (Instant::now(), v.clone()));
            }
            Ok(v)
        }
        // Yesterday's list beats no list: the trackers in it did not stop
        // existing because GitHub did not answer.
        Err(e) => cached(url).ok_or(e),
    }
}

pub(crate) fn fetch(url: &str) -> Result<Vec<String>, String> {
    fetch_via(url, &[], typhon_engine::webseed::is_internal_ip)
}

/// `fetch` with `hosts` names resolved to fixed addresses instead of by DNS,
/// and `is_internal` deciding which addresses count as internal (the seam a
/// test uses to give a name a local address).
pub(crate) fn fetch_via(
    url: &str,
    hosts: &[(&str, std::net::IpAddr)],
    is_internal: fn(std::net::IpAddr) -> bool,
) -> Result<Vec<String>, String> {
    // The daemon's own way out (`[proxy]`, `[daemon] bind_interface`), not
    // the default route: the list host would otherwise see the home address
    // of a node whose engines all sit in a tunnel. The URL is the
    // operator's and may name an internal host; a list host out on the
    // internet may not send the fetch on to an internal address, however the
    // name is written (`egress::blocking_client_resolving`).
    let guard = std::sync::Arc::new(typhon_engine::webseed::StartGuard::for_url(url));
    let route = typhon_engine::egress::route_for(&typhon_engine::egress::route(), url);
    let client =
        typhon_engine::egress::blocking_client_resolving(&route, hosts, guard.clone(), is_internal)
            .map_err(|e| format!("tracker list {url}: {e}"))?;
    let mut urls = fetch_with(&client, url)?;
    // Nor may it name one as a tracker, which every torrent would then
    // announce to. A list on the operator's own network may.
    if !guard.began_internal() {
        // A URL whose host cannot be read the announcer's way is dropped too.
        urls.retain(|u| host_of(u).is_some_and(|h| !typhon_engine::webseed::is_internal_host(&h)));
        if urls.is_empty() {
            return Err(format!(
                "tracker list {url}: only internal addresses in it, which a public list may not add"
            ));
        }
    }
    Ok(urls)
}

fn fetch_with(client: &reqwest::blocking::Client, url: &str) -> Result<Vec<String>, String> {
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(20))
        .send()
        .map_err(|e| format!("tracker list {url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "tracker list {url}: HTTP {}",
            resp.status().as_u16()
        ));
    }
    // Refused on what it says it is, then on what actually arrives: never more
    // than one byte past the cap is held.
    let too_big = || format!("tracker list {url}: more than {MAX_BYTES} bytes, not a tracker list");
    if resp.content_length().is_some_and(|n| n > MAX_BYTES as u64) {
        return Err(too_big());
    }
    let mut body = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(resp, MAX_BYTES as u64 + 1),
        &mut body,
    )
    .map_err(|e| format!("tracker list {url}: {e}"))?;
    if body.len() > MAX_BYTES {
        return Err(too_big());
    }
    let urls = parse(&String::from_utf8_lossy(&body));
    if urls.is_empty() {
        return Err(format!("tracker list {url}: no announce URL in it"));
    }
    Ok(urls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// A server on `ip` answering every request with `reply`, noting it was asked.
    fn serve_raw(ip: &str, reply: String) -> (u16, Arc<AtomicBool>) {
        let l = std::net::TcpListener::bind((ip, 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let hit = Arc::new(AtomicBool::new(false));
        let seen = hit.clone();
        std::thread::spawn(move || {
            while let Ok((mut sock, _)) = l.accept() {
                seen.store(true, Ordering::SeqCst);
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let _ = sock.write_all(reply.as_bytes());
            }
        });
        (port, hit)
    }

    fn ok_reply(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn redirect_to(url: &str) -> String {
        format!("HTTP/1.1 302 Found\r\nLocation: {url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }

    const PUBLIC: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 1));
    const INNER: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 2));

    fn only_inner(ip: std::net::IpAddr) -> bool {
        ip == INNER
    }

    const LIST: &str = "udp://tracker.example:1337/announce\n";

    /// A list host out on the internet cannot send the fetch on to an
    /// internal address, written out or reached by a name.
    #[test]
    fn a_list_redirect_from_a_public_host_to_an_internal_one_is_not_followed() {
        let hosts = [("lists.example", PUBLIC), ("rebind.example", INNER)];
        for target in ["127.0.0.2", "rebind.example"] {
            let (inner, hit) = serve_raw("127.0.0.2", ok_reply(LIST));
            let (outer, _) = serve_raw(
                "127.0.0.1",
                redirect_to(&format!("http://{target}:{inner}/l")),
            );
            let r = fetch_via(
                &format!("http://lists.example:{outer}/best.txt"),
                &hosts,
                only_inner,
            );
            assert!(r.is_err(), "{target}: {r:?}");
            assert!(
                !hit.load(Ordering::SeqCst),
                "{target}: the internal address was asked"
            );
        }
    }

    /// A list on the operator's own network, and a public one that moves to
    /// another public host, are fetched as before.
    #[test]
    fn a_list_that_starts_internal_or_stays_public_is_fetched() {
        let hosts = [
            ("svc.example", INNER),
            ("lists.example", PUBLIC),
            ("mirror.example", PUBLIC),
        ];
        let (port, _) = serve_raw("127.0.0.2", ok_reply(LIST));
        let r = fetch_via(&format!("http://svc.example:{port}/l"), &hosts, only_inner);
        assert_eq!(r.unwrap(), vec!["udp://tracker.example:1337/announce"]);

        let (inner, _) = serve_raw("127.0.0.1", ok_reply(LIST));
        let (outer, _) = serve_raw(
            "127.0.0.1",
            redirect_to(&format!("http://mirror.example:{inner}/l")),
        );
        let r = fetch_via(
            &format!("http://lists.example:{outer}/l"),
            &hosts,
            only_inner,
        );
        assert_eq!(r.unwrap(), vec!["udp://tracker.example:1337/announce"]);
    }

    /// A list out on the internet cannot have torrents announce to this
    /// machine or its LAN; a list on the operator's network can.
    #[test]
    fn only_an_internal_list_may_name_internal_trackers() {
        let body = "http://127.0.0.1:8080/admin\nudp://10.0.0.5:80/announce\n\
                    http://[::1]/announce\nhttp://localhost/announce\n\
                    udp://tracker.example:1337/announce\n";
        let hosts = [("lists.example", PUBLIC), ("svc.example", INNER)];
        let (public, _) = serve_raw("127.0.0.1", ok_reply(body));
        let r = fetch_via(
            &format!("http://lists.example:{public}/l"),
            &hosts,
            only_inner,
        );
        assert_eq!(r.unwrap(), vec!["udp://tracker.example:1337/announce"]);
        let (inner, _) = serve_raw("127.0.0.2", ok_reply(body));
        let r = fetch_via(&format!("http://svc.example:{inner}/l"), &hosts, only_inner);
        assert_eq!(r.unwrap().len(), 5);
    }

    /// `udp://` hosts are read as the announcer reads them, so a short or
    /// numeric IPv4 form cannot get a private address through.
    #[test]
    fn an_internal_udp_host_is_found_in_any_form() {
        let hosts = [("lists.example", PUBLIC)];
        let body = [
            "udp://127.1:80/announce",
            "udp://2130706433:80/announce",
            "udp://0x7f.0.0.1:80/announce",
            "udp://0177.0.0.1:80/announce",
            "udp://10.5:80/announce",
            "udp://[::ffff:10.0.0.5]:80/announce",
            "udp://localhost:80/announce",
            "udp://:80/announce",
            // What the announcer trims or ignores.
            "udp:// 127.0.0.1:80/announce",
            "udp://127.0.0.1 :80/announce",
            "udp://[::1%1]:80/announce",
            "udp://127.0.0.1%20:80/announce",
            "udp://user@127.0.0.1:80/announce",
            "udp://tracker.example:1337/announce",
        ]
        .join("\n");
        let body = body.as_str();
        let (port, _) = serve_raw("127.0.0.1", ok_reply(body));
        let r = fetch_via(
            &format!("http://lists.example:{port}/l"),
            &hosts,
            only_inner,
        );
        assert_eq!(r.unwrap(), vec!["udp://tracker.example:1337/announce"]);
    }

    #[test]
    fn only_a_plain_host_is_kept() {
        for ok in [
            "tracker.example",
            "a-b.c1.example",
            "10.0.0.5",
            "::1",
            "[2001:db8::1]",
        ] {
            assert!(is_plain_host(ok), "{ok}");
        }
        for no in [
            "",
            " 127.0.0.1",
            "127.0.0.1 ",
            "::1%1",
            "[::1%25eth0]",
            "user@host",
            "a_b.example",
            "ex%61mple.com",
            "[]",
            "ex ample",
        ] {
            assert!(!is_plain_host(no), "{no:?}");
        }
        assert_eq!(host_of("udp:// 127.0.0.1:80/announce"), None);
        assert_eq!(host_of("udp://[::1%1]:80/announce"), None);
        assert_eq!(
            host_of("udp://Tracker.Example:80/a").as_deref(),
            Some("tracker.example")
        );
    }

    #[test]
    fn a_legacy_ipv4_form_is_read_as_the_resolver_reads_it() {
        for (h, ip) in [
            ("127.1", "127.0.0.1"),
            ("2130706433", "127.0.0.1"),
            ("0x7f.1", "127.0.0.1"),
            ("0177.0.0.1", "127.0.0.1"),
            ("10.0.0.5", "10.0.0.5"),
            ("8.8.8.8", "8.8.8.8"),
        ] {
            assert_eq!(legacy_ipv4(h).unwrap().to_string(), ip, "{h}");
        }
        for h in [
            "tracker.example",
            "1.2.3.4.5",
            "256.1.1.1",
            "1.2.3.",
            "0x",
            "08.1",
            "",
        ] {
            assert_eq!(legacy_ipv4(h), None, "{h}");
        }
    }

    #[test]
    fn one_host_cannot_fill_a_list() {
        let mut body: String = (0..600)
            .map(|i| format!("http://Victim.example/announce?{i}\n"))
            .collect();
        body.push_str("udp://tracker.example:1337/announce\n");
        let urls = parse(&body);
        assert_eq!(urls.len(), MAX_URLS_PER_HOST + 1);
        assert_eq!(urls.last().unwrap(), "udp://tracker.example:1337/announce");
    }

    #[test]
    fn a_list_is_read_one_announce_url_per_line() {
        let body = "udp://tracker.opentrackr.org:1337/announce\n\n# comment\nhttp://t.example/announce\nnot a url\nudp://tracker.opentrackr.org:1337/announce\nftp://x/y\n";
        assert_eq!(
            parse(body),
            vec![
                "udp://tracker.opentrackr.org:1337/announce",
                "http://t.example/announce"
            ]
        );
    }

    #[test]
    fn only_tracker_schemes_with_a_host_count() {
        assert!(is_announce_url("udp://t.example:80/announce"));
        assert!(is_announce_url("HTTPS://t.example/announce"));
        assert!(!is_announce_url("http://"));
        assert!(!is_announce_url("magnet:?xt=urn:btih:00"));
        assert!(!is_announce_url("wss://t.example"));
    }
}

#[cfg(test)]
mod body_cap_tests {
    use super::*;
    use std::io::{Read, Write};

    /// A server that never stops sending is cut off at the cap, not read until
    /// the timeout or until memory runs out.
    #[test]
    fn an_endless_list_is_cut_off_at_the_cap() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/list", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut sock, _) = l.accept().unwrap();
            let _ = sock.read(&mut [0u8; 1024]);
            let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
            while sock.write_all(&[b'x'; 65536]).is_ok() {}
        });
        let began = Instant::now();
        let e = fetch(&url).expect_err("refused");
        assert!(e.contains("not a tracker list"), "{e}");
        assert!(began.elapsed() < Duration::from_secs(10));
    }
}
