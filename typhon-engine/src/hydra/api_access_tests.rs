//! Who may call what, through the real router: the log line a login writes,
//! the refusal by default, the session after a password change.

use super::testing::*;
use super::*;
use tower::ServiceExt;

const KEY: &str = "0123456789abcdef0123456789abcdef";

#[derive(Clone, Default)]
struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for Captured {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Captured {
        self.clone()
    }
}

/// One request through the real router, as a caller at `ip`.
async fn call(st: &AppState, ip: &str, req: axum::http::Request<axum::body::Body>) -> Response {
    let peer = std::net::SocketAddr::new(ip.parse().unwrap(), 40000);
    router(st.clone())
        .layer(axum::extract::connect_info::MockConnectInfo(peer))
        .oneshot(req)
        .await
        .unwrap()
}

fn qbit_login_form(body: &str) -> axum::http::Request<axum::body::Body> {
    axum::http::Request::builder()
        .method("POST")
        .uri("/api/v2/auth/login")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap()
}

/// A user name with a line break in it is one log line, not two: whoever
/// types it chooses what the log says otherwise. Run alone in a child
/// process: `tracing` caches per call site whether anyone listens.
#[test]
fn a_login_name_with_a_line_break_is_one_log_line() {
    const NAME: &str = "api::api_access_tests::a_login_name_with_a_line_break_is_one_log_line";
    if std::env::var_os("TYPHON_LOG_CHILD").is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env("TYPHON_LOG_CHILD", "1")
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        return;
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let hash = bcrypt::hash("right-password", 4).unwrap();
        let s = state_from(
            "log-name",
            &format!("[daemon]\napi_key = \"{KEY}\"\n\n[auth]\nusername = \"admin\"\npassword_hash = \"{hash}\"\n"),
        );
        let out = Captured::default();
        let sub = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(out.clone())
            .finish();
        let _g = tracing::subscriber::set_default(sub);

        // Refused: the name never matched anything.
        let r = call(&s, "10.0.0.7", qbit_login_form("username=a%0AINFO%20forged&password=nope")).await;
        assert_eq!(r.status(), StatusCode::OK);
        // Accepted through the key in the password box: the name is anything.
        let r = call(
            &s,
            "10.0.0.8",
            qbit_login_form(&format!("username=b%0AWARN%20forged&password={KEY}")),
        )
        .await;
        assert_eq!(r.status(), StatusCode::OK);
        // A very long one stays one bounded line.
        let long = "c".repeat(5000);
        call(&s, "10.0.0.9", qbit_login_form(&format!("username={long}&password=nope"))).await;

        let text = String::from_utf8_lossy(&out.0.lock().unwrap()).into_owned();
        assert_eq!(text.lines().count(), 3, "one line per login, none forged: {text}");
        assert!(!text.lines().any(|l| l.starts_with("INFO forged") || l.starts_with("WARN forged")), "{text}");
        assert!(text.contains(r"a\nINFO forged") && text.contains(r"b\nWARN forged"), "{text}");
        assert!(text.len() < 1500, "a 5000-character name is cut: {} bytes", text.len());
    });
}

/// The session cookie carries `Secure` when the login came in over https, and
/// only then: a plain-HTTP client on the LAN must keep getting a cookie it can
/// send back.
#[tokio::test]
async fn the_session_cookie_is_secure_only_for_an_https_login() {
    let login = |extra: &[(&str, &str)]| {
        let mut b = axum::http::Request::builder()
            .method("POST")
            .uri("/api/v2/auth/login")
            .header("content-type", "application/x-www-form-urlencoded");
        for (k, v) in extra {
            b = b.header(*k, *v);
        }
        b.body(axum::body::Body::from(format!("username=a&password={KEY}")))
            .unwrap()
    };
    let cookie = |r: &Response| {
        r.headers()
            .get(axum::http::header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    };
    let plain = state_from("cookie-plain", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let c = cookie(&call(&plain, "10.0.0.7", login(&[])).await);
    assert!(!c.contains("Secure"), "plain HTTP stays as it was: {c}");
    assert!(c.contains("Path=/; HttpOnly; SameSite=Lax"), "{c}");
    let c = cookie(&call(&plain, "10.0.0.7", login(&[("x-forwarded-proto", "http")])).await);
    assert!(!c.contains("Secure"), "{c}");
    let c = cookie(&call(&plain, "10.0.0.7", login(&[("x-forwarded-proto", "https")])).await);
    assert!(c.ends_with("; Secure"), "a proxy that says https: {c}");

    let public = state_from(
        "cookie-public",
        &format!("[daemon]\napi_key = \"{KEY}\"\npublic_url = \"https://hydra.example.net/\"\n"),
    );
    let c = cookie(&call(&public, "10.0.0.7", login(&[("host", "hydra.example.net")])).await);
    assert!(c.ends_with("; Secure"), "the public https address: {c}");
    let c = cookie(&call(&public, "10.0.0.7", login(&[("host", "192.0.2.10:7700")])).await);
    assert!(!c.contains("Secure"), "the LAN address stays plain: {c}");
}

/// What answers without a key or a session. This list is written out here, not
/// read from the code, so that opening one more route is a change to a test
/// somebody has to read.
const OPEN: &[&str] = &[
    "/",
    "/v5",
    "/health",
    "/metrics",
    "/api/setup",
    "/api/login",
    "/api/startup",
    "/changelog.md",
    "/install.sh",
    "/api/nodes/register",
    "/api/auth/api-key/confirm",
    "/api/v2/auth/login",
    "/api/v2/auth/logout",
    "/mcp",
];

fn is_open(path: &str) -> bool {
    OPEN.contains(&path) || path.starts_with("/static/") || path.starts_with("/v5/")
}

fn anonymous(method: &str, uri: &str) -> axum::http::Request<axum::body::Body> {
    axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .body(axum::body::Body::empty())
        .unwrap()
}

/// A route added without its own check is refused all the same.
///
/// Every handler asks for the key itself, which is a rule kept by whoever
/// writes the next one. The route here asks for nothing; a caller with no key
/// must still be turned away, and one with the key let in.
#[tokio::test]
async fn a_route_that_forgets_its_check_is_refused_anyway() {
    let s = state_from(
        "forgot",
        &format!("[daemon]\napi_key = \"{KEY}\"\napi_key_in_query = true\n"),
    );
    let extra = Router::new().route("/api/forgotten", get(|| async { "leaked" }));
    let call = |req: axum::http::Request<axum::body::Body>| {
        let peer = std::net::SocketAddr::new("10.0.0.7".parse().unwrap(), 40000);
        let app = router_with(s.state.clone(), extra.clone())
            .layer(axum::extract::connect_info::MockConnectInfo(peer));
        async move { app.oneshot(req).await.unwrap() }
    };
    let r = call(anonymous("GET", "/api/forgotten")).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "no key, no answer");
    let r = call(anonymous("GET", "/api/forgotten?apikey=wrong")).await;
    assert_eq!(
        r.status(),
        StatusCode::UNAUTHORIZED,
        "a wrong key is no key"
    );
    let r = call(anonymous("GET", &format!("/api/forgotten?apikey={KEY}"))).await;
    assert_eq!(r.status(), StatusCode::OK, "the right key still opens it");
    let r = call(anonymous("GET", "/api/nowhere-at-all")).await;
    assert_ne!(r.status(), StatusCode::OK);
}

/// The paths of every `.route("...` in a piece of source.
fn routes_in(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(i) = rest.find(".route(") {
        rest = &rest[i + ".route(".len()..];
        if let Some(t) = rest.trim_start().strip_prefix('"') {
            if let Some(end) = t.find('"') {
                out.push(t[..end].to_string());
            }
        }
    }
    out
}

/// Every route of the real router, asked with no key and no session, on every
/// verb: all of them are refused but the ones OPEN lists. The routes come from
/// the router's own source, so a route added to it, or to one of the files it
/// merges, is in the table the day it is written.
#[tokio::test]
async fn every_route_but_the_open_ones_refuses_a_caller_with_no_key() {
    fn fn_body<'a>(src: &'a str, head: &str) -> &'a str {
        let from = src.find(head).unwrap_or_else(|| panic!("{head} not found"));
        &src[from..from + src[from..].find("\n}\n").unwrap()]
    }
    let router_src = fn_body(include_str!("api.rs"), "fn router_with(");
    let merged: &[(&str, &str)] = &[
        ("rulesapi", include_str!("rulesapi.rs")),
        ("magnet_preview", include_str!("magnet_preview.rs")),
        ("magnets", include_str!("magnets.rs")),
        ("rss", include_str!("rss/routes.rs")),
        ("ipfilter", include_str!("ipfilter.rs")),
        ("watch", include_str!("watch.rs")),
        ("uisettings", include_str!("uisettings.rs")),
        ("selection", include_str!("selection.rs")),
        ("mcp", include_str!("mcp.rs")),
    ];
    // A module merged into the router and missing from the table above would
    // be a hole in this test, not in the router.
    let mut named: Vec<&str> = router_src
        .split(".merge(crate::")
        .skip(1)
        .filter_map(|t| t.split("::routes()").next())
        .collect();
    named.sort_unstable();
    let mut known: Vec<&str> = merged.iter().map(|(n, _)| *n).collect();
    known.sort_unstable();
    assert_eq!(
        named, known,
        "a module merged into the router is not in this test"
    );

    let mut paths = routes_in(router_src);
    for (_, src) in merged {
        paths.extend(routes_in(fn_body(src, "pub fn routes()")));
    }
    // The qBittorrent `/api/v2` shim is merged from its own file. The
    // `named` check above cannot see that merge, so pin it here: exactly one,
    // and its source is the file read below.
    assert_eq!(
        router_src.matches(".merge(api_qbit::routes())").count(),
        1,
        "the qBittorrent shim must be merged into the router exactly once"
    );
    paths.extend(routes_in(fn_body(
        include_str!("api_qbit.rs"),
        "pub(super) fn routes()",
    )));
    assert!(paths.len() > 250, "only {} routes found", paths.len());
    for open in OPEN {
        assert!(
            paths.iter().any(|p| p == open),
            "{open} is listed as open and is not a route"
        );
    }

    let s = state_from("every-route", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    // One router for them all: building it takes longer than asking it.
    let peer = std::net::SocketAddr::from(([10, 0, 0, 7], 40000));
    let app = router(s.state.clone()).layer(axum::extract::connect_info::MockConnectInfo(peer));
    let mut answered = Vec::new();
    for path in &paths {
        if is_open(path) {
            continue;
        }
        let uri: String = path
            .split('/')
            .map(|seg| match seg {
                ":info_hash" => "0000000000000000000000000000000000000000",
                s if s.starts_with(':') || s.starts_with('*') => "x",
                s => s,
            })
            .collect::<Vec<_>>()
            .join("/");
        for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
            let r = app.clone().oneshot(anonymous(method, &uri)).await.unwrap();
            if r.status() != StatusCode::UNAUTHORIZED && r.status() != StatusCode::FORBIDDEN {
                answered.push(format!("{method} {path} -> {}", r.status()));
            }
        }
    }
    assert!(
        answered.is_empty(),
        "answered a caller with no key:\n{}",
        answered.join("\n")
    );
}

/// The list the code refuses by is the list written above.
#[test]
fn the_code_opens_exactly_the_listed_paths() {
    assert_eq!(OPEN_PATHS, OPEN);
}

/// A session cookie, as the *arr stack carries it.
fn cookie_of(s: &AppState) -> String {
    format!("SID={}", s.sessions.create())
}

/// Changing the password ends every session. A cookie that was valid a moment
/// ago is how whoever held it keeps their access past the change, and the
/// session lives an hour from its last use however often it is used.
#[tokio::test]
async fn changing_the_password_ends_every_session() {
    let old = bcrypt::hash("old-password", 4).unwrap();
    let s = state_from(
        "pw-sessions",
        &format!("[daemon]\napi_key = \"{KEY}\"\n\n[auth]\nusername = \"admin\"\npassword_hash = \"{old}\"\n"),
    );
    let cookie = cookie_of(&s.state);
    let mut h = axum::http::HeaderMap::new();
    h.insert(axum::http::header::COOKIE, cookie.parse().unwrap());
    assert!(
        authorised(&s.state, &h, ""),
        "the session is live before the change"
    );

    let r = post_password(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        r#"{"password":"new-password"}"#.into(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);

    assert!(
        !authorised(&s.state, &h, ""),
        "the session did not survive the change"
    );
    assert!(
        authorised(&s.state, &keyed(KEY), ""),
        "the key is not a session and still works"
    );
}

fn write_with(
    uri: &str,
    method: &str,
    host: &str,
    origin: Option<&str>,
    credential: (&str, &str),
) -> axum::http::Request<axum::body::Body> {
    let mut b = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("host", host)
        .header(credential.0, credential.1);
    if let Some(o) = origin {
        b = b.header("origin", o);
    }
    b.body(axum::body::Body::empty()).unwrap()
}

/// A session cookie does not authorise a change asked for by a page of another
/// origin. A cookie rides along on any request the browser makes to this host,
/// so a page served from another port of the same machine can drive the API
/// with it; the browser says where the page came from, and a request that
/// names another origin is refused. Callers that name none (the *arr stack,
/// scripts) and callers that carry the key, which a page cannot attach, are
/// untouched, and so are reads.
#[tokio::test]
async fn a_cookie_does_not_authorise_a_write_from_another_origin() {
    let s = state_from("origin", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let cookie = cookie_of(&s.state);
    let host = "hydra.lan:8199";
    let cookie = ("cookie", cookie.as_str());
    let write = "/api/hoard/pause-all";

    for foreign in [
        "http://evil.example",
        "http://hydra.lan:9999",
        "http://hydra.lan",
        "null",
    ] {
        let r = call(
            &s.state,
            "10.0.0.7",
            write_with(write, "POST", host, Some(foreign), cookie),
        )
        .await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "origin {foreign}");
    }
    for ok in [
        Some("http://hydra.lan:8199"),
        Some("HTTP://HYDRA.LAN:8199"),
        None,
    ] {
        let r = call(
            &s.state,
            "10.0.0.7",
            write_with(write, "POST", host, ok, cookie),
        )
        .await;
        assert_eq!(r.status(), StatusCode::OK, "origin {ok:?}");
    }
    // The key is a header a page of another origin cannot set.
    let r = call(
        &s.state,
        "10.0.0.7",
        write_with(
            write,
            "POST",
            host,
            Some("http://evil.example"),
            ("x-api-key", KEY),
        ),
    )
    .await;
    assert_eq!(
        r.status(),
        StatusCode::OK,
        "the key is not what the cookie attack rides on"
    );
    // A read changes nothing.
    let r = call(
        &s.state,
        "10.0.0.7",
        write_with(
            "/api/status",
            "GET",
            host,
            Some("http://evil.example"),
            cookie,
        ),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
}

fn proxied_write(
    host: &str,
    origin: &str,
    forwarded: Option<&str>,
    cookie: &str,
) -> axum::http::Request<axum::body::Body> {
    let mut b = axum::http::Request::builder()
        .method("POST")
        .uri("/api/hoard/pause-all")
        .header("host", host)
        .header("origin", origin)
        .header("cookie", cookie);
    if let Some(f) = forwarded {
        b = b.header("x-forwarded-host", f);
    }
    b.body(axum::body::Body::empty()).unwrap()
}

/// Behind a reverse proxy that rewrites Host, the page's own origin is the one
/// the proxy forwards, or the one `public_url` names. A page of another origin
/// can set neither: Origin is the browser's, and a form cannot add a header.
/// Whatever matches none of them stays refused, and a default port is the
/// same as none.
#[tokio::test]
async fn a_cookie_write_from_the_proxied_origin_is_accepted() {
    let s = state_from("origin-proxy", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let cookie = cookie_of(&s.state);
    let go = |req| call(&s.state, "10.0.0.7", req);

    let r = go(proxied_write(
        "hydranos:8080",
        "https://hydra.example.net",
        Some("hydra.example.net"),
        &cookie,
    ))
    .await;
    assert_eq!(
        r.status(),
        StatusCode::OK,
        "the forwarded host is the page's origin"
    );
    let r = go(proxied_write(
        "hydranos:8080",
        "https://hydra.example.net",
        Some("Hydra.Example.Net, proxy.lan"),
        &cookie,
    ))
    .await;
    assert_eq!(
        r.status(),
        StatusCode::OK,
        "the first forwarded host counts"
    );
    let r = go(proxied_write(
        "hydranos:8080",
        "https://hydra.example.net",
        Some("proxy.lan, hydra.example.net"),
        &cookie,
    ))
    .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN, "a later one does not");
    let r = go(proxied_write(
        "hydranos:8080",
        "https://evil.example",
        Some("hydra.example.net"),
        &cookie,
    ))
    .await;
    assert_eq!(
        r.status(),
        StatusCode::FORBIDDEN,
        "an origin that matches nothing is refused"
    );
    let r = go(proxied_write(
        "hydranos:8080",
        "https://hydra.example.net",
        None,
        &cookie,
    ))
    .await;
    assert_eq!(
        r.status(),
        StatusCode::FORBIDDEN,
        "no forwarded host, no match"
    );
    let r = go(proxied_write("h:443", "https://h", None, &cookie)).await;
    assert_eq!(r.status(), StatusCode::OK, "https://h is h:443");
    let r = go(proxied_write("h", "http://h:80", None, &cookie)).await;
    assert_eq!(r.status(), StatusCode::OK, "http://h:80 is h");
    let r = go(proxied_write("h:443", "http://h", None, &cookie)).await;
    assert_eq!(
        r.status(),
        StatusCode::FORBIDDEN,
        "443 is not the default port of http"
    );

    let s = state_from(
        "origin-public",
        &format!(
            "[daemon]\napi_key = \"{KEY}\"\npublic_url = \"https://hydra.example.net:9443/\"\n"
        ),
    );
    let cookie = cookie_of(&s.state);
    let go = |req| call(&s.state, "10.0.0.7", req);
    let r = go(proxied_write(
        "hydranos:8080",
        "https://hydra.example.net:9443",
        None,
        &cookie,
    ))
    .await;
    assert_eq!(r.status(), StatusCode::OK, "public_url names the origin");
    let r = go(proxied_write(
        "hydranos:8080",
        "https://evil.example",
        None,
        &cookie,
    ))
    .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
}

async fn status_of(s: &AppState, uri: &str, key_header: Option<&str>) -> StatusCode {
    let mut b = axum::http::Request::builder().method("GET").uri(uri);
    if let Some(k) = key_header {
        b = b.header("x-api-key", k);
    }
    call(s, "10.0.0.7", b.body(axum::body::Body::empty()).unwrap())
        .await
        .status()
}

/// The key does not travel in an address unless `api_key_in_query` says so: an
/// address lands in proxy logs, browser history and the Referer.
#[tokio::test]
async fn the_key_in_the_address_is_refused_by_default() {
    let s = state_from("query-default", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let by_query = format!("/api/status?apikey={KEY}");
    assert_eq!(
        status_of(&s, &by_query, None).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_of(&s, &format!("/api/status?x=1&apikey={KEY}"), None).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_of(&s, "/api/status", Some(KEY)).await,
        StatusCode::OK,
        "the header works"
    );
    // A header and a query together: the header is what counts.
    assert_eq!(status_of(&s, &by_query, Some(KEY)).await, StatusCode::OK);
    assert_eq!(
        status_of(&s, &by_query, Some("wrong")).await,
        StatusCode::UNAUTHORIZED
    );
}

/// With the option on, the old behaviour is back unchanged.
#[tokio::test]
async fn the_option_brings_the_key_in_the_address_back() {
    let s = state_from(
        "query-option",
        &format!("[daemon]\napi_key = \"{KEY}\"\napi_key_in_query = true\n"),
    );
    assert_eq!(
        status_of(&s, &format!("/api/status?apikey={KEY}"), None).await,
        StatusCode::OK
    );
    assert_eq!(
        status_of(&s, "/api/status?apikey=wrong", None).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_of(&s, "/api/status", None).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_of(&s, "/api/status", Some(KEY)).await,
        StatusCode::OK,
        "the header still works"
    );
}

/// The rescue router over a config file of this test's own.
fn rescue_over(tag: &str, toml_src: &str) -> (Router, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!("hydra-rescue-{}-{tag}.toml", std::process::id()));
    std::fs::write(&path, toml_src).unwrap();
    let state = RescueState {
        diagnosis: Default::default(),
        config_path: path.clone(),
    };
    (rescue_router(state), path)
}

async fn rescue_call(app: &Router, method: &str, uri: &str, key: Option<&str>) -> StatusCode {
    let mut b = axum::http::Request::builder().method(method).uri(uri);
    if let Some(k) = key {
        b = b.header("x-api-key", k);
    }
    app.clone()
        .oneshot(b.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

/// In rescue mode the repair and the restart want the key of the config file
/// (the store is not open, so the file is the only place it is kept). What the
/// page needs to explain the problem stays open.
#[tokio::test]
async fn the_rescue_router_wants_the_key_for_repair_and_restart() {
    let (app, path) = rescue_over("keyed", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    for uri in ["/api/store/repair", "/api/settings/restart"] {
        assert_eq!(
            rescue_call(&app, "POST", uri, None).await,
            StatusCode::UNAUTHORIZED,
            "{uri}: no key"
        );
        assert_eq!(
            rescue_call(&app, "POST", uri, Some("wrong")).await,
            StatusCode::UNAUTHORIZED,
            "{uri}: wrong key"
        );
        assert_eq!(
            rescue_call(&app, "POST", &format!("{uri}?apikey={KEY}"), None).await,
            StatusCode::UNAUTHORIZED,
            "{uri}: a key in the address is not accepted"
        );
    }
    // The right key reaches the repair (nothing to repair here: it says so).
    assert_eq!(
        rescue_call(&app, "POST", "/api/store/repair", Some(KEY)).await,
        StatusCode::OK
    );
    // Open: the explanation, the probe and the page.
    for uri in [
        "/health",
        "/",
        "/api/setup",
        "/api/startup",
        "/api/store/repair",
    ] {
        assert_eq!(
            rescue_call(&app, "GET", uri, None).await,
            StatusCode::OK,
            "{uri}"
        );
    }
    let _ = std::fs::remove_file(&path);
}

/// The v5 page draws the repair screen, so the rescue router serves it as the
/// normal one does. A build without the page says so instead.
#[tokio::test]
async fn the_rescue_router_serves_the_v5_page() {
    use axum::response::IntoResponse;
    let (app, path) = rescue_over("v5", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let served = |uri: &'static str| {
        let app = app.clone();
        async move {
            let req = axum::http::Request::builder()
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            let code = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), 1 << 24)
                .await
                .unwrap();
            (code, bytes)
        }
    };
    let page = crate::web_v5::index().await.into_response();
    let code = page.status();
    let bytes = axum::body::to_bytes(page.into_body(), 1 << 24)
        .await
        .unwrap();
    assert_eq!(served("/v5/").await, (code, bytes));
    assert_eq!(served("/v5").await.0, StatusCode::PERMANENT_REDIRECT);
    let _ = std::fs::remove_file(&path);
}

/// A config with no key, or none that can be read, opens nothing.
#[tokio::test]
async fn the_rescue_router_with_no_key_to_check_refuses_everyone() {
    let (app, path) = rescue_over("nokey", "[daemon]\napi_key = \"\"\n");
    for key in [None, Some(""), Some("guess")] {
        assert_eq!(
            rescue_call(&app, "POST", "/api/store/repair", key).await,
            StatusCode::UNAUTHORIZED,
            "{key:?}"
        );
        assert_eq!(
            rescue_call(&app, "POST", "/api/settings/restart", key).await,
            StatusCode::UNAUTHORIZED,
            "{key:?}"
        );
    }
    let _ = std::fs::remove_file(&path);
    let (app, path) = rescue_over("unreadable", "this is [not toml");
    assert_eq!(
        rescue_call(&app, "POST", "/api/store/repair", Some(KEY)).await,
        StatusCode::UNAUTHORIZED
    );
    let _ = std::fs::remove_file(&path);
}

/// The repair screen asks for the key when the daemon refuses it. The rescue
/// router has no `/api/login`, so the box has to take the key itself.
#[test]
fn the_repair_screen_asks_for_the_key_not_a_login() {
    let js = include_str!("../../../web/static/app.js");
    let from = js
        .find("async function showStoreRepairModal")
        .expect("repair screen");
    let screen = &js[from..from + js[from..].find("\n}\n").unwrap()];
    assert!(
        screen.contains("promptApiKey("),
        "a 401 on the repair screen opens the key box"
    );
    assert!(
        !screen.contains("promptLogin("),
        "promptLogin posts to /api/login, which rescue mode does not serve"
    );
    assert!(
        screen.matches("promptApiKey(").count() >= 2,
        "the restart answers a 401 the same way"
    );
}

async fn rescue_json(
    app: &Router,
    method: &str,
    uri: &str,
    key: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut b = axum::http::Request::builder().method(method).uri(uri);
    if let Some(k) = key {
        b = b.header("x-api-key", k);
    }
    let resp = app
        .clone()
        .oneshot(b.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    let code = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        code,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

/// A rescue router over a database that needs the repair, and which the repair
/// can really convert: a file whose header says WAL, on a "network" mount.
fn rescue_repairable(tag: &str) -> (Router, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("hydra-rescue-db-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("hydra.db");
    let mut hdr = vec![0u8; 100];
    hdr[..16].copy_from_slice(b"SQLite format 3\0");
    hdr[16..18].copy_from_slice(&4096u16.to_be_bytes());
    hdr[18] = 2;
    hdr[19] = 2;
    std::fs::write(&db, &hdr).unwrap();
    let cfg = dir.join("config.toml");
    std::fs::write(&cfg, format!("[daemon]\napi_key = \"{KEY}\"\n")).unwrap();
    let diagnosis = crate::walrepair::Diagnosis {
        path: db.display().to_string(),
        on_network: true,
        in_wal: true,
        hot_wal: false,
    };
    (
        rescue_router(RescueState {
            diagnosis,
            config_path: cfg,
        }),
        dir,
    )
}

/// The interface opens its repair screen on `store_repair` in `GET /api/setup`.
/// The rescue router is the one that serves that route when the database does
/// not open, so it is the one that has to say so.
#[tokio::test]
async fn the_rescue_setup_announces_the_repair_screen() {
    let (app, path) = rescue_over("setup-flag", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let (code, body) = rescue_json(&app, "GET", "/api/setup", None).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        body["store_repair"], true,
        "the page opens the repair screen on this: {body}"
    );
    let _ = std::fs::remove_file(&path);
}

/// The repair screen reads the verdict of the repair from the answer. Every
/// field it reads is one the daemon sends, and a repair that worked says so
/// in the field the screen tests.
#[tokio::test]
async fn the_repair_answer_carries_what_the_screen_reads() {
    let js = include_str!("../../../web/static/app.js");
    let from = js
        .find("async function showStoreRepairModal")
        .expect("repair screen");
    let screen = &js[from..from + js[from..].find("\n}\n").unwrap()];
    let mut read: Vec<&str> = Vec::new();
    for var in ["body.", "st."] {
        let mut rest = screen;
        while let Some(i) = rest.find(var) {
            let before = rest[..i].chars().last().unwrap_or(' ');
            rest = &rest[i + var.len()..];
            if before.is_alphanumeric() || before == '_' || before == '.' {
                continue;
            }
            let end = rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            read.push(&rest[..end]);
        }
    }
    assert!(
        read.contains(&"repaired"),
        "the screen reads a verdict on the repair: {read:?}"
    );

    let (app, dir) = rescue_repairable("answer");
    let (code, done) = rescue_json(&app, "POST", "/api/store/repair", Some(KEY)).await;
    assert_eq!(code, StatusCode::OK, "{done}");
    let (_, status) = rescue_json(&app, "GET", "/api/store/repair", None).await;
    for field in read {
        // `filesystem` is read with a fallback, and `error` is only there when
        // the repair could not even take its backup (a 500, not this case).
        assert!(
            done.get(field).is_some()
                || status.get(field).is_some()
                || ["filesystem", "error"].contains(&field),
            "the screen reads `{field}`, which the daemon does not send: {done} / {status}"
        );
    }
    assert_eq!(done["repaired"], true, "{done}");
    assert!(done["results"][0]["error"].is_null(), "{done}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The status and setup answers of rescue mode are open to anyone who reaches
/// the port: they name the store, never say where it lives. The repair, which
/// wants the key, is the only answer that does.
#[tokio::test]
async fn the_rescue_status_never_says_where_the_store_lives() {
    let (app, dir) = rescue_repairable("no-path");
    let here = dir.display().to_string();
    for uri in ["/api/store/repair", "/api/setup"] {
        let (code, body) = rescue_json(&app, "GET", uri, None).await;
        assert_eq!(code, StatusCode::OK, "{uri}");
        assert_eq!(body["targets"][0]["name"], "store", "{uri}: {body}");
        assert!(
            !body.to_string().contains(&here),
            "{uri} gave the store's folder to a caller with no key: {body}"
        );
        assert!(body["targets"][0].get("path").is_none(), "{uri}: {body}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Repairing again does not pile up copies of the database: the oldest one,
/// from before any repair, and the new one are kept.
#[tokio::test]
async fn repeated_repairs_keep_the_first_and_the_last_copy_of_the_database() {
    let (app, dir) = rescue_repairable("one-copy");
    let copies = |dir: &std::path::Path| {
        std::fs::read_dir(dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".bak-preconvert")
            })
            .count()
    };
    // Left by earlier repairs, under the names they used to take.
    std::fs::write(dir.join("hydra.db.bak-preconvert-1"), b"old").unwrap();
    std::fs::write(dir.join("hydra.db.bak-preconvert-2"), b"old").unwrap();
    let (code, done) = rescue_json(&app, "POST", "/api/store/repair", Some(KEY)).await;
    assert_eq!(code, StatusCode::OK, "{done}");
    assert_eq!(copies(&dir), 2, "the oldest copy and the new one are kept");
    assert!(
        dir.join("hydra.db.bak-preconvert-1").exists(),
        "the copy from before any repair is kept"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn password_change_over(tag: &str) -> TestState {
    let hash = bcrypt::hash("old-password", 4).unwrap();
    state_from(
        tag,
        &format!("[daemon]\napi_key = \"{KEY}\"\n\n[auth]\nusername = \"admin\"\npassword_hash = \"{hash}\"\n"),
    )
}

async fn change_password(s: &AppState, ip: &str, body: serde_json::Value) -> StatusCode {
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/auth/password")
        .header("x-api-key", KEY)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    call(s, ip, req).await.status()
}

fn stored_accepts(s: &AppState, password: &str) -> bool {
    bcrypt::verify(password, &s.cfg().auth.password_hash).unwrap()
}

/// `old_password` is optional. Given and wrong, nothing changes; given and
/// right, or left out, the change goes through as it always did.
#[tokio::test]
async fn a_wrong_old_password_changes_nothing() {
    let s = password_change_over("oldpw-wrong");
    let code = change_password(
        &s,
        "10.0.0.7",
        serde_json::json!({"password": "new-password", "old_password": "nope"}),
    )
    .await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    assert!(
        stored_accepts(&s, "old-password"),
        "the old password still works"
    );
    assert!(!stored_accepts(&s, "new-password"));

    let code = change_password(
        &s,
        "10.0.0.7",
        serde_json::json!({"password": "new-password", "old_password": ""}),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::FORBIDDEN,
        "an empty old password is a wrong one"
    );
    assert!(stored_accepts(&s, "old-password"));
}

#[tokio::test]
async fn the_right_old_password_or_none_lets_the_change_through() {
    let s = password_change_over("oldpw-right");
    let code = change_password(
        &s,
        "10.0.0.7",
        serde_json::json!({"password": "new-password", "old_password": "old-password"}),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert!(stored_accepts(&s, "new-password"));

    let s = password_change_over("oldpw-absent");
    let code = change_password(
        &s,
        "10.0.0.7",
        serde_json::json!({"password": "new-password"}),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::OK,
        "no old password: the behaviour is the one it was"
    );
    assert!(stored_accepts(&s, "new-password"));
}

/// A wrong old password is a failed login: five of them from one caller block
/// it on every route that counts, the login included, and a right one is
/// refused while it lasts.
#[tokio::test]
async fn a_wrong_old_password_counts_in_the_failed_login_limit() {
    let s = password_change_over("oldpw-limit");
    for _ in 0..5 {
        let code = change_password(
            &s,
            "10.0.0.7",
            serde_json::json!({"password": "new-password", "old_password": "nope"}),
        )
        .await;
        assert_eq!(code, StatusCode::FORBIDDEN);
    }
    let code = change_password(
        &s,
        "10.0.0.7",
        serde_json::json!({"password": "new-password", "old_password": "old-password"}),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::TOO_MANY_REQUESTS,
        "blocked, even with the right one"
    );
    assert!(stored_accepts(&s, "old-password"));
    let login = axum::http::Request::builder()
        .method("POST")
        .uri("/api/login")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            r#"{"username":"admin","password":"old-password"}"#,
        ))
        .unwrap();
    assert_eq!(
        call(&s, "10.0.0.7", login).await.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "the same limit as the login"
    );
    let code = change_password(
        &s,
        "10.0.0.8",
        serde_json::json!({"password": "new-password", "old_password": "old-password"}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "another caller is untouched");
}

fn rpc_post(uri: &str, headers: &[(&str, &str)]) -> axum::http::Request<axum::body::Body> {
    let mut b = axum::http::Request::builder()
        .method("POST")
        .uri(uri)
        .header("host", "hydra.lan:8199")
        // What a cross-site form can send: no JSON content type.
        .header("content-type", "text/plain");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(axum::body::Body::from(
        r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
    ))
    .unwrap()
}

/// `/mcp` answers to the key or the bearer token, never to the session cookie:
/// the cookie is set on every sign-in, a page of the same site can post a form
/// of any content type, and the tools write.
#[tokio::test]
async fn mcp_is_opened_by_the_key_or_a_bearer_and_never_by_the_cookie() {
    let s = state_from("mcp-cookie", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let cookie = cookie_of(&s.state);
    let go = |req| call(&s.state, "10.0.0.7", req);

    let r = go(rpc_post(
        "/mcp",
        &[("cookie", &cookie), ("origin", "http://hydra.lan:9999")],
    ))
    .await;
    assert_eq!(
        r.status(),
        StatusCode::UNAUTHORIZED,
        "a cookie from another origin"
    );
    let r = go(rpc_post("/mcp", &[("cookie", &cookie)])).await;
    assert_eq!(
        r.status(),
        StatusCode::UNAUTHORIZED,
        "a cookie from anywhere"
    );
    let r = go(rpc_post("/mcp", &[])).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    let r = go(rpc_post("/mcp", &[("x-api-key", KEY)])).await;
    assert_eq!(r.status(), StatusCode::OK, "the key");
    let bearer = format!("Bearer {KEY}");
    let r = go(rpc_post("/mcp", &[("authorization", &bearer)])).await;
    assert_eq!(r.status(), StatusCode::OK, "the bearer token");
    let r = go(rpc_post("/mcp", &[("authorization", "Bearer wrong")])).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = go(rpc_post(&format!("/mcp?apikey={KEY}"), &[])).await;
    assert_eq!(
        r.status(),
        StatusCode::UNAUTHORIZED,
        "the key in the address, option off"
    );

    let s = state_from(
        "mcp-query",
        &format!("[daemon]\napi_key = \"{KEY}\"\napi_key_in_query = true\n"),
    );
    let r = call(
        &s.state,
        "10.0.0.7",
        rpc_post(&format!("/mcp?apikey={KEY}"), &[]),
    )
    .await;
    assert_eq!(
        r.status(),
        StatusCode::OK,
        "the key in the address, option on"
    );
}

/// No open path takes a write on the strength of a session cookie alone,
/// from another origin or any. The open paths answer to a credential of their
/// own or to none; a cookie is not one of them.
///
/// Two exceptions, both harmless. `/api/v2/auth/logout` ends the sessions the
/// request carries and returns 200 whatever it carries; forging it only logs
/// the caller out of a session the forger could not use. `/api/v2/auth/login`
/// reads no cookie: it answers 200 with the body `Fails.` to credentials it
/// does not accept, as qBittorrent does, and the clients parse the body.
#[tokio::test]
async fn no_open_path_takes_a_write_on_a_cookie_alone() {
    const KNOWN_HARMLESS: [&str; 2] = ["/api/v2/auth/logout", "/api/v2/auth/login"];
    let s = state_from("open-cookie", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let cookie = cookie_of(&s.state);
    let mut paths: Vec<&str> = OPEN.to_vec();
    paths.push("/static/app.js");
    paths.push("/v5/");
    paths.push("/v5/index.html");
    let mut accepted = Vec::new();
    for path in paths {
        if KNOWN_HARMLESS.contains(&path) {
            continue;
        }
        for method in ["POST", "PUT", "PATCH", "DELETE"] {
            let b = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("host", "hydra.lan:8199")
                .header("origin", "http://hydra.lan:9999")
                .header("content-type", "text/plain")
                .header("cookie", &cookie);
            let req = b
                .body(axum::body::Body::from(
                    r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
                ))
                .unwrap();
            let r = call(&s.state, "10.0.0.7", req).await;
            if r.status().is_success() {
                accepted.push(format!("{method} {path} -> {}", r.status()));
            }
        }
    }
    assert!(
        accepted.is_empty(),
        "open paths that took a write on a cookie alone:\n{}",
        accepted.join("\n")
    );
}

/// HTTP/2 carries the host in `:authority` and may send no `host` header: the
/// request's own URI names it then.
#[tokio::test]
async fn the_uri_authority_stands_in_for_a_missing_host_header() {
    let s = state_from("origin-h2", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let cookie = cookie_of(&s.state);
    let h2 = |uri: &str, origin: &str| {
        axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header("origin", origin)
            .header("cookie", &cookie)
            .body(axum::body::Body::empty())
            .unwrap()
    };
    let r = call(
        &s.state,
        "10.0.0.7",
        h2("https://hydra.lan/api/hoard/pause-all", "https://hydra.lan"),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK, "the authority is the origin");
    let r = call(
        &s.state,
        "10.0.0.7",
        h2(
            "http://hydra.lan:8199/api/hoard/pause-all",
            "http://hydra.lan:8199",
        ),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    let r = call(
        &s.state,
        "10.0.0.7",
        h2(
            "http://hydra.lan:8199/api/hoard/pause-all",
            "http://evil.example",
        ),
    )
    .await;
    assert_eq!(
        r.status(),
        StatusCode::FORBIDDEN,
        "another origin is still refused"
    );
    let r = call(
        &s.state,
        "10.0.0.7",
        h2("/api/hoard/pause-all", "http://hydra.lan:8199"),
    )
    .await;
    assert_eq!(
        r.status(),
        StatusCode::FORBIDDEN,
        "no host and no authority: no match"
    );
}

/// A page of another origin cannot post to the login routes, so it cannot
/// spend the owner's failed attempts. Scripts, the *arr stack and our own page
/// behind a proxy that rewrites Host still log in.
#[tokio::test]
async fn another_origins_page_cannot_post_a_login() {
    let s = state_from("login-origin", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let post = |uri: &str, headers: &[(&str, &str)]| {
        let mut b = axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header("host", "hydra.lan:8199");
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        b.body(axum::body::Body::from(format!(
            "username=hydranos&password={KEY}"
        )))
        .unwrap()
    };
    let form = ("content-type", "application/x-www-form-urlencoded");
    let evil = ("origin", "https://evil.example");
    let st = &s.state;
    let status = move |req| async move { call(st, "10.0.0.7", req).await.status() };

    for path in ["/api/login", "/api/v2/auth/login"] {
        for headers in [
            vec![form, evil],
            vec![("content-type", "text/plain"), ("origin", "null")],
            vec![form, evil, ("sec-fetch-site", "cross-site")],
        ] {
            assert_eq!(
                status(post(path, &headers)).await,
                StatusCode::FORBIDDEN,
                "{path} {headers:?}"
            );
        }
    }
    for headers in [
        // No Origin: not a page.
        vec![form],
        vec![form, ("origin", "http://hydra.lan:8199")],
        // Our page, behind a proxy that rewrote Host.
        vec![form, evil, ("sec-fetch-site", "same-origin")],
        vec![form, evil, ("x-api-key", KEY)],
    ] {
        assert_eq!(
            status(post("/api/v2/auth/login", &headers)).await,
            StatusCode::OK,
            "{headers:?}"
        );
    }
    // The WebUI's own sign-in, JSON, reaches its handler.
    let json = ("content-type", "application/json");
    assert_ne!(
        status(post("/api/login", &[json, evil])).await,
        StatusCode::FORBIDDEN
    );
}

fn json_post(
    uri: &str,
    headers: &[(&str, &str)],
    body: serde_json::Value,
) -> axum::http::Request<axum::body::Body> {
    let mut b = axum::http::Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(axum::body::Body::from(body.to_string())).unwrap()
}

/// A session cookie, with no key, does not change the credentials: the
/// password takes the current one, and the settings route does not write the
/// key or the login. The key does both as before, and the cookie still edits
/// every other setting.
#[tokio::test]
async fn a_cookie_session_cannot_change_the_credentials_unasked() {
    let old = bcrypt::hash("old-password", 4).unwrap();
    let s = state_from(
        "cred-cookie",
        &format!(
            "[daemon]\napi_key = \"{KEY}\"\n\n[auth]\nusername = \"admin\"\npassword_hash = \"{old}\"\n"
        ),
    );
    let cookie = cookie_of(&s.state);
    let by_cookie = [("cookie", cookie.as_str())];
    let go = |req| call(&s.state, "10.0.0.7", req);

    // Password: no old password, no change.
    let r = go(json_post(
        "/api/auth/password",
        &by_cookie,
        serde_json::json!({"password": "attacker-password"}),
    ))
    .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert!(bcrypt::verify("old-password", &s.state.cfg().auth.password_hash).unwrap());

    // Settings: neither the key nor the login.
    for (section, key, value) in [
        ("daemon", "api_key", "attackers-own-key-0123456789abcdef"),
        ("auth", "username", "attacker"),
        ("auth", "password_hash", "x"),
    ] {
        let r = go(json_post(
            "/api/settings",
            &by_cookie,
            serde_json::json!({"changes": [{"section": section, "key": key, "value": value}]}),
        ))
        .await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "{section}.{key}");
    }
    // Rotation: a pending key is not handed to a cookie.
    let r = go(json_post(
        "/api/auth/api-key/rotate",
        &by_cookie,
        serde_json::json!({}),
    ))
    .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN, "rotate by cookie");
    assert_eq!(s.state.cfg().daemon.api_key, KEY);
    assert_eq!(s.state.cfg().auth.username, "admin");
    // The mask stands for "unchanged" and is not a change.
    let r = go(json_post(
        "/api/settings",
        &by_cookie,
        serde_json::json!({"changes": [{"section": "daemon", "key": "api_key", "value": "********"}]}),
    ))
    .await;
    assert_eq!(r.status(), StatusCode::OK);

    // With the current password, the cookie changes it.
    let r = go(json_post(
        "/api/auth/password",
        &by_cookie,
        serde_json::json!({"password": "new-password", "old_password": "old-password"}),
    ))
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(bcrypt::verify("new-password", &s.state.cfg().auth.password_hash).unwrap());

    // The key keeps both, without a password.
    let by_key = [("x-api-key", KEY)];
    let r = go(json_post(
        "/api/auth/password",
        &by_key,
        serde_json::json!({"password": "key-password"}),
    ))
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    let r = go(json_post(
        "/api/settings",
        &by_key,
        serde_json::json!({"changes": [{"section": "auth", "key": "username", "value": "root"}]}),
    ))
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(s.state.cfg().auth.username, "root");
    let r = go(json_post(
        "/api/auth/api-key/rotate",
        &by_key,
        serde_json::json!({}),
    ))
    .await;
    assert_eq!(r.status(), StatusCode::OK, "the key still rotates");
}

fn write_from(
    host: &str,
    origin: &str,
    headers: &[(&str, &str)],
    cookie: &str,
) -> axum::http::Request<axum::body::Body> {
    let mut b = axum::http::Request::builder()
        .method("POST")
        .uri("/api/hoard/pause-all")
        .header("host", host)
        .header("origin", origin)
        .header("cookie", cookie);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(axum::body::Body::empty()).unwrap()
}

/// The scheme of the page counts when the deployment's is known: what the
/// proxy forwards, or `public_url` when the request came to that very
/// authority. An http page does not pass for an https deployment. Unknown,
/// it is not looked at, and a default port, a trailing dot or capitals still
/// name the same host.
#[tokio::test]
async fn a_cookie_write_from_another_scheme_is_refused_when_the_scheme_is_known() {
    let s = state_from("origin-scheme", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let cookie = cookie_of(&s.state);
    let go = |req| call(&s.state, "10.0.0.7", req);
    let fwd = [
        ("x-forwarded-host", "hydra.example.net"),
        ("x-forwarded-proto", "https"),
    ];
    let r = go(write_from(
        "hydranos:8080",
        "http://hydra.example.net",
        &fwd,
        &cookie,
    ))
    .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN, "http page, https proxy");
    let r = go(write_from(
        "hydranos:8080",
        "https://hydra.example.net",
        &fwd,
        &cookie,
    ))
    .await;
    assert_eq!(r.status(), StatusCode::OK, "the proxy's own scheme");
    let r = go(write_from(
        "hydranos:8080",
        "https://hydra.example.net",
        &[
            ("x-forwarded-host", "hydra.example.net"),
            ("x-forwarded-proto", "http"),
        ],
        &cookie,
    ))
    .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN, "https page, http proxy");
    // No scheme known: as before.
    let r = go(write_from(
        "hydranos:8080",
        "http://hydra.example.net",
        &[("x-forwarded-host", "hydra.example.net")],
        &cookie,
    ))
    .await;
    assert_eq!(r.status(), StatusCode::OK, "scheme unknown");
    // Same host, written another way.
    let r = go(write_from("h:443", "HTTPS://H.", &[], &cookie)).await;
    assert_eq!(r.status(), StatusCode::OK, "case, trailing dot, port");

    let s = state_from(
        "origin-scheme-public",
        &format!(
            "[daemon]\napi_key = \"{KEY}\"\npublic_url = \"https://hydra.example.net:9443/\"\n"
        ),
    );
    let cookie = cookie_of(&s.state);
    let go = |req| call(&s.state, "10.0.0.7", req);
    let r = go(write_from(
        "hydra.example.net:9443",
        "http://hydra.example.net:9443",
        &[],
        &cookie,
    ))
    .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN, "public_url is https");
    let r = go(write_from(
        "hydra.example.net:9443",
        "https://hydra.example.net:9443",
        &[],
        &cookie,
    ))
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    // Reached by another name, the public scheme is not known to apply.
    let r = go(write_from(
        "hydranos:8080",
        "http://hydra.example.net:9443",
        &[],
        &cookie,
    ))
    .await;
    assert_eq!(r.status(), StatusCode::OK, "host is not public_url's");
}

async fn host_status(s: &AppState, host: &str, path: &str) -> StatusCode {
    let req = axum::http::Request::builder()
        .method("GET")
        .uri(path)
        .header("host", host)
        .header("x-api-key", KEY)
        .body(axum::body::Body::empty())
        .unwrap();
    call(s, "10.0.0.7", req).await.status()
}

/// A request is served only under a Host the daemon knows: by default an IP
/// literal, `localhost`, a name without a dot, `.local` `.lan` `.home.arpa`
/// `.internal` `.home` `.localdomain` `.ts.net`, the host of `public_url` and `[daemon] allowed_hosts`. The
/// open routes and the qBittorrent shim are judged like the rest, and the
/// refusal says what to add.
#[tokio::test]
async fn a_host_nobody_listed_is_refused_by_default() {
    let s = state_from(
        "hosts-default",
        &format!(
            "[daemon]\napi_key = \"{KEY}\"\nallowed_hosts = [\"Seed.Example.net\", \"seed2.example.net:9000\"]\npublic_url = \"https://hydra.example.net:9443/\"\n"
        ),
    );
    for host in [
        "192.0.2.10:8199",
        "192.0.2.10",
        "[2001:db8::1]:8199",
        "[2001:db8::1]",
        "localhost:8199",
        "LOCALHOST",
        "hydra-go:8199",
        "hydra-go.:8199",
        "Seedbox",
        "box.local",
        "box.lan:8199",
        "BOX.Home.Arpa",
        "box.internal.:8199",
        "nas.home",
        "NAS.Home.:8199",
        "box.localdomain",
        "seedbox.tail1234.ts.net",
        "Seedbox.Tail1234.TS.NET:8199",
        "hydra.example.net:9443",
        "seed.example.net",
        "SEED.example.net.:8199",
        "seed2.example.net:9000",
    ] {
        for path in ["/health", "/metrics", "/api/status", "/api/setup"] {
            assert_eq!(
                host_status(&s.state, host, path).await,
                StatusCode::OK,
                "{host} {path}"
            );
        }
    }
    for host in [
        "rebind.example.com",
        "rebind.example.com:8199",
        "REBIND.example.com.",
        "evil.com.",
        "seed2.example.net:1",
        "hydra.lan.evil.example",
        "lan.example",
        "xhome.arpa",
        "home.example.com",
        "evil.myhome",
        "evil.example.home.example.com",
        "ts.net.example.com",
        "evilts.net",
        "fritz.box.example.com",
        "xfritz.box",
        "nas.fritz.box",
        "nas.fritz.box.:8199",
        "evil.box",
        "localdomain.example.com",
    ] {
        for path in ["/health", "/metrics", "/api/status", "/api/setup"] {
            assert_eq!(
                host_status(&s.state, host, path).await,
                StatusCode::FORBIDDEN,
                "{host} {path}"
            );
        }
        for path in ["/api/login", "/api/v2/auth/login"] {
            let req = axum::http::Request::builder()
                .method("POST")
                .uri(path)
                .header("host", host)
                .header("content-type", "application/json")
                .body(axum::body::Body::from("{}"))
                .unwrap();
            assert_eq!(
                call(&s.state, "10.0.0.7", req).await.status(),
                StatusCode::FORBIDDEN,
                "{host} {path}"
            );
        }
    }
    // No list at all: the same rule, which is the default.
    let d = state_from("hosts-nolist", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    for host in ["hydra-go:8199", "192.0.2.10:8199", "box.lan", "localhost"] {
        assert_eq!(
            host_status(&d.state, host, "/health").await,
            StatusCode::OK,
            "{host}"
        );
    }
    for host in ["rebind.example.com", "evil.com.", "rebind.example.com:8199"] {
        for path in ["/health", "/metrics", "/api/login", "/api/v2/auth/login"] {
            assert_eq!(
                host_status(&d.state, host, path).await,
                StatusCode::FORBIDDEN,
                "no list: {host} {path}"
            );
        }
    }
    // The refusal names the host to add.
    let req = axum::http::Request::builder()
        .uri("/health")
        .header("host", "Rebind.Example.com:8199")
        .body(axum::body::Body::empty())
        .unwrap();
    let r = call(&s.state, "10.0.0.7", req).await;
    let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains(r#"allowed_hosts = [\"rebind.example.com\"]"#),
        "the refusal gives the line to write, as a list: {text}"
    );
    // No Host at all: as before.
    let req = axum::http::Request::builder()
        .uri("/health")
        .body(axum::body::Body::empty())
        .unwrap();
    assert_eq!(
        call(&s.state, "10.0.0.7", req).await.status(),
        StatusCode::OK
    );
}

/// One name written as a string, as the refusal's wording invited, is read
/// as a list of one: the daemon starts and answers under it.
#[tokio::test]
async fn one_allowed_host_written_as_a_string_is_a_list_of_one() {
    let cfg: Config = toml::from_str("[daemon]\nallowed_hosts = \"Hydra.Example.net\"\n")
        .expect("a single string is accepted");
    assert_eq!(
        cfg.daemon.allowed_hosts,
        vec!["Hydra.Example.net".to_string()]
    );
    let s = state_from(
        "hosts-one-string",
        &format!("[daemon]\napi_key = \"{KEY}\"\nallowed_hosts = \"hydra.example.net\"\n"),
    );
    assert_eq!(
        host_status(&s.state, "hydra.example.net", "/health").await,
        StatusCode::OK
    );
    assert_eq!(
        host_status(&s.state, "rebind.example.com", "/health").await,
        StatusCode::FORBIDDEN
    );
    let cfg: Config =
        toml::from_str("[daemon]\nallowed_hosts = [\"a.example.net\", \"b.example.net\"]\n")
            .unwrap();
    assert_eq!(cfg.daemon.allowed_hosts.len(), 2);
    assert!(toml::from_str::<Config>("[daemon]\nallowed_hosts = 3\n").is_err());
}

/// The startup screen and the rescue screen answer under the same rule.
#[tokio::test]
async fn the_startup_and_rescue_surfaces_judge_the_host_too() {
    let cfg: Config =
        toml::from_str("[daemon]\nallowed_hosts = [\"hydra.example.net\"]\n").unwrap();
    let policy = HostPolicy::of(&cfg);
    let app = with_host_policy(
        Router::new().route("/health", get(|| async { "ok" })),
        policy,
        || true,
    );
    for (host, want) in [
        ("hydra-go:8199", StatusCode::OK),
        ("hydra.example.net", StatusCode::OK),
        ("rebind.example.com", StatusCode::FORBIDDEN),
    ] {
        let req = axum::http::Request::builder()
            .uri("/health")
            .header("host", host)
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            want,
            "{host}"
        );
    }
}

/// One warning at start when the API is on plain HTTP beyond this machine and
/// leaves `/metrics` or the detail of `/health` public; none when it is
/// loopback only, behind an https address, or both are behind the key.
#[test]
fn the_exposure_warning_names_what_is_public() {
    let cfg = |toml: &str| toml::from_str::<Config>(toml).unwrap();
    assert!(
        exposure_warning(&cfg("")).is_none(),
        "default: both behind the key"
    );
    let w = exposure_warning(&cfg(
        "[daemon]\nmetrics_require_key = false\nhealth_detail_requires_key = false\n",
    ))
    .expect("both opened by hand");
    assert!(w.contains("/metrics") && w.contains("/health"), "{w}");
    let w = exposure_warning(&cfg("[daemon]\nmetrics_require_key = false\n")).unwrap();
    assert!(w.contains("/metrics") && !w.contains("/health"), "{w}");
    assert!(exposure_warning(&cfg(
        "[daemon]\nmetrics_require_key = true\nhealth_detail_requires_key = true\n"
    ))
    .is_none());
    let open = "metrics_require_key = false\nhealth_detail_requires_key = false\n";
    assert!(
        exposure_warning(&cfg(&format!("[daemon]\napi_host = \"127.0.0.1\"\n{open}"))).is_none()
    );
    assert!(
        exposure_warning(&cfg(&format!("[daemon]\napi_host = \"localhost\"\n{open}"))).is_none()
    );
    assert!(exposure_warning(&cfg(&format!("[daemon]\napi_host = \"::1\"\n{open}"))).is_none());
    assert!(exposure_warning(&cfg(&format!(
        "[daemon]\npublic_url = \"https://h.example.net\"\n{open}"
    )))
    .is_none());
    assert!(exposure_warning(&cfg(&format!(
        "[daemon]\napi_host = \"192.0.2.10\"\n{open}"
    )))
    .is_some());
}

/// By default `/health` without the key is the status word and the version
/// (what a Docker healthcheck and the installer read), `/metrics` is refused,
/// and the key brings both back in full; `Daemon::default()` and an empty
/// config say the same.
#[tokio::test]
async fn health_detail_and_metrics_want_the_key_by_default() {
    assert!(Config::default().daemon.metrics_needs_key());
    assert!(Config::default().daemon.health_detail_needs_key());
    let empty: Config = toml::from_str("").unwrap();
    assert!(empty.daemon.metrics_needs_key() && empty.daemon.health_detail_needs_key());
    let open: Config = toml::from_str(
        "[daemon]\nmetrics_require_key = false\nhealth_detail_requires_key = false\n",
    )
    .unwrap();
    assert!(!open.daemon.metrics_needs_key() && !open.daemon.health_detail_needs_key());

    let s = state_from("d69-default", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let get = |path: &'static str, key: bool| {
        let mut b = axum::http::Request::builder().uri(path);
        if key {
            b = b.header("x-api-key", KEY);
        }
        b.body(axum::body::Body::empty()).unwrap()
    };
    let r = call(&s.state, "10.0.0.7", get("/health", false)).await;
    assert_eq!(r.status(), StatusCode::OK);
    let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["status", "version"], "{v}");

    let r = call(&s.state, "10.0.0.7", get("/health", true)).await;
    let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    for k in ["uptime", "checks", "problems"] {
        assert!(v.get(k).is_some(), "{k} comes with the key: {v}");
    }

    let r = call(&s.state, "10.0.0.7", get("/metrics", false)).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = call(&s.state, "10.0.0.7", get("/metrics", true)).await;
    assert_eq!(r.status(), StatusCode::OK);
}

/// `tls_cert` and `tls_key` are read from `[daemon]`; with both set the API
/// is https (no plain-HTTP warning, a Secure session cookie), and with neither
/// it is http as before.
#[test]
fn the_tls_settings_are_read_from_the_daemon_section() {
    let none: Config = toml::from_str("").unwrap();
    assert!(!none.daemon.tls_enabled());
    let one: Config = toml::from_str("[daemon]\ntls_cert = \"/c/cert.pem\"\n").unwrap();
    assert!(!one.daemon.tls_enabled());
    let both: Config =
        toml::from_str("[daemon]\ntls_cert = \"/c/cert.pem\"\ntls_key = \"/c/key.pem\"\n").unwrap();
    assert!(both.daemon.tls_enabled());
    let open = "metrics_require_key = false\nhealth_detail_requires_key = false\n";
    let plain: Config = toml::from_str(&format!("[daemon]\n{open}")).unwrap();
    assert!(exposure_warning(&plain).is_some());
    let tls: Config = toml::from_str(&format!(
        "[daemon]\n{open}tls_cert = \"/c/cert.pem\"\ntls_key = \"/c/key.pem\"\n"
    ))
    .unwrap();
    assert!(exposure_warning(&tls).is_none());
}

/// A session cookie does not set the key under another spelling of its name:
/// the editor finds a key quoted or padded, so the refusal reads it the same.
#[tokio::test]
async fn a_cookie_does_not_set_the_key_however_its_name_is_written() {
    for (i, name) in [
        "\"api_key\"",
        "'api_key'",
        " api_key ",
        "\" api_key \"",
        "\"'api_key'\"",
        "\"\"api_key\"\"",
    ]
    .into_iter()
    .enumerate()
    {
        let s = state_from(
            &format!("cookie-key-name-{i}"),
            &format!("[daemon]\napi_key = \"{KEY}\"\n"),
        );
        let cookie = cookie_of(&s.state);
        let r = call(
            &s.state,
            "10.0.0.7",
            json_post(
                "/api/settings",
                &[("cookie", cookie.as_str())],
                serde_json::json!({"changes": [{
                    "section": "daemon", "key": name,
                    "value": "another-key-0123456789abcdef012345",
                }]}),
            ),
        )
        .await;
        assert_eq!(
            s.state.cfg().daemon.api_key,
            KEY,
            "the key was replaced by {name:?}"
        );
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "{name:?}");
    }
}

/// The same with the key written as a dotted name at the top of the file, and
/// for the account: what counts is what the edited file would say.
#[tokio::test]
async fn a_cookie_does_not_set_a_credential_written_as_a_dotted_key() {
    let s = state_from(
        "cookie-key-dotted",
        &format!("daemon.api_key = \"{KEY}\"\nauth.username = \"admin\"\n"),
    );
    let cookie = cookie_of(&s.state);
    for (key, value) in [
        ("daemon.api_key", "another-key-0123456789abcdef012345"),
        ("auth.username", "someone"),
    ] {
        let r = call(
            &s.state,
            "10.0.0.7",
            json_post(
                "/api/settings",
                &[("cookie", cookie.as_str())],
                serde_json::json!({"changes": [{"section": "", "key": key, "value": value}]}),
            ),
        )
        .await;
        assert_eq!(s.state.cfg().daemon.api_key, KEY);
        assert_eq!(s.state.cfg().auth.username, "admin");
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "{key}");
    }
}

/// A qBittorrent request authenticated by `Cookie` headers alone.
fn by_cookie(
    method: &str,
    uri: &str,
    cookies: &[&str],
    extra: &[(&str, &str)],
    form: &str,
) -> axum::http::Request<axum::body::Body> {
    let mut b = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/x-www-form-urlencoded");
    for cookie in cookies {
        b = b.header("cookie", *cookie);
    }
    for (name, value) in extra {
        b = b.header(*name, *value);
    }
    b.body(axum::body::Body::from(form.to_string())).unwrap()
}

async fn listing_status(s: &TestState, cookies: &[&str]) -> StatusCode {
    let req = by_cookie("GET", "/api/v2/torrents/info", cookies, &[], "");
    call(&s.state, "10.0.0.7", req).await.status()
}

/// `n` `SID` pairs that name no session.
fn dead_sids(n: usize) -> String {
    (0..n).map(|i| format!("SID=dead{i}; ")).collect()
}

/// A client that logs in again may send its expired `SID` next to the new one,
/// in either order, in one `Cookie` header or in two.
#[tokio::test]
async fn any_live_sid_cookie_authorises_whatever_comes_before_it() {
    let s = state_from("sid-any", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let live = cookie_of(&s.state);
    for cookies in [
        vec![format!("SID=expired; {live}")],
        vec![format!("{live}; SID=expired")],
        vec!["SID=expired".to_string(), live.clone()],
        vec![live.clone(), "SID=expired".to_string()],
    ] {
        let headers: Vec<&str> = cookies.iter().map(String::as_str).collect();
        assert_eq!(
            listing_status(&s, &headers).await,
            StatusCode::OK,
            "{headers:?}"
        );
    }
}

/// Only so many `SID` cookies of one request are tried: 16.
#[tokio::test]
async fn dead_sid_cookies_are_refused_and_only_sixteen_are_tried() {
    let s = state_from("sid-cap", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let live = cookie_of(&s.state);
    assert_eq!(
        listing_status(&s, &["SID=expired; SID=older"]).await,
        StatusCode::FORBIDDEN
    );
    let last_tried = format!("{}{live}", dead_sids(15));
    assert_eq!(listing_status(&s, &[&last_tried]).await, StatusCode::OK);
    let one_too_many = format!("{}{live}", dead_sids(16));
    assert_eq!(
        listing_status(&s, &[&one_too_many]).await,
        StatusCode::FORBIDDEN
    );
    // The cap is per request, not per header.
    assert_eq!(
        listing_status(&s, &[&dead_sids(16), &live]).await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn logout_ends_every_sid_the_request_carries() {
    let s = state_from("sid-logout", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let (first, second) = (cookie_of(&s.state), cookie_of(&s.state));
    let both = format!("SID=expired; {first}");
    let req = by_cookie("POST", "/api/v2/auth/logout", &[&both, &second], &[], "");
    assert_eq!(
        call(&s.state, "10.0.0.7", req).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        listing_status(&s, &[&first]).await,
        StatusCode::FORBIDDEN,
        "the first session"
    );
    assert_eq!(
        listing_status(&s, &[&second]).await,
        StatusCode::FORBIDDEN,
        "the second session"
    );
}

/// Trying every `SID` leaves the origin rule of cookie writes as it was.
#[tokio::test]
async fn a_cookie_write_from_another_origin_is_refused_with_two_sids() {
    let s = state_from("sid-origin", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let cookies = format!("SID=expired; {}", cookie_of(&s.state));
    let write = |origin: &str| {
        by_cookie(
            "POST",
            "/api/v2/torrents/createCategory",
            &[&cookies],
            &[("host", "hydra.lan:8199"), ("origin", origin)],
            "category=films",
        )
    };
    let r = call(&s.state, "10.0.0.7", write("http://hydra.lan:8199")).await;
    assert_eq!(r.status(), StatusCode::OK, "our own page");
    let r = call(&s.state, "10.0.0.7", write("http://hydra.lan:9999")).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let body = axum::body::to_bytes(r.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(
        String::from_utf8_lossy(&body).contains("cross-origin"),
        "{body:?}"
    );
}
