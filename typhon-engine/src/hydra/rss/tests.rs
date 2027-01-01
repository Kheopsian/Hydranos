//! RSS end to end: a fake HTTP server on 127.0.0.1, the real add path.

use super::*;
use crate::api::testing::*;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const KEY: &str = "0123456789abcdef0123456789abcdef";

/// An HTTP server that answers what it is told per path and records every
/// request (path with its query, and the User-Agent).
// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
struct Fake {
    port: u16,
    routes: Arc<Mutex<HashMap<String, (u16, Vec<u8>)>>>,
    hits: Arc<Mutex<Vec<(String, String)>>>,
}

impl Fake {
    // A one-off shape; naming it would add an alias that nothing else uses.
    #[allow(clippy::type_complexity)]
    async fn start() -> Fake {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let routes: Arc<Mutex<HashMap<String, (u16, Vec<u8>)>>> = Default::default();
        let hits: Arc<Mutex<Vec<(String, String)>>> = Default::default();
        let (r, h) = (routes.clone(), hits.clone());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let (r, h) = (r.clone(), h.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match s.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&buf).to_string();
                    let target = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let ua = head
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("user-agent:"))
                        .map(|l| l[11..].trim().to_string())
                        .unwrap_or_default();
                    h.lock().unwrap().push((target.clone(), ua));
                    let path = target.split('?').next().unwrap_or("/").to_string();
                    let (code, body) = r
                        .lock()
                        .unwrap()
                        .get(&path)
                        .cloned()
                        .unwrap_or((404, b"nope".to_vec()));
                    let head = format!(
                        "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&body).await;
                });
            }
        });
        Fake { port, routes, hits }
    }

    fn serve(&self, path: &str, code: u16, body: impl Into<Vec<u8>>) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_string(), (code, body.into()));
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn hits(&self, path: &str) -> usize {
        self.hits
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t.split('?').next() == Some(path))
            .count()
    }
}

fn torrent_bytes(name: &str) -> Vec<u8> {
    let info = format!(
        "d6:lengthi16384e4:name{}:{name}12:piece lengthi16384e6:pieces20:{}e",
        name.len(),
        "N".repeat(20)
    );
    let announce = "https://tracker.example/announce";
    format!("d8:announce{}:{announce}4:info{info}e", announce.len()).into_bytes()
}

/// An RSS 2.0 document: (guid, title, link) per item, the link as a torrent
/// enclosure.
fn feed_xml(items: &[(&str, &str, &str)]) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>Fake tracker</title>",
    );
    for (guid, title, link) in items {
        let link = link.replace('&', "&amp;");
        s.push_str(&format!(
            "<item><title>{title}</title><guid>{guid}</guid>\
             <enclosure url=\"{link}\" type=\"application/x-bittorrent\" length=\"16384\"/></item>"
        ));
    }
    s.push_str("</channel></rss>");
    s
}

fn st(tag: &str, extra: &str) -> TestState {
    let s = state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n{extra}"));
    let lib = s.dir.join("lib").display().to_string();
    put_category(&s.state, "books", "hoard", &lib);
    s
}

fn count(s: &TestState, engine: &str) -> usize {
    s.engines
        .get(engine)
        .map(|e| e.manager.count())
        .unwrap_or(0)
}

/// A rule's article is added by the API's add: the category picks the engine
/// (hoard here, where an add without one goes to race), and the activity
/// trail says so. Taken once, it is never taken again -- not by a second
/// pass, not when the feed republishes the same link under a new guid.
#[tokio::test]
async fn a_rule_adds_through_the_api_path_and_never_twice() {
    let s = st("rss-add", "");
    let fake = Fake::start().await;
    let t1 = fake.url("/dl/1.torrent?passkey=SECRET");
    fake.serve("/dl/1.torrent", 200, torrent_bytes("book1.epub"));
    fake.serve("/dl/2.torrent", 200, torrent_bytes("other.mkv"));
    fake.serve(
        "/rss",
        200,
        feed_xml(&[
            ("g1", "Some.Book.EPUB", &t1),
            ("g2", "Some.Film.1080p", &fake.url("/dl/2.torrent")),
        ]),
    );
    let feed_url = fake.url("/rss?passkey=SECRET");
    let f = add_feed(&s, &feed_url, "Trackers\\Books", None).unwrap();
    assert_eq!(
        folders(&s),
        vec!["Trackers"],
        "the folder of the path is created"
    );
    put_rule(&s, "books", &json!({"mustContain": "book epub", "affectedFeeds": [feed_url], "assignedCategory": "books"})).unwrap();

    let row = refresh_feed(&s, f.id).await.unwrap();
    assert_eq!(row.last_error, "");
    assert_eq!(row.title, "Fake tracker");
    assert_eq!(count(&s, "hoard"), 1, "added, and to the category's engine");
    assert_eq!(count(&s, "race"), 0);
    assert_eq!(
        fake.hits("/dl/2.torrent"),
        0,
        "what no rule wants is not fetched"
    );
    let ua = fake.hits.lock().unwrap()[0].1.clone();
    assert!(ua.starts_with("Hydranos/"), "the client's User-Agent: {ua}");

    let (arts, taken, act) = {
        let store = s.store.lock().unwrap();
        (
            store.rss_articles(f.id).unwrap(),
            store.rss_taken(&["g1"]).unwrap(),
            store.workflow_activity(10).unwrap(),
        )
    };
    assert!(
        arts.iter().find(|a| a.guid == "g1").unwrap().is_read,
        "a taken article is read"
    );
    assert!(!arts.iter().find(|a| a.guid == "g2").unwrap().is_read);
    let taken = taken.expect("recorded as taken");
    assert_eq!(
        (taken.rule.as_str(), taken.outcome.as_str()),
        ("books", "added")
    );
    assert_eq!(act.len(), 1);
    assert_eq!(
        (act[0].workflow_name.as_str(), act[0].outcome.as_str()),
        ("RSS: books", "applied")
    );
    assert_eq!(act[0].info_hash, taken.info_hash);
    let rule = load_rules(&s)
        .into_iter()
        .find(|r| r.name == "books")
        .unwrap();
    assert!(rule.last_match > 0, "lastMatch is kept");

    // The same link under another guid: recognised by the link.
    fake.serve(
        "/rss",
        200,
        feed_xml(&[("g1-again", "Some.Book.EPUB (repost)", &t1)]),
    );
    refresh_feed(&s, f.id).await.unwrap();
    assert_eq!(run_rules(&s, None).await, 0);
    assert_eq!(fake.hits("/dl/1.torrent"), 1, "fetched once, ever");
    assert_eq!(count(&s, "hoard"), 1);
}

/// A feed whose `.torrent` never comes holds up neither the worker's turn nor
/// another feed's articles.
#[tokio::test]
async fn a_hanging_download_does_not_hold_up_the_other_feeds() {
    let s = st("rss-hang", "");
    // Accepts, and never answers.
    let stuck = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stuck_url = format!("http://{}/a.torrent", stuck.local_addr().unwrap());
    let fake = Fake::start().await;
    fake.serve("/slow", 200, feed_xml(&[("a", "Book A EPUB", &stuck_url)]));
    fake.serve("/b.torrent", 200, torrent_bytes("b.epub"));
    fake.serve(
        "/rss",
        200,
        feed_xml(&[("b", "Book B EPUB", &fake.url("/b.torrent"))]),
    );
    add_feed(&s, &fake.url("/slow"), "Slow", None).unwrap();
    put_rule(&s, "books", &json!({"mustContain": "epub", "affectedFeeds": [fake.url("/slow"), fake.url("/rss")], "assignedCategory": "books"})).unwrap();
    let within = std::time::Duration::from_secs(10);
    tokio::time::timeout(within, tick(&s))
        .await
        .expect("the turn waited for the download");
    let _held = tokio::time::timeout(within, stuck.accept())
        .await
        .expect("the slow feed's article is being fetched")
        .unwrap();
    let f = add_feed(&s, &fake.url("/rss"), "Quick", None).unwrap();
    tokio::time::timeout(within, refresh_feed(&s, f.id))
        .await
        .expect("the other feed waited for the slow one")
        .unwrap();
    // The pass `put_rule` asked for may be the one adding it.
    tokio::time::timeout(within, async {
        while count(&s, "hoard") < 1 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the other feed's article is added");
}

/// `ignoreDays`: of two matching articles of the same day, one is taken.
#[tokio::test]
async fn ignore_days_lets_one_article_of_the_period_through() {
    let s = st("rss-ignore", "");
    let fake = Fake::start().await;
    fake.serve("/a.torrent", 200, torrent_bytes("a.epub"));
    fake.serve("/b.torrent", 200, torrent_bytes("b.epub"));
    fake.serve(
        "/rss",
        200,
        feed_xml(&[
            ("a", "Book A EPUB", &fake.url("/a.torrent")),
            ("b", "Book B EPUB", &fake.url("/b.torrent")),
        ]),
    );
    let f = add_feed(&s, &fake.url("/rss"), "", None).unwrap();
    assert_eq!(
        f.path,
        "127.0.0.1:".to_string() + &fake.port.to_string(),
        "named after the host, not the URL"
    );
    put_rule(&s, "once", &json!({"mustContain": "epub", "affectedFeeds": [fake.url("/rss")], "assignedCategory": "books", "ignoreDays": 1}))
        .unwrap();
    refresh_feed(&s, f.id).await.unwrap();
    assert_eq!(count(&s, "hoard"), 1);
    assert_eq!(fake.hits("/a.torrent") + fake.hits("/b.torrent"), 1);
    // Still one on the next pass: the other is dated inside the period.
    assert_eq!(run_rules(&s, None).await, 0);
}

/// A magnet goes through the magnet queue, to the category's engine.
#[tokio::test]
async fn a_magnet_article_goes_through_the_magnet_queue() {
    let s = st("rss-magnet", "");
    let fake = Fake::start().await;
    let hash = "c9e15763f722f23e98a29decdfae341b98d53056";
    let magnet =
        format!("magnet:?xt=urn:btih:{hash}&dn=Book&tr=https://t.example/announce?passkey=SECRET");
    fake.serve("/rss", 200, feed_xml(&[("m", "Book EPUB", &magnet)]));
    let f = add_feed(&s, &fake.url("/rss"), "M", None).unwrap();
    put_rule(&s, "m", &json!({"mustContain": "book", "affectedFeeds": [fake.url("/rss")], "assignedCategory": "books"})).unwrap();
    refresh_feed(&s, f.id).await.unwrap();
    let rows = s.store.lock().unwrap().magnets().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (
            rows[0].info_hash.as_str(),
            rows[0].engine.as_str(),
            rows[0].category.as_str()
        ),
        (hash, "hoard", "books")
    );
}

/// An add the add path refuses (no save path: a category nobody defined)
/// is recorded with the reason, and not tried again.
#[tokio::test]
async fn a_refused_add_says_why_and_is_not_retried() {
    let s = st("rss-refused", "");
    let fake = Fake::start().await;
    fake.serve("/x.torrent", 200, torrent_bytes("x.epub"));
    fake.serve(
        "/rss",
        200,
        feed_xml(&[("x", "X EPUB", &fake.url("/x.torrent"))]),
    );
    let f = add_feed(&s, &fake.url("/rss"), "R", None).unwrap();
    put_rule(&s, "nowhere", &json!({"mustContain": "epub", "affectedFeeds": [fake.url("/rss")], "assignedCategory": "unknown"})).unwrap();
    refresh_feed(&s, f.id).await.unwrap();
    assert_eq!(count(&s, "race") + count(&s, "hoard"), 0);
    let act = s.store.lock().unwrap().workflow_activity(10).unwrap();
    assert_eq!(act[0].outcome, "failed");
    assert!(act[0].detail.contains("no save path"), "{}", act[0].detail);
    let t = s.store.lock().unwrap().rss_taken(&["x"]).unwrap().unwrap();
    assert!(t.outcome.starts_with("refused: "), "{}", t.outcome);
    assert_eq!(run_rules(&s, None).await, 0);
    assert_eq!(fake.hits("/x.torrent"), 1);
}

/// With the kill switch keeping the engine off the network (WireGuard mode,
/// no engine assigned a tunnel), nothing is fetched and the feed says why.
#[tokio::test]
async fn a_closed_way_out_fetches_nothing_and_says_why() {
    let s = st("rss-killswitch", "\n[network]\nmode = \"wireguard\"\n");
    let fake = Fake::start().await;
    fake.serve("/rss", 200, feed_xml(&[]));
    let f = add_feed(&s, &fake.url("/rss"), "K", None).unwrap();
    let row = refresh_feed(&s, f.id).await.unwrap();
    assert!(
        row.last_error.starts_with("not fetched"),
        "{}",
        row.last_error
    );
    assert!(
        row.last_error.contains("race"),
        "names the engine: {}",
        row.last_error
    );
    assert_eq!(fake.hits("/rss"), 0, "not a single request");
}

/// The feed leaves by the engine's announce proxy, the route its announces
/// take: with that proxy dead, the tracker is not contacted directly.
#[tokio::test]
async fn the_feed_leaves_by_the_engines_announce_proxy() {
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = dead.local_addr().unwrap().port();
    drop(dead);
    let s = st(
        "rss-proxy",
        &format!("\n[race]\nannounce_proxy = \"socks5h://127.0.0.1:{port}\"\n"),
    );
    let (route, via) = Exits::new(&s).of(&s, "race").unwrap();
    assert_eq!(route.proxy, format!("socks5h://127.0.0.1:{port}"));
    assert!(via.contains("announce proxy of engine race"), "{via}");
    let fake = Fake::start().await;
    fake.serve("/rss", 200, feed_xml(&[]));
    let f = add_feed(&s, &fake.url("/rss"), "P", None).unwrap();
    let row = refresh_feed(&s, f.id).await.unwrap();
    assert!(!row.last_error.is_empty(), "the dead proxy fails the fetch");
    assert_eq!(fake.hits("/rss"), 0, "never sent around the proxy");
}

/// The passkey is in no error, no feed state, no activity line.
#[tokio::test]
async fn the_passkey_never_shows_in_errors() {
    assert_eq!(
        mask_url("https://user:pw@t.example/rss/0123456789abcdef0123456789abcdef/feed.xml?passkey=SECRET&cat=1"),
        "https://t.example/rss/***/feed.xml?***"
    );
    assert_eq!(mask_url("https://t.example/rss"), "https://t.example/rss");
    assert_eq!(
        mask_url("magnet:?xt=urn:btih:abc&tr=https://t.example/a?passkey=SECRET"),
        "magnet:?xt=urn:btih:abc&***"
    );

    let s = st("rss-mask", "");
    let fake = Fake::start().await;
    let gone = fake.url("/gone?passkey=SECRET");
    let f = add_feed(&s, &gone, "Gone", None).unwrap();
    let row = refresh_feed(&s, f.id).await.unwrap();
    assert!(row.last_error.contains("404"), "{}", row.last_error);
    assert!(
        !row.last_error.contains("SECRET") && row.last_error.contains("/gone?***"),
        "{}",
        row.last_error
    );

    fake.serve(
        "/rss",
        200,
        feed_xml(&[("t", "T EPUB", &fake.url("/missing.torrent?passkey=SECRET"))]),
    );
    let f = add_feed(&s, &fake.url("/rss?passkey=SECRET"), "Ok", None).unwrap();
    put_rule(&s, "t", &json!({"mustContain": "epub", "affectedFeeds": [fake.url("/rss?passkey=SECRET")], "assignedCategory": "books"})).unwrap();
    refresh_feed(&s, f.id).await.unwrap();
    let act = s.store.lock().unwrap().workflow_activity(10).unwrap();
    assert_eq!(act[0].outcome, "failed");
    assert!(!act[0].detail.contains("SECRET"), "{}", act[0].detail);
    assert!(
        act[0].detail.contains("tried again"),
        "a network failure is transient: {}",
        act[0].detail
    );
    assert!(
        s.store.lock().unwrap().rss_taken(&["t"]).unwrap().is_none(),
        "not taken"
    );
    // The next refresh tries it again, nothing new in the feed.
    fake.serve("/missing.torrent", 200, torrent_bytes("t.epub"));
    refresh_feed(&s, f.id).await.unwrap();
    assert_eq!(count(&s, "hoard"), 1, "added at the next pass");
}

/// A response bigger than the cap is refused while it streams.
#[tokio::test]
async fn a_feed_over_the_size_cap_is_refused() {
    let fake = Fake::start().await;
    fake.serve("/big", 200, vec![b'x'; 2048]);
    let e = fetch(&Route::default(), &fake.url("/big"), 1024)
        .await
        .unwrap_err();
    assert!(e.contains("larger than 1024"), "{e}");
    assert_eq!(
        fetch(&Route::default(), &fake.url("/big"), 4096)
            .await
            .unwrap()
            .len(),
        2048
    );
}

/// A server on `ip` that answers every request with `reply`, noting it was asked.
async fn serve_raw(ip: &str, reply: Vec<u8>) -> (u16, Arc<std::sync::atomic::AtomicBool>) {
    let l = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    let hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = hit.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = l.accept().await {
            seen.store(true, std::sync::atomic::Ordering::SeqCst);
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match sock.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            let _ = sock.write_all(&reply).await;
            let _ = sock.shutdown().await;
        }
    });
    (port, hit)
}

fn ok_reply(body: &[u8]) -> Vec<u8> {
    let mut r = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    r.extend_from_slice(body);
    r
}

fn redirect_to(url: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 302 Found\r\nLocation: {url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .into_bytes()
}

/// `PUBLIC` (127.0.0.1) plays an address a test can connect to and the guard
/// treats as public; `INNER` (127.0.0.2) is the internal one.
const PUBLIC: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 1));
const INNER: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 2));

fn only_inner(ip: std::net::IpAddr) -> bool {
    ip == INNER
}

/// A feed on a public host cannot send the fetch on to an internal address,
/// written out or reached by a name.
#[tokio::test]
async fn a_feed_redirect_from_a_public_host_to_an_internal_one_is_not_followed() {
    let hosts = [("public.example", PUBLIC), ("rebind.example", INNER)];
    for target in ["127.0.0.2", "rebind.example"] {
        let (inner, hit) = serve_raw("127.0.0.2", ok_reply(b"<rss/>")).await;
        let (outer, _) = serve_raw(
            "127.0.0.1",
            redirect_to(&format!("http://{target}:{inner}/f")),
        )
        .await;
        let url = format!("http://public.example:{outer}/feed");
        let r = fetch_via(&Route::default(), &url, 1024, &hosts, only_inner).await;
        assert!(r.is_err(), "{target}: {r:?}");
        assert!(
            !hit.load(std::sync::atomic::Ordering::SeqCst),
            "{target}: the internal address was asked"
        );
    }
}

/// Feeds the operator points at an internal host (a Prowlarr by its Docker
/// name) work as before, redirects included; a public one may redirect to a
/// public one.
#[tokio::test]
async fn a_feed_that_starts_internal_or_stays_public_is_fetched() {
    let hosts = [
        ("svc.example", INNER),
        ("public.example", PUBLIC),
        ("mirror.example", PUBLIC),
    ];
    let (port, _) = serve_raw("127.0.0.2", ok_reply(b"<rss/>")).await;
    let r = fetch_via(
        &Route::default(),
        &format!("http://svc.example:{port}/feed"),
        1024,
        &hosts,
        only_inner,
    )
    .await;
    assert_eq!(r.unwrap(), b"<rss/>");

    let (inner, _) = serve_raw("127.0.0.2", ok_reply(b"<rss/>")).await;
    let (outer, _) = serve_raw(
        "127.0.0.2",
        redirect_to(&format!("http://127.0.0.2:{inner}/f")),
    )
    .await;
    let r = fetch_via(
        &Route::default(),
        &format!("http://svc.example:{outer}/feed"),
        1024,
        &hosts,
        only_inner,
    )
    .await;
    assert_eq!(r.unwrap(), b"<rss/>", "internal start, internal redirect");

    let (inner, _) = serve_raw("127.0.0.1", ok_reply(b"<rss/>")).await;
    let (outer, _) = serve_raw(
        "127.0.0.1",
        redirect_to(&format!("http://mirror.example:{inner}/f")),
    )
    .await;
    let r = fetch_via(
        &Route::default(),
        &format!("http://public.example:{outer}/feed"),
        1024,
        &hosts,
        only_inner,
    )
    .await;
    assert_eq!(r.unwrap(), b"<rss/>", "public start, public redirect");
}

// ---------------------------------------------------------------------------
// The qBittorrent shim, through the router
// ---------------------------------------------------------------------------

async fn call(s: &TestState, method: &str, uri: &str, form: &str) -> (StatusCode, String) {
    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("X-Api-Key", KEY)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from(form.to_string()))
        .unwrap();
    let resp = crate::api::router(s.state.clone())
        .oneshot(req)
        .await
        .unwrap();
    let code = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (code, String::from_utf8_lossy(&body).to_string())
}

fn enc(v: &str) -> String {
    v.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

#[tokio::test]
async fn the_shim_routes_answer_like_qbittorrent() {
    let s = st("rss-shim", "");
    let fake = Fake::start().await;
    fake.serve(
        "/rss",
        200,
        feed_xml(&[
            ("e1", "Show.S01E01.1080p", &fake.url("/1.torrent")),
            ("e2", "Show.S01E02.720p", &fake.url("/2.torrent")),
        ]),
    );
    let url = fake.url("/rss");

    assert_eq!(
        call(&s, "POST", "/api/v2/rss/addFolder", "path=TV").await.0,
        StatusCode::OK
    );
    assert_eq!(
        call(&s, "POST", "/api/v2/rss/addFolder", "path=TV").await.0,
        StatusCode::CONFLICT
    );
    let (code, _) = call(
        &s,
        "POST",
        "/api/v2/rss/addFeed",
        &format!("url={}&path={}", enc(&url), enc("TV\\Fake")),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let (code, msg) = call(
        &s,
        "POST",
        "/api/v2/rss/addFeed",
        &format!("url={}&path=Again", enc(&url)),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{msg}");
    assert_eq!(
        call(&s, "POST", "/api/v2/rss/addFeed", "path=x").await.0,
        StatusCode::BAD_REQUEST,
        "url missing"
    );
    let id = feeds(&s)[0].id;
    refresh_feed(&s, id).await.unwrap();

    // items: nested by folder; withData adds the articles.
    let (code, body) = call(&s, "GET", "/api/v2/rss/items", "").await;
    assert_eq!(code, StatusCode::OK);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["TV"]["Fake"]["url"], url.as_str());
    assert!(v["TV"]["Fake"]["uid"].as_str().unwrap().starts_with('{'));
    assert!(v["TV"]["Fake"].get("articles").is_none());
    let (_, body) = call(&s, "POST", "/api/v2/rss/items", "withData=true").await;
    let v: Value = serde_json::from_str(&body).unwrap();
    let feed = &v["TV"]["Fake"];
    assert_eq!(feed["title"], "Fake tracker");
    assert_eq!(feed["hasError"], false);
    assert_eq!(feed["isLoading"], false);
    let arts = feed["articles"].as_array().unwrap();
    assert_eq!(arts.len(), 2);
    assert_eq!(
        arts[0]["torrentURL"].as_str().unwrap(),
        fake.url(if arts[0]["id"] == "e1" {
            "/1.torrent"
        } else {
            "/2.torrent"
        })
    );
    assert_eq!(arts[0]["isRead"], false);
    assert!(
        arts[0]["date"].as_str().unwrap().ends_with("+0000"),
        "RFC 2822"
    );

    // setRule / rules / matchingArticles, with qBittorrent's document.
    let def = json!({"enabled": false, "mustContain": "show 1080p", "affectedFeeds": [url], "assignedCategory": "books", "episodeFilter": "1x1-5;"});
    let (code, msg) = call(
        &s,
        "POST",
        "/api/v2/rss/setRule",
        &format!("ruleName=hd&ruleDef={}", enc(&def.to_string())),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{msg}");
    assert_eq!(
        call(
            &s,
            "POST",
            "/api/v2/rss/setRule",
            "ruleName=bad&ruleDef=%7Bnope"
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (_, body) = call(&s, "GET", "/api/v2/rss/rules", "").await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["hd"]["mustContain"], "show 1080p");
    assert_eq!(v["hd"]["assignedCategory"], "books");
    assert_eq!(v["hd"]["torrentParams"]["category"], "books");
    assert_eq!(v["hd"]["affectedFeeds"][0], url.as_str());
    let (_, body) = call(&s, "GET", "/api/v2/rss/matchingArticles?ruleName=hd", "").await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"Fake": ["Show.S01E01.1080p"]})
    );
    assert_eq!(
        count(&s, "hoard") + count(&s, "race"),
        0,
        "matching adds nothing (and the rule is disabled)"
    );
    assert_eq!(fake.hits("/1.torrent"), 0);

    assert_eq!(
        call(
            &s,
            "POST",
            "/api/v2/rss/renameRule",
            "ruleName=hd&newRuleName=HD"
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &s,
            "POST",
            "/api/v2/rss/renameRule",
            "ruleName=hd&newRuleName=x"
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert!(load_rules(&s).iter().any(|r| r.name == "HD"));

    // markAsRead, one article then the whole folder.
    assert_eq!(
        call(
            &s,
            "POST",
            "/api/v2/rss/markAsRead",
            &format!("itemPath={}&articleId=e1", enc("TV\\Fake"))
        )
        .await
        .0,
        StatusCode::OK
    );
    let unread = |s: &TestState| {
        s.store
            .lock()
            .unwrap()
            .rss_articles(id)
            .unwrap()
            .iter()
            .filter(|a| !a.is_read)
            .count()
    };
    assert_eq!(unread(&s), 1);
    assert_eq!(
        call(&s, "POST", "/api/v2/rss/markAsRead", "itemPath=TV")
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(unread(&s), 0);

    // moveItem renames; a folder carries its feeds; refreshItem takes a folder.
    assert_eq!(
        call(
            &s,
            "POST",
            "/api/v2/rss/moveItem",
            &format!("itemPath={}&destPath=Fake", enc("TV\\Fake"))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(feeds(&s)[0].path, "Fake");
    assert_eq!(
        call(
            &s,
            "POST",
            "/api/v2/rss/moveItem",
            "itemPath=Fake&destPath=TV%5CShows"
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &s,
            "POST",
            "/api/v2/rss/moveItem",
            "itemPath=TV&destPath=Series"
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(feeds(&s)[0].path, "Series\\Shows");
    assert_eq!(
        call(
            &s,
            "POST",
            "/api/v2/rss/moveItem",
            "itemPath=nope&destPath=x"
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(&s, "POST", "/api/v2/rss/refreshItem", "itemPath=Series")
            .await
            .0,
        StatusCode::OK
    );

    // The write routes are POST, as in qBittorrent.
    assert_eq!(
        call(&s, "GET", "/api/v2/rss/removeRule?ruleName=HD", "")
            .await
            .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        call(&s, "POST", "/api/v2/rss/removeRule", "ruleName=HD")
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&s, "POST", "/api/v2/rss/removeRule", "ruleName=HD")
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(&s, "POST", "/api/v2/rss/removeItem", "path=Series")
            .await
            .0,
        StatusCode::OK
    );
    assert!(feeds(&s).is_empty() && folders(&s).is_empty());

    // No key, no answer: the shim's own refusal, qBittorrent's 403.
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/v2/rss/items")
        .body(axum::body::Body::empty())
        .unwrap();
    use tower::ServiceExt;
    assert_eq!(
        crate::api::router(s.state.clone())
            .oneshot(req)
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
}

/// The native routes the RSS tab uses: a feed, its articles, a preview of
/// a draft rule (nothing added), and a download by hand.
#[tokio::test]
async fn the_native_routes_preview_and_download() {
    let s = st("rss-native", "");
    let fake = Fake::start().await;
    fake.serve("/1.torrent", 200, torrent_bytes("one.epub"));
    fake.serve(
        "/rss",
        200,
        feed_xml(&[
            ("1", "One EPUB", &fake.url("/1.torrent")),
            ("2", "Two PDF", &fake.url("/2.torrent")),
        ]),
    );
    let url = fake.url("/rss");
    let (code, body) = call(
        &s,
        "POST",
        "/api/rss/feeds",
        &json!({"url": url, "name": "Books", "refresh_secs": 10}).to_string(),
    )
    .await;
    assert_eq!(code, StatusCode::CREATED, "{body}");
    let feed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        feed["refresh_secs"], MIN_REFRESH_SECS,
        "five minutes at least"
    );
    let id = feed["id"].as_i64().unwrap();
    let (code, body) = call(&s, "POST", &format!("/api/rss/feeds/{id}/refresh"), "").await;
    assert_eq!(code, StatusCode::OK);
    let feed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (feed["articles"].as_i64(), feed["unread"].as_i64()),
        (Some(2), Some(2))
    );
    assert_eq!(
        feed["engine"], "race",
        "no rule: fetched by the way out of a plain add"
    );

    let draft = json!({"mustContain": "epub", "affectedFeeds": [url], "assignedCategory": "books"});
    let (code, body) = call(&s, "POST", "/api/rss/preview", &draft.to_string()).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (v["count"].as_i64(), v["would_add"].as_i64()),
        (Some(1), Some(1))
    );
    assert_eq!(v["feeds"][0]["articles"][0]["title"], "One EPUB");
    assert_eq!(count(&s, "hoard"), 0, "a preview adds nothing");

    let (code, body) = call(
        &s,
        "POST",
        &format!("/api/rss/feeds/{id}/download"),
        &json!({"guid": "1", "category": "books"}).to_string(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(count(&s, "hoard"), 1);
    let (_, body) = call(&s, "GET", &format!("/api/rss/feeds/{id}/articles"), "").await;
    let arts: Value = serde_json::from_str(&body).unwrap();
    let one = arts
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["guid"] == "1")
        .unwrap();
    assert_eq!(one["taken"]["rule"], "(manual)");
    assert_eq!(one["read"], true);
    let (code, _) = call(
        &s,
        "POST",
        &format!("/api/rss/feeds/{id}/download"),
        &json!({"guid": "2", "category": "books"}).to_string(),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::BAD_GATEWAY,
        "a .torrent that is not there is a network failure"
    );

    let (code, _) = call(&s, "PUT", "/api/rss/rules/epub", &draft.to_string()).await;
    assert_eq!(code, StatusCode::OK);
    let (_, body) = call(&s, "GET", "/api/rss/rules/epub/matching", "").await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (v["count"].as_i64(), v["would_add"].as_i64()),
        (Some(1), Some(0)),
        "taken by hand already"
    );
    assert_eq!(
        call(
            &s,
            "PATCH",
            &format!("/api/rss/feeds/{id}"),
            &json!({"name": "Lib\\Books"}).to_string()
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(feeds(&s)[0].path, "Lib\\Books");
    assert_eq!(
        call(&s, "DELETE", &format!("/api/rss/feeds/{id}"), "")
            .await
            .0,
        StatusCode::OK
    );
    assert!(feeds(&s).is_empty());
}

/// `[rss] enabled = false`: the worker does nothing at all.
#[tokio::test]
async fn the_worker_does_nothing_when_disabled() {
    let s = st("rss-off", "\n[rss]\nenabled = false\n");
    assert!(!settings(&s.cfg()).enabled);
    let fake = Fake::start().await;
    fake.serve("/rss", 200, feed_xml(&[]));
    add_feed(&s, &fake.url("/rss"), "Off", None).unwrap();
    tick(&s).await;
    assert_eq!(fake.hits("/rss"), 0);
    // Nor by hand: a refresh and a Download are refused, and say why.
    let id = feeds(&s)[0].id;
    assert!(matches!(
        refresh_feed(&s, id).await,
        Err(Refusal::Conflict(_))
    ));
    assert_eq!(
        fake.hits("/rss"),
        0,
        "a manual refresh fetched while disabled"
    );
    let (code, body) = call(
        &s,
        "POST",
        &format!("/api/rss/feeds/{id}/download"),
        &json!({"guid": "g1"}).to_string(),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("disabled"), "{body}");
    let on = st("rss-on", "\n[rss]\nrefresh_minutes = 1\n");
    assert_eq!(
        settings(&on.cfg()).refresh_secs,
        MIN_REFRESH_SECS,
        "never under five minutes"
    );
    let f2 = Fake::start().await;
    f2.serve("/rss", 200, feed_xml(&[]));
    add_feed(&on, &f2.url("/rss"), "On", None).unwrap();
    tick(&on).await;
    assert_eq!(f2.hits("/rss"), 1, "a new feed is due at once");
    tick(&on).await;
    assert_eq!(f2.hits("/rss"), 1, "and not again before its interval");
}

/// The RSS tab's form sends no `torrentParams`: a save from it kept the rule
/// but emptied its tags.
#[tokio::test]
async fn a_rule_saved_without_tags_keeps_them() {
    let s = st("rss-tags-kept", "");
    let feed = "http://127.0.0.1:9/rss";
    put_rule(
        &s,
        "t",
        &json!({"affectedFeeds": [feed], "torrentParams": {"tags": ["a", "b"]}}),
    )
    .unwrap();
    put_rule(
        &s,
        "t",
        &json!({"affectedFeeds": [feed], "mustContain": "x"}),
    )
    .unwrap();
    let r = load_rules(&s).into_iter().find(|r| r.name == "t").unwrap();
    assert_eq!(
        (r.tags.clone(), r.must_contain.as_str()),
        (vec!["a".to_string(), "b".to_string()], "x")
    );
    put_rule(
        &s,
        "t",
        &json!({"affectedFeeds": [feed], "torrentParams": {"tags": []}}),
    )
    .unwrap();
    assert!(
        load_rules(&s)
            .into_iter()
            .find(|r| r.name == "t")
            .unwrap()
            .tags
            .is_empty(),
        "an explicit empty list clears them"
    );
}

/// A qBittorrent client sends back only qBittorrent's keys: its edit of a
/// rule, through `setRule`, must not drop Hydranos's conditions. The RSS tab
/// sends them as null to clear them.
#[tokio::test]
async fn a_qbittorrent_client_editing_a_rule_keeps_its_conditions() {
    let s = st("rss-extras-kept", "");
    let feed = "http://127.0.0.1:9/rss";
    put_rule(
        &s,
        "x",
        &json!({"affectedFeeds": [feed],
                "conditions": {"rows": [{"field": "category", "op": "is", "value": "TV"}]}}),
    )
    .unwrap();
    let def = json!({"enabled": true, "mustContain": "show", "affectedFeeds": [feed]});
    let (code, msg) = call(
        &s,
        "POST",
        "/api/v2/rss/setRule",
        &format!("ruleName=x&ruleDef={}", enc(&def.to_string())),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{msg}");
    let (_, body) = call(&s, "GET", "/api/v2/rss/rules", "").await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["x"]["mustContain"], "show", "the client's edit applied");
    assert_eq!(v["x"]["conditions"]["rows"][0]["value"], "TV");

    // What the RSS tab sends when everything was removed in the form.
    put_rule(
        &s,
        "x",
        &json!({"affectedFeeds": [feed], "conditions": null}),
    )
    .unwrap();
    let r = load_rules(&s).into_iter().find(|r| r.name == "x").unwrap();
    assert!(r.conditions.is_none(), "null clears them");
}

/// A link is judged by its first characters without cutting a character in two:
/// "magnet:" is 7 bytes and "magnet:?" is 8, and a non-ASCII character can
/// straddle either offset.
#[test]
fn a_non_ascii_link_is_judged_without_splitting_a_character() {
    for u in [
        "magnet\u{e9}:?xt=1",
        "magnet:\u{e9}xt=1",
        "magn\u{e9}t:?x",
        "abcdef\u{e9}://x",
    ] {
        assert!(!is_magnet(u), "{u:?}");
        if !u.starts_with("magnet:") {
            assert!(
                !mask_url(u).starts_with("magnet:?"),
                "{u:?} was taken for a magnet"
            );
        }
    }
    assert_eq!(
        mask_url("magnet:\u{e9}xt=1"),
        "magnet:?***",
        "a real `magnet:` prefix is still one"
    );
    assert!(
        is_magnet("MAGNET:?xt=1") && !is_magnet("magnet:?"),
        "the ascii cases are unchanged"
    );
    assert!(mask_url("Magnet:?xt=urn:btih:ab&tr=http://t.example/k").ends_with("&***"));
}

#[path = "routes_tests.rs"]
mod routes_tests;

/// A feed whose category spreads downloads the .torrent by the exit of the
/// engine that will add it, not by another engine's: a passkey tied to an IP
/// is then fetched and announced from the same one. The first target's exit is
/// a dead proxy: nothing reaches the server and nothing is added; with the
/// working engine first, the fetch happens and the torrent lands on THAT engine.
#[tokio::test]
async fn a_spread_category_downloads_by_the_exit_of_the_chosen_target() {
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = dead.local_addr().unwrap().port();
    drop(dead);
    let s = st(
        "rss-spread-exit",
        &format!(
            "\n[[engine]]\nname = \"vpn1\"\nrole = \"race\"\n[engine.session]\nannounce_proxy = \"socks5h://127.0.0.1:{port}\"\n\
             [[engine]]\nname = \"vpn2\"\nrole = \"race\"\n"
        ),
    );
    let dir = s.dir.join("fast").display().to_string();
    let doc = json!({
        "dead-first": {"save_path": dir, "mode": "race", "targets": ["vpn1", "vpn2"], "spread": "fill"},
        "ok-first": {"save_path": dir, "mode": "race", "targets": ["vpn2", "vpn1"], "spread": "fill"},
    });
    s.store
        .lock()
        .unwrap()
        .put_meta("categories", &doc.to_string())
        .unwrap();
    let fake = Fake::start().await;
    fake.serve("/a.torrent", 200, torrent_bytes("spread-one"));
    let article = crate::store::RssArticleRow {
        guid: "g".into(),
        title: "t".into(),
        torrent_url: fake.url("/a.torrent"),
        feed_id: feed_row(&s, &fake.url("/feed")),
        ..Default::default()
    };

    let res = add_article(
        &s,
        &Exits::new(&s),
        &article,
        "dead-first",
        &dir,
        "",
        true,
        None,
    )
    .await;
    assert!(
        matches!(res, Err(AddError::Transient(_))),
        "the dead exit fails the fetch"
    );
    assert_eq!(fake.hits("/a.torrent"), 0, "never sent around vpn1's proxy");
    assert_eq!(count(&s, "race") + count(&s, "vpn1") + count(&s, "vpn2"), 0);

    let res = add_article(
        &s,
        &Exits::new(&s),
        &article,
        "ok-first",
        &dir,
        "",
        true,
        None,
    )
    .await;
    assert!(
        res.is_ok(),
        "{:?}",
        res.err().map(|e| e.message().to_string())
    );
    assert_eq!(fake.hits("/a.torrent"), 1);
    assert_eq!(
        (count(&s, "vpn2"), count(&s, "vpn1"), count(&s, "race")),
        (1, 0, 0),
        "added by the engine whose exit fetched it"
    );
}

/// The engine is chosen before the download, the hash known only after it. An
/// article whose torrent an engine already holds goes to THAT engine (and is
/// "already in this client"), not to the lighter one picked for the download:
/// the same hash would run on two tunnels.
#[tokio::test]
async fn a_spread_category_does_not_add_an_article_an_engine_already_holds() {
    let s = st(
        "rss-spread-held",
        "\n[[engine]]\nname = \"vpn1\"\nrole = \"race\"\n[[engine]]\nname = \"vpn2\"\nrole = \"race\"\n",
    );
    let dir = s.dir.join("fast").display().to_string();
    let doc = json!({
        "c": {"save_path": dir, "mode": "race", "targets": ["vpn1", "vpn2"], "spread": "count"},
    });
    s.store
        .lock()
        .unwrap()
        .put_meta("categories", &doc.to_string())
        .unwrap();
    // vpn1 holds it, so vpn2 is the lighter engine the download is chosen for.
    s.engines
        .get("vpn1")
        .unwrap()
        .manager
        .add_torrent_bytes(&torrent_bytes("held-already"), &dir, true, true)
        .unwrap();
    let fake = Fake::start().await;
    fake.serve("/a.torrent", 200, torrent_bytes("held-already"));
    let article = crate::store::RssArticleRow {
        guid: "g".into(),
        title: "t".into(),
        torrent_url: fake.url("/a.torrent"),
        feed_id: feed_row(&s, &fake.url("/feed")),
        ..Default::default()
    };
    let res = add_article(&s, &Exits::new(&s), &article, "c", &dir, "", true, None).await;
    assert!(
        matches!(res, Ok(Added { already: true, .. })),
        "{:?}",
        res.err().map(|e| e.message().to_string())
    );
    assert_eq!(fake.hits("/a.torrent"), 1);
    assert_eq!(
        (count(&s, "vpn1"), count(&s, "vpn2"), count(&s, "race")),
        (1, 0, 0),
        "no second copy"
    );
}

/// ⭐ The files a rule leaves out are left out of what it adds, besides those
/// of the category; the rule is stored with them.
#[tokio::test]
async fn a_rule_leaves_files_out() {
    let s = st("rss-skip-files", "");
    let dir = s.dir.join("lib").display().to_string();
    let doc = json!({"c": {"save_path": dir, "mode": "hoard", "skip_files": ["*.nfo"]}});
    s.store
        .lock()
        .unwrap()
        .put_meta("categories", &doc.to_string())
        .unwrap();
    let rule = Rule::from_json("r", &json!({"skipFiles": [" *sample* ", ""]})).unwrap();
    assert_eq!(rule.to_json()["skipFiles"], json!(["*sample*"]));
    assert!(Rule::default().to_json().get("skipFiles").is_none());

    let mut torrent = b"d4:infod5:filesl".to_vec();
    for path in ["5:a.mkv", "5:a.nfo", "12:a.sample.mkv"] {
        torrent.extend_from_slice(format!("d6:lengthi16384e4:pathl{path}ee").as_bytes());
    }
    torrent.extend_from_slice(b"e4:name4:pack12:piece lengthi16384e6:pieces60:");
    torrent.extend_from_slice(&[b'x'; 60]);
    torrent.extend_from_slice(b"ee");
    let hash = typhon_engine::torrent::metainfo::parse_torrent_bytes(&torrent)
        .unwrap()
        .info_hash;
    let fake = Fake::start().await;
    fake.serve("/a.torrent", 200, torrent);
    let article = crate::store::RssArticleRow {
        guid: "g".into(),
        title: "t".into(),
        torrent_url: fake.url("/a.torrent"),
        feed_id: feed_row(&s, &fake.url("/feed")),
        ..Default::default()
    };
    let rule = Some((&rule, false));
    add_article(&s, &Exits::new(&s), &article, "c", "", "", true, rule)
        .await
        .expect("added");
    let t = s.engines.get("hoard").unwrap().manager.get(&hash).unwrap();
    let order = t.download_order();
    assert_eq!(
        [0, 1, 2].map(|i| order.file_priority(i)),
        [1, 0, 0],
        "the category's rule and its own"
    );
}

/// A feed of the store at `url`: the row an article's `feed_id` names, whose
/// URL judges where the article's link may lead.
fn feed_row(s: &TestState, url: &str) -> i64 {
    s.store
        .lock()
        .unwrap()
        .rss_feed_insert(&crate::store::RssFeedRow {
            uid: url.into(),
            path: url.into(),
            url: url.into(),
            refresh_secs: 3600,
            ..Default::default()
        })
        .unwrap()
}

/// A feed on a public address cannot make the client fetch from an address of
/// the machine or its LAN by the link of one of its articles; a feed that is
/// itself internal keeps its internal links.
#[tokio::test]
async fn an_article_of_a_public_feed_is_not_fetched_from_an_internal_address() {
    let s = st("rss-article-guard", "");
    let dir = s.dir.join("fast").display().to_string();
    let fake = Fake::start().await;
    fake.serve("/a.torrent", 200, torrent_bytes("guard-one"));
    let mut article = crate::store::RssArticleRow {
        guid: "g".into(),
        title: "t".into(),
        torrent_url: fake.url("/a.torrent"),
        // 203.0.113.0/24 is documentation space: public, never contacted here.
        feed_id: feed_row(&s, "http://203.0.113.7/feed"),
        ..Default::default()
    };
    let res = add_article(&s, &Exits::new(&s), &article, "", &dir, "", true, None).await;
    assert!(
        res.is_err(),
        "the link of a public feed reached the machine"
    );
    assert_eq!(fake.hits("/a.torrent"), 0, "the internal server was asked");

    article.feed_id = feed_row(&s, &fake.url("/feed"));
    let res = add_article(&s, &Exits::new(&s), &article, "", &dir, "", true, None).await;
    assert!(
        res.is_ok(),
        "{:?}",
        res.err().map(|e| e.message().to_string())
    );
    assert_eq!(
        fake.hits("/a.torrent"),
        1,
        "an internal feed keeps its link"
    );
}

/// The same by names: a feed whose name resolves to a public address does not
/// send the fetch to a name that resolves to an internal one, nor to an
/// address written out; an internal feed does.
#[tokio::test]
async fn a_public_feed_name_vouches_for_no_internal_article_link() {
    let hosts = [
        ("feed.example", PUBLIC),
        ("svc.example", INNER),
        ("rebind.example", INNER),
    ];
    for link in ["127.0.0.2", "rebind.example"] {
        let (inner, hit) = serve_raw("127.0.0.2", ok_reply(b"x")).await;
        let url = format!("http://{link}:{inner}/a.torrent");
        let r = fetch_from_via(
            &Route::default(),
            &url,
            Some("http://feed.example/feed"),
            1024,
            &hosts,
            only_inner,
        )
        .await;
        assert!(r.is_err(), "{link}: {r:?}");
        assert!(!hit.load(std::sync::atomic::Ordering::SeqCst), "{link}");
    }
    let (inner, _) = serve_raw("127.0.0.2", ok_reply(b"x")).await;
    let r = fetch_from_via(
        &Route::default(),
        &format!("http://127.0.0.2:{inner}/a.torrent"),
        Some("http://svc.example/feed"),
        1024,
        &hosts,
        only_inner,
    )
    .await;
    assert_eq!(
        r.unwrap(),
        b"x",
        "an internal feed keeps its internal links"
    );
}

/// A torrent of `len` bytes in 1 MiB pieces.
fn torrent_sized(name: &str, len: usize) -> Vec<u8> {
    let pieces = len.div_ceil(1 << 20);
    let info = format!(
        "d6:lengthi{len}e4:name{}:{name}12:piece lengthi1048576e6:pieces{}:{}e",
        name.len(),
        pieces * 20,
        "N".repeat(pieces * 20)
    );
    let announce = "https://tracker.example/announce";
    format!("d8:announce{}:{announce}4:info{info}e", announce.len()).into_bytes()
}

/// An RSS 2.0 document: (guid, title, link, category, size) per item; a size
/// of 0 is a feed that does not say.
fn feed_sized(items: &[(&str, &str, &str, &str, u64)]) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>Fake tracker</title>",
    );
    for (guid, title, link, category, size) in items {
        let link = link.replace('&', "&amp;");
        s.push_str(&format!(
            "<item><title>{title}</title><guid>{guid}</guid><category>{category}</category>\
             <enclosure url=\"{link}\" type=\"application/x-bittorrent\" length=\"{size}\"/></item>"
        ));
    }
    s.push_str("</channel></rss>");
    s
}

const MB: u64 = 1 << 20;

/// A rule with a size range takes only the articles inside it, and what it
/// leaves is not even fetched.
#[tokio::test]
async fn a_size_range_takes_only_what_is_inside_it() {
    let s = st("rss-size-range", "");
    let fake = Fake::start().await;
    for n in ["small", "fit", "huge"] {
        fake.serve(
            &format!("/{n}.torrent"),
            200,
            torrent_sized(n, (2 * MB) as usize),
        );
    }
    fake.serve(
        "/rss",
        200,
        feed_sized(&[
            ("a", "Small", &fake.url("/small.torrent"), "", MB / 2),
            ("b", "Fit", &fake.url("/fit.torrent"), "", 2 * MB),
            ("c", "Huge", &fake.url("/huge.torrent"), "", 20 * MB),
        ]),
    );
    let f = add_feed(&s, &fake.url("/rss"), "S", None).unwrap();
    put_rule(&s, "sized", &json!({"affectedFeeds": [fake.url("/rss")], "assignedCategory": "books", "conditions": {"rows": [{"field": "size", "op": "between", "value": "1 MB", "value2": "8 MB"}]}})).unwrap();
    refresh_feed(&s, f.id).await.unwrap();
    assert_eq!(count(&s, "hoard"), 1);
    assert_eq!(fake.hits("/fit.torrent"), 1);
    assert_eq!(fake.hits("/small.torrent") + fake.hits("/huge.torrent"), 0);
}

/// The feed gives no size: the `.torrent` is fetched, judged on its real
/// length, and an out-of-range one is refused and never fetched again.
#[tokio::test]
async fn a_torrent_without_a_feed_size_is_judged_on_its_real_size() {
    let s = st("rss-size-recheck", "");
    let fake = Fake::start().await;
    fake.serve(
        "/big.torrent",
        200,
        torrent_sized("big", (20 * MB) as usize),
    );
    fake.serve("/ok.torrent", 200, torrent_sized("ok", (2 * MB) as usize));
    fake.serve(
        "/rss",
        200,
        feed_sized(&[
            ("big", "Big", &fake.url("/big.torrent"), "", 0),
            ("ok", "Ok", &fake.url("/ok.torrent"), "", 0),
        ]),
    );
    let f = add_feed(&s, &fake.url("/rss"), "S", None).unwrap();
    put_rule(&s, "sized", &json!({"affectedFeeds": [fake.url("/rss")], "assignedCategory": "books", "conditions": {"rows": [{"field": "size", "op": "between", "value": "1 MB", "value2": "8 MB"}]}})).unwrap();
    refresh_feed(&s, f.id).await.unwrap();
    assert_eq!(count(&s, "hoard"), 1, "only the one in range");
    let t = s
        .store
        .lock()
        .unwrap()
        .rss_taken(&["big"])
        .unwrap()
        .unwrap();
    assert_eq!(
        t.outcome,
        "refused: size 20 MB does not fit the rule's conditions"
    );
    assert_eq!(run_rules(&s, None).await, 0);
    assert_eq!(fake.hits("/big.torrent"), 1, "not fetched again");
    let act = s.store.lock().unwrap().workflow_activity(10).unwrap();
    assert!(act
        .iter()
        .any(|a| a.outcome == "failed" && a.detail.contains("does not fit")));
}

/// A magnet with no size cannot be judged before it is added: taken.
#[tokio::test]
async fn a_magnet_without_a_size_is_taken() {
    let s = st("rss-size-magnet", "");
    let fake = Fake::start().await;
    let hash = "c9e15763f722f23e98a29decdfae341b98d53056";
    let magnet = format!("magnet:?xt=urn:btih:{hash}&dn=Book");
    fake.serve("/rss", 200, feed_sized(&[("m", "Book", &magnet, "", 0)]));
    let f = add_feed(&s, &fake.url("/rss"), "M", None).unwrap();
    put_rule(&s, "m", &json!({"affectedFeeds": [fake.url("/rss")], "assignedCategory": "books", "conditions": {"rows": [{"field": "size", "op": "lt", "value": "8 MB"}]}})).unwrap();
    refresh_feed(&s, f.id).await.unwrap();
    assert_eq!(s.store.lock().unwrap().magnets().unwrap().len(), 1);
}

/// A nested group across category and title.
#[tokio::test]
async fn a_nested_group_picks_by_category_and_title() {
    let s = st("rss-conditions", "");
    let fake = Fake::start().await;
    let mut items = Vec::new();
    for (n, title, cat) in [
        ("tv1080", "Show 1080p", "TV"),
        ("tv720", "Show 720p", "TV"),
        ("film1080", "Film 1080p", "Movies"),
        ("tv2160", "Show 2160p", "TV"),
    ] {
        fake.serve(
            &format!("/{n}.torrent"),
            200,
            torrent_bytes(&format!("{n}.mkv")),
        );
        items.push((n, title, fake.url(&format!("/{n}.torrent")), cat));
    }
    let items: Vec<_> = items
        .iter()
        .map(|(n, t, u, c)| (*n, *t, u.as_str(), *c, 0))
        .collect();
    fake.serve("/rss", 200, feed_sized(&items));
    let f = add_feed(&s, &fake.url("/rss"), "C", None).unwrap();
    put_rule(
        &s,
        "tv",
        &json!({"affectedFeeds": [fake.url("/rss")], "assignedCategory": "books",
        "conditions": {"match": "all", "rows": [
            {"field": "category", "op": "is", "value": "TV"},
            {"match": "any", "rows": [
                {"field": "title", "op": "contains", "value": "1080p"},
                {"field": "title", "op": "contains", "value": "2160p"},
            ]},
        ]}}),
    )
    .unwrap();
    refresh_feed(&s, f.id).await.unwrap();
    assert_eq!(count(&s, "hoard"), 2);
    assert_eq!(
        fake.hits("/tv1080.torrent") + fake.hits("/tv2160.torrent"),
        2
    );
    assert_eq!(
        fake.hits("/tv720.torrent") + fake.hits("/film1080.torrent"),
        0
    );
}

/// The preview lists an article of unknown size as a match, and says so.
#[tokio::test]
async fn the_preview_marks_a_match_whose_size_is_unknown() {
    let s = st("rss-preview-size", "");
    let fake = Fake::start().await;
    fake.serve(
        "/rss",
        200,
        feed_sized(&[
            ("a", "Known", &fake.url("/a.torrent"), "", 2 * MB),
            ("b", "Unknown", &fake.url("/b.torrent"), "", 0),
            ("c", "Too big", &fake.url("/c.torrent"), "", 20 * MB),
        ]),
    );
    let url = fake.url("/rss");
    let f = add_feed(&s, &url, "P", None).unwrap();
    refresh_feed(&s, f.id).await.unwrap();
    let draft = json!({"affectedFeeds": [url], "conditions": {"rows": [{"field": "size", "op": "lt", "value": "8 MB"}]}});
    let (code, body) = call(&s, "POST", "/api/rss/preview", &draft.to_string()).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["count"], 2);
    let arts = v["feeds"][0]["articles"].as_array().unwrap();
    let unknown: Vec<_> = arts
        .iter()
        .filter(|a| a["size_unknown"] == true)
        .map(|a| a["title"].as_str().unwrap())
        .collect();
    assert_eq!(unknown, ["Unknown"]);
}

/// A state whose root `announce_cleartext_passkey` is `mode`.
fn st_cleartext(tag: &str, mode: &str) -> TestState {
    let s = state_from(
        tag,
        &format!("announce_cleartext_passkey = \"{mode}\"\n[daemon]\napi_key = \"{KEY}\"\n"),
    );
    let lib = s.dir.join("lib").display().to_string();
    put_category(&s.state, "books", "hoard", &lib);
    s
}

/// `announce_cleartext_passkey = "refuse"` covers an `http://` article link or
/// feed URL that carries a key: nothing is sent, the error is shown masked.
/// `warn` (the default) and `allow` fetch as before.
#[tokio::test]
async fn refuse_skips_an_http_link_that_carries_a_key() {
    let keyed = |fake: &Fake, p: &str| fake.url(&format!("{p}?apikey={KEY}"));
    let s = st_cleartext("rss-clear-refuse", "refuse");
    let dir = s.dir.join("fast").display().to_string();
    let fake = Fake::start().await;
    fake.serve("/a.torrent", 200, torrent_bytes("clear-one"));
    fake.serve("/feed", 200, feed_xml(&[]));
    let article = crate::store::RssArticleRow {
        guid: "g".into(),
        title: "t".into(),
        torrent_url: keyed(&fake, "/a.torrent"),
        feed_id: feed_row(&s, &fake.url("/feed")),
        ..Default::default()
    };
    let res = add_article(&s, &Exits::new(&s), &article, "", &dir, "", true, None).await;
    let e = res.expect_err("refused").message().to_string();
    assert!(e.contains("refused") && !e.contains(KEY), "{e}");
    assert_eq!(fake.hits("/a.torrent"), 0, "the link was fetched");

    let f = add_feed(&s, &keyed(&fake, "/feed"), "Keyed", None).unwrap();
    let row = refresh_feed(&s, f.id).await.unwrap();
    assert!(
        row.last_error.contains("refused") && !row.last_error.contains(KEY),
        "{}",
        row.last_error
    );
    assert_eq!(fake.hits("/feed"), 0, "the feed was fetched");

    for mode in ["warn", "allow"] {
        let s = st_cleartext(&format!("rss-clear-{mode}"), mode);
        let article = crate::store::RssArticleRow {
            feed_id: feed_row(&s, &fake.url("/feed")),
            ..article.clone()
        };
        let res = add_article(&s, &Exits::new(&s), &article, "", &dir, "", true, None).await;
        assert!(
            res.is_ok(),
            "{mode}: {:?}",
            res.err().map(|e| e.message().to_string())
        );
    }
    assert_eq!(fake.hits("/a.torrent"), 2, "warn and allow fetch");
}

/// Where a feed was read from is what judges its links: a feed read from a
/// public address does not become internal because its name resolves
/// differently a moment later.
#[tokio::test]
async fn a_feed_read_from_a_public_address_stays_public_for_its_links() {
    let (feed, _) = serve_raw("127.0.0.1", ok_reply(b"<rss/>")).await;
    let (inner, hit) = serve_raw("127.0.0.2", ok_reply(b"x")).await;
    let feed_url = format!("http://flip.example:{feed}/feed");
    let read = fetch_via(
        &Route::default(),
        &feed_url,
        1024,
        &[("flip.example", PUBLIC)],
        only_inner,
    )
    .await;
    assert_eq!(read.unwrap(), b"<rss/>");
    let r = fetch_from_via(
        &Route::default(),
        &format!("http://127.0.0.2:{inner}/a.torrent"),
        Some(&feed_url),
        1024,
        &[("flip.example", INNER)],
        only_inner,
    )
    .await;
    assert!(r.is_err(), "{r:?}");
    assert!(
        !hit.load(std::sync::atomic::Ordering::SeqCst),
        "the internal address was asked"
    );
}
