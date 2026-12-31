use super::testing::*;
use super::*;

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn st(tag: &str) -> TestState {
    state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"))
}

/// A throwaway Hydra on a real loopback port. Bound to :0 so tests never
/// collide, and shut down with the test.
struct FakeNode {
    url: String,
    _shutdown: tokio::sync::oneshot::Sender<()>,
}

async fn fake_node() -> FakeNode {
    use axum::routing::get;
    let app = axum::Router::new()
        .route(
            "/api/status",
            get(|| async {
                Json(serde_json::json!({
                    "version": "4.27.0",
                    "engines": [{"id": "race"}, {"id": "hoard"}],
                    "hoard": {"total_torrents": 10},
                    "race": {"torrents": 2}
                }))
            }),
        )
        .route(
            "/api/engines",
            get(|| async { Json(serde_json::json!([])) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
    });
    // Declared by IP rather than 127.0.0.1: the loopback guard refuses
    // that spelling on purpose, and this fixture is about the rest.
    FakeNode {
        url: format!("http://{addr}"),
        _shutdown: tx,
    }
}

/// ⭐⭐ A node URL is used for TWO things: this process probes it, AND the
/// operator's browser is redirected to it. A loopback satisfies the first
/// and can never satisfy the second -- it would send the browser to its
/// own machine. Reported from the bench, where `127.0.0.1:8499` probed
/// green and opened nothing.
#[tokio::test]
async fn a_node_declared_on_loopback_is_refused() {
    let s = st("node-loopback");
    for url in [
        "http://127.0.0.1:8499",
        "http://localhost:8499",
        "http://[::1]:8499",
    ] {
        let resp = super::post_node(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            serde_json::json!({"name": "x", "url": url, "api_key": "k"}).to_string(),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "{url} must be refused as loopback"
        );
    }
}

/// The loopback is refused however the address is written: an IPv6 form of
/// an IPv4 address names the same place as the IPv4 one, at declaration and
/// at registration alike.
#[tokio::test]
async fn a_loopback_written_as_ipv6_is_refused_at_declaration_and_registration() {
    let s = st("node-loopback-v6");
    let (token, _) = s
        .state
        .store
        .lock()
        .unwrap()
        .create_enrol_token(600)
        .unwrap();
    // A fingerprint goes with https only: each address is otherwise valid.
    let node_body = |url: &str, token: Option<&str>| {
        let mut b = serde_json::json!({"name": "x", "url": url, "api_key": "k"});
        if url.starts_with("https://") {
            b["fingerprint"] = "aa".repeat(32).into();
        }
        if let Some(t) = token {
            b["token"] = t.into();
        }
        b
    };
    for url in [
        "http://[::ffff:127.0.0.1]:8499",
        "https://[::ffff:7f00:1]:8499",
        "https://[0:0:0:0:0:ffff:127.0.0.9]:8499",
    ] {
        let resp = super::post_node(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            node_body(url, None).to_string(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{url}");
        let v = body_json(resp).await;
        assert!(
            v["error"].as_str().unwrap_or_default().contains("loopback"),
            "{url} declared: {v}"
        );
        let resp = super::post_node_register(
            State(s.state.clone()),
            keyed(KEY),
            node_body(url, Some(&token)).to_string(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{url}");
        let v = body_json(resp).await;
        assert!(
            v["error"].as_str().unwrap_or_default().contains("loopback"),
            "{url} registered: {v}"
        );
    }
}

/// A node needs a name and a URL; neither is optional.
#[tokio::test]
async fn a_node_without_a_name_or_a_url_is_refused() {
    let s = st("node-incomplete");
    for body in [
        serde_json::json!({"url": "http://10.0.0.5:8199"}),
        serde_json::json!({"name": "node-a"}),
        serde_json::json!({"name": "  ", "url": "http://10.0.0.5:8199"}),
        serde_json::json!({}),
    ] {
        let resp = super::post_node(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            body.to_string(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "got {body}");
    }
}

/// A body that is not JSON is a bad request, not a node named "".
#[tokio::test]
async fn a_node_body_that_is_not_json_is_refused() {
    let s = st("node-junk");
    let resp = super::post_node(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        "{not json".to_string(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// A declared node is stored and then listed, with its key kept
/// server-side rather than echoed back into the page.
/// ⚠️ `post_node` PROBES before it stores, and the loopback guard forbids
/// declaring a fixture server on 127.0.0.1 -- the two together mean the
/// HTTP add path cannot be driven from a test on this machine. The storage
/// and listing behind it can, so that is what is exercised here.
fn declare(s: &TestState, name: &str, url: &str, api_key: &str) {
    let store = s.store.lock().unwrap();
    store
        .put_node(&crate::store::Node {
            name: name.into(),
            url: url.into(),
            api_key: api_key.into(),
            enabled: true,
            added_at: 1_700_000_000,
            fingerprint: String::new(),
        })
        .expect("stored");
}

#[tokio::test]
async fn a_declared_node_is_stored_and_listed() {
    let s = st("node-store");
    declare(&s, "node-a", "http://10.0.0.5:8199", "the-remote-key");

    let listed =
        body_json(super::get_nodes(State(s.state.clone()), RawQuery(None), keyed(KEY)).await).await;
    let text = listed.to_string();
    assert!(text.contains("node-a"), "the node is listed: {listed}");
    assert!(
        !text.contains("the-remote-key"),
        "⚠️ the remote's key must not be served back to a browser: {listed}"
    );
}

/// ⭐ A node is PROBED before it is stored: declaring one that does not
/// answer is refused rather than saved as a row that will never work.
#[tokio::test]
async fn a_node_that_does_not_answer_is_not_stored() {
    let s = st("node-unreachable");
    let resp = super::post_node(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        serde_json::json!({
            "name": "ghost", "url": "http://10.255.255.1:9", "api_key": "k"
        })
        .to_string(),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "an unreachable node is refused"
    );

    let listed =
        body_json(super::get_nodes(State(s.state.clone()), RawQuery(None), keyed(KEY)).await).await;
    assert!(
        !listed.to_string().contains("ghost"),
        "and nothing was stored: {listed}"
    );
}

/// The probe route refuses a loopback address as `post_node` does: it is not
/// a way to read the host's own services. (A node that answers is covered by
/// `nodes::relay_tests`, which probes real servers.)
#[tokio::test]
async fn testing_a_node_on_loopback_is_refused_and_nothing_is_probed() {
    let s = st("node-test-loopback");
    let node = fake_node().await;
    for url in [
        node.url.clone(),
        "http://localhost:8499".to_string(),
        "http://[::1]:8499".to_string(),
    ] {
        let resp = super::post_node_test(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            serde_json::json!({"url": url, "api_key": "k"}).to_string(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{url}");
        let body = body_json(resp).await;
        assert!(
            body["error"].as_str().unwrap_or("").contains("loopback"),
            "{body}"
        );
    }
}

/// ⭐ A node that cannot be used must render as down rather than take the
/// page with it: the test never fails, an error IS the answer. Over plain
/// http:// nothing is even sent (a node that does not answer is `probe`'s
/// own test).
#[tokio::test]
async fn testing_a_node_over_cleartext_reports_it_offline_and_says_why() {
    let s = st("node-test-cleartext");
    let resp = super::post_node_test(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        serde_json::json!({"url": "http://10.255.255.1:9", "api_key": "k"}).to_string(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body["online"], false, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("cleartext"),
        "{body}"
    );
}

/// Deleting a node that was declared removes it; deleting one that was not
/// says so rather than reporting success.
#[tokio::test]
async fn a_node_can_be_deleted_and_deleting_an_unknown_one_is_reported() {
    let s = st("node-delete");
    declare(&s, "node-a", "http://10.0.0.5:8199", "k");

    let gone = super::delete_node(
        State(s.state.clone()),
        axum::extract::Path("node-a".to_string()),
        RawQuery(None),
        keyed(KEY),
    )
    .await;
    assert!(gone.status().is_success(), "got {:?}", gone.status());

    let again = super::delete_node(
        State(s.state.clone()),
        axum::extract::Path("node-a".to_string()),
        RawQuery(None),
        keyed(KEY),
    )
    .await;
    assert!(
        !again.status().is_success(),
        "a node that is not there cannot have been deleted: {:?}",
        again.status()
    );
}

/// ⭐ Enrolment mints a ONE-TIME token and the command that spends it. The
/// direction matters: the new machine registers ITSELF, so this Hydra
/// never holds a credential for another host.
#[tokio::test]
async fn enrolment_mints_a_token_and_the_command_to_spend_it() {
    let s = st("node-enrol");
    let mut h = keyed(KEY);
    h.insert(axum::http::header::HOST, "10.0.0.2:8199".parse().unwrap());
    let resp = super::post_node_enrol(State(s.state.clone()), RawQuery(None), h).await;
    assert!(resp.status().is_success(), "got {:?}", resp.status());
    let body = body_json(resp).await;
    let command = body["command"].as_str().unwrap_or_default();
    let token = command
        .split("HYDRANOS_ENROL_TOKEN=")
        .nth(1)
        .and_then(|t| t.split_whitespace().next())
        .unwrap_or_default();
    assert!(token.len() >= 32, "the command carries a token: {body}");
}

/// The command checks the script against the hash of the one this binary
/// serves before running it: a script swapped on the way is never run.
#[tokio::test]
async fn the_enrol_command_runs_only_the_script_it_was_given() {
    use sha2::{Digest, Sha256};
    let s = st("node-enrol-pin");
    let mut h = keyed(KEY);
    h.insert(axum::http::header::HOST, "10.0.0.2:8199".parse().unwrap());
    let resp = super::post_node_enrol(State(s.state.clone()), RawQuery(None), h).await;
    let cmd = body_json(resp).await["command"]
        .as_str()
        .unwrap()
        .to_string();
    let sha: String = typhon_engine::torrent::hex_encode_bytes(&Sha256::digest(
        include_str!("../../../install.sh").as_bytes(),
    ));
    assert!(
        !cmd.contains("install.sh |"),
        "the download is not piped into a shell: {cmd}"
    );
    assert!(
        cmd.contains(&format!("{sha}  ")),
        "the command pins the served script: {cmd}"
    );
    let check = cmd
        .find("sha256sum -c")
        .expect("the command checks the hash");
    let run = cmd
        .find("sh hydranos-enrol.sh")
        .expect("the command runs the checked file");
    assert!(check < run, "checked before it runs: {cmd}");
}

/// The token must not be an argument of the long-lived install shell: the
/// process table shows arguments to every local user. It travels in the
/// environment of that one command instead.
#[tokio::test]
async fn the_enrol_command_keeps_the_token_off_the_command_line() {
    let s = st("node-enrol-argv");
    let mut h = keyed(KEY);
    h.insert(axum::http::header::HOST, "10.0.0.2:8199".parse().unwrap());
    let resp = super::post_node_enrol(State(s.state.clone()), RawQuery(None), h).await;
    let body = body_json(resp).await;
    let token = body["token"].as_str().unwrap().to_string();
    let cmd = body["command"].as_str().unwrap().to_string();
    assert!(!cmd.contains("--token"), "no --token argument: {cmd}");
    let run = cmd.find("sh hydranos-enrol.sh").expect("runs the script");
    let (before, after) = cmd.split_at(run);
    assert!(
        before.ends_with(&format!("HYDRANOS_ENROL_TOKEN={token} ")),
        "the token is in the environment of the install shell: {cmd}"
    );
    assert!(
        !after.contains(&token),
        "the token is not an argument of the install shell: {cmd}"
    );
}

/// The enrolment command names the release to install, this controller's own:
/// the version /health answers travels unauthenticated, the command is checked
/// by the same hand that checks the script's hash.
#[tokio::test]
async fn the_enrol_command_pins_the_controller_release() {
    let mut h = keyed(KEY);
    h.insert(axum::http::header::HOST, "10.0.0.2:8199".parse().unwrap());
    let s = st("node-enrol-pin");
    let cmd = body_json(super::post_node_enrol(State(s.state.clone()), RawQuery(None), h).await)
        .await["command"]
        .as_str()
        .unwrap()
        .to_string();
    let pin = format!("HYDRANOS_VERSION_PIN=v{} ", super::HYDRANOS_VERSION);
    let (before, _) = cmd
        .split_once("sh hydranos-enrol.sh")
        .expect("the command runs the script");
    assert!(
        before.contains(&pin),
        "the release is pinned in the install shell's environment: {cmd}"
    );
}

/// `[daemon] public_url` is the base of the enrolment command when set;
/// empty (the default), the caller's `Host` header is, as before.
#[tokio::test]
async fn the_enrol_command_uses_the_public_url_when_one_is_set() {
    let mut h = keyed(KEY);
    h.insert(axum::http::header::HOST, "10.0.0.2:8199".parse().unwrap());

    let s = st("node-enrol-host");
    let cmd =
        body_json(super::post_node_enrol(State(s.state.clone()), RawQuery(None), h.clone()).await)
            .await["command"]
            .as_str()
            .unwrap()
            .to_string();
    assert!(
        cmd.contains("http://10.0.0.2:8199/install.sh"),
        "the default follows Host: {cmd}"
    );

    for (configured, base) in [
        (
            "https://hydra.example.net:9443",
            "https://hydra.example.net:9443",
        ),
        (
            "https://hydra.example.net/hydra/",
            "https://hydra.example.net/hydra",
        ),
        ("hydra.example.net:8199", "http://hydra.example.net:8199"),
    ] {
        let s = state_from(
            "node-enrol-public",
            &format!("[daemon]\napi_key = \"{KEY}\"\npublic_url = \"{configured}\"\n"),
        );
        let cmd = body_json(
            super::post_node_enrol(State(s.state.clone()), RawQuery(None), h.clone()).await,
        )
        .await["command"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            cmd.contains(&format!("curl -fsSL {base}/install.sh ")),
            "{configured}: {cmd}"
        );
        assert!(
            cmd.ends_with(&format!("--register-to {base}")),
            "{configured}: {cmd}"
        );
        assert!(
            !cmd.contains("10.0.0.2"),
            "the caller's Host is not used: {cmd}"
        );
    }
}

/// Registering with a token nobody minted is refused: the token is the
/// whole of the authorisation.
#[tokio::test]
async fn registering_with_a_token_that_was_never_minted_is_refused() {
    let s = st("node-register");
    let resp = super::post_node_register(
        State(s.state.clone()),
        keyed(KEY),
        serde_json::json!({
            "token": "never-minted",
            "name": "newbie",
            "url": "https://10.0.0.9:8199",
            "fingerprint": "ab".repeat(32)
        })
        .to_string(),
    )
    .await;
    let status = resp.status();
    let body = body_json(resp).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("token"),
        "refused for its token: {body}"
    );
}

/// The network the register tests declare their nodes on, listed in
/// `node_trusted_networks` the way a LAN's owner would.
fn trust_test_lan() {
    trust_networks(&["10.0.0.0/24"]);
}

/// Add to the trusted networks. Tests run in parallel and share the setting,
/// so it only grows: no test loses the LAN it relies on.
fn trust_networks(extra: &[&str]) {
    use typhon_engine::peer::proxy_protocol::Cidr;
    static LISTED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let mut listed = LISTED.lock().unwrap();
    for c in extra {
        if !listed.iter().any(|l| l == c) {
            listed.push((*c).to_string());
        }
    }
    crate::nodes::set_trusted_networks(listed.iter().map(|c| Cidr::parse(c).unwrap()).collect());
}

async fn register_status(s: &super::AppState, token: &str, name: &str) -> StatusCode {
    trust_test_lan();
    super::post_node_register(
        State(s.clone()),
        keyed(KEY),
        serde_json::json!({"token": token, "name": name, "url": "http://10.0.0.9:8199"})
            .to_string(),
    )
    .await
    .status()
}

fn put_test_node(s: &super::AppState, name: &str) {
    let node = crate::store::Node {
        name: name.into(),
        url: "http://10.0.0.5:8199".into(),
        api_key: String::new(),
        enabled: true,
        added_at: 0,
        fingerprint: String::new(),
    };
    s.store.lock().unwrap().put_node(&node).unwrap();
}

/// Whether a name is taken is told to the holder of a live token only:
/// without one the answer is the same whatever the name.
#[tokio::test]
async fn a_bad_token_learns_nothing_about_node_names() {
    let s = st("node-register-names");
    put_test_node(&s.state, "taken");
    assert_eq!(
        register_status(&s.state, "never-minted", "taken").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        register_status(&s.state, "never-minted", "free").await,
        StatusCode::UNAUTHORIZED
    );
}

/// A live token with a name already taken is refused without being spent:
/// the operator does not have to mint another to try `--name`.
#[tokio::test]
async fn a_taken_name_does_not_spend_a_live_token() {
    let s = st("node-register-keep");
    put_test_node(&s.state, "taken");
    let (token, _) = s
        .state
        .store
        .lock()
        .unwrap()
        .create_enrol_token(600)
        .unwrap();
    assert_eq!(
        register_status(&s.state, &token, "taken").await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        register_status(&s.state, &token, "fresh").await,
        StatusCode::OK
    );
    assert_eq!(
        register_status(&s.state, &token, "other").await,
        StatusCode::UNAUTHORIZED,
        "spent by the one that worked"
    );
}

/// ⭐ A node may not register itself at a loopback address either -- the
/// same reason as a declared one, checked on the other door.
#[tokio::test]
async fn a_node_cannot_register_itself_on_loopback() {
    let s = st("node-register-loop");
    let resp = super::post_node_register(
        State(s.state.clone()),
        keyed(KEY),
        serde_json::json!({
            "token": "whatever",
            "name": "newbie",
            "url": "http://127.0.0.1:8199"
        })
        .to_string(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// A name with a path separator would escape whatever it keys; refused.
#[tokio::test]
async fn a_node_name_cannot_contain_a_path() {
    let s = st("node-name");
    for name in ["../etc", "a/b"] {
        let resp = super::post_node_register(
            State(s.state.clone()),
            keyed(KEY),
            serde_json::json!({
                "token": "t", "name": name, "url": "http://10.0.0.9:8199"
            })
            .to_string(),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "{name} must be refused"
        );
    }
}

/// Opening a node that was never declared cannot redirect anywhere.
#[tokio::test]
async fn opening_a_node_that_does_not_exist_is_refused() {
    let s = st("node-open");
    let resp = super::get_node_open(
        State(s.state.clone()),
        axum::extract::Path("nobody".to_string()),
        RawQuery(None),
        keyed(KEY),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

/// The install script is served so a new machine can bootstrap itself. It
/// must come back as something runnable, not an empty body.
#[tokio::test]
async fn the_install_script_is_served() {
    let resp = super::get_install_script().await;
    assert!(resp.status().is_success());
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    assert!(
        !bytes.is_empty(),
        "an empty install script installs nothing"
    );
}

/// A node that registers itself at a plain http:// address no one vouches for
/// is refused with the reason, and the token it came with is not spent; the
/// same address accepted once its network is in `node_trusted_networks`.
#[tokio::test]
async fn register_over_cleartext_http_is_refused_before_the_token_is_spent() {
    trust_test_lan();
    let s = st("node-register-clear");
    let (token, _) = s
        .state
        .store
        .lock()
        .unwrap()
        .create_enrol_token(600)
        .unwrap();
    let register = |url: &'static str| {
        let state = s.state.clone();
        let token = token.clone();
        async move {
            let resp = super::post_node_register(
                State(state),
                keyed(KEY),
                serde_json::json!({"token": token, "name": "lan", "url": url, "api_key": "k"})
                    .to_string(),
            )
            .await;
            let status = resp.status();
            (status, body_json(resp).await)
        }
    };
    let (status, v) = register("http://203.0.113.77:8199").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    let why = v["error"].as_str().unwrap_or_default();
    assert!(
        why.contains("https") && why.contains("node_trusted_networks"),
        "{v}"
    );
    assert!(s.state.store.lock().unwrap().node("lan").unwrap().is_none());
    assert!(
        s.state
            .store
            .lock()
            .unwrap()
            .enrol_token_is_live(&token)
            .unwrap(),
        "the refusal must not spend the token"
    );
    // The network listed by the operator: the same registration goes through.
    trust_networks(&["203.0.113.0/24"]);
    let (status, v) = register("http://203.0.113.77:8199").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(s.state.store.lock().unwrap().node("lan").unwrap().is_some());
}

fn pinned_node(name: &str, url: &str, fingerprint: &str) -> crate::store::Node {
    crate::store::Node {
        name: name.into(),
        url: url.into(),
        api_key: "k".into(),
        enabled: true,
        added_at: 0,
        fingerprint: fingerprint.into(),
    }
}

async fn register_json(
    s: &super::AppState,
    token: &str,
    name: &str,
    url: &str,
    fingerprint: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut body = serde_json::json!({"token": token, "name": name, "url": url, "api_key": "k"});
    if let Some(f) = fingerprint {
        body["fingerprint"] = f.into();
    }
    let resp = super::post_node_register(State(s.clone()), keyed(KEY), body.to_string()).await;
    let status = resp.status();
    (status, body_json(resp).await)
}

/// ⭐ A node on a LAN enrols over https with the fingerprint of its
/// certificate: it is accepted at a plain private address, stored with the
/// fingerprint (colons and case normalised), and the answer says which
/// fingerprint the controller recorded.
#[tokio::test]
async fn a_lan_node_enrols_over_https_with_its_fingerprint() {
    let s = st("node-register-https");
    let (token, _) = s
        .state
        .store
        .lock()
        .unwrap()
        .create_enrol_token(600)
        .unwrap();
    let fp = "0123456789abcdef".repeat(4);
    let spelled: Vec<String> = fp
        .as_bytes()
        .chunks(2)
        .map(|c| String::from_utf8_lossy(c).to_uppercase())
        .collect();
    let (status, v) = register_json(
        &s.state,
        &token,
        "lan",
        "https://198.51.100.20:8199",
        Some(&spelled.join(":")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["fingerprint"], fp.as_str(), "{v}");
    let node = s.state.store.lock().unwrap().node("lan").unwrap().unwrap();
    assert_eq!(node.fingerprint, fp);
    assert_eq!(
        crate::nodes::pin_for("https://198.51.100.20:8199").as_deref(),
        Some(fp.as_str())
    );
    assert!(crate::nodes::refusal_for("https://198.51.100.20:8199").is_none());
}

/// An https node that registers without a fingerprint, or with one that is
/// none, is refused and its token is not spent; so is a fingerprint on an
/// http address. Nothing falls back to a certificate anyone could have issued.
#[tokio::test]
async fn register_refuses_an_https_node_without_a_valid_fingerprint() {
    trust_test_lan();
    let s = st("node-register-nofp");
    let (token, _) = s
        .state
        .store
        .lock()
        .unwrap()
        .create_enrol_token(600)
        .unwrap();
    let good = "ab".repeat(32);
    for (url, fp) in [
        ("https://198.51.100.21:8199", None),
        ("https://198.51.100.21:8199", Some("")),
        ("https://198.51.100.21:8199", Some("not-a-fingerprint")),
        ("https://198.51.100.21:8199", Some(&good[..62])),
        ("http://10.0.0.9:8199", Some(good.as_str())),
    ] {
        let (status, v) = register_json(&s.state, &token, "lan", url, fp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{url} {fp:?}: {v}");
        assert!(
            v["error"]
                .as_str()
                .unwrap_or_default()
                .contains("fingerprint"),
            "{v}"
        );
        assert!(s.state.store.lock().unwrap().node("lan").unwrap().is_none());
        assert!(
            s.state
                .store
                .lock()
                .unwrap()
                .enrol_token_is_live(&token)
                .unwrap(),
            "{url} {fp:?}: the token was spent"
        );
    }
}

/// A node enrolled over https with a fingerprint never goes back to http://:
/// not by registering again under its name, nor by declaring it, nor by
/// editing it; its row is left as it was.
#[tokio::test]
async fn a_pinned_node_is_never_moved_back_to_http() {
    trust_test_lan();
    let s = st("node-pinned-no-downgrade");
    let fp = "cd".repeat(32);
    s.state
        .store
        .lock()
        .unwrap()
        .put_node(&pinned_node("pin", "https://198.51.100.30:8199", &fp))
        .unwrap();
    let still_pinned = || {
        let n = s.state.store.lock().unwrap().node("pin").unwrap().unwrap();
        assert_eq!(
            (n.url.as_str(), n.fingerprint.as_str()),
            ("https://198.51.100.30:8199", fp.as_str())
        );
    };
    let http = "http://10.0.0.9:8199";

    let (token, _) = s
        .state
        .store
        .lock()
        .unwrap()
        .create_enrol_token(600)
        .unwrap();
    let (status, _) = register_json(&s.state, &token, "pin", http, None).await;
    assert!(!status.is_success(), "{status}");
    still_pinned();

    let resp = super::post_node(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        serde_json::json!({"name": "pin", "url": http, "api_key": "k"}).to_string(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(body_json(resp).await["error"]
        .as_str()
        .unwrap_or_default()
        .contains("pinned"));
    still_pinned();

    let resp = super::patch_node(
        State(s.state.clone()),
        axum::extract::Path("pin".to_string()),
        RawQuery(None),
        keyed(KEY),
        serde_json::json!({"url": http}).to_string(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(body_json(resp).await["error"]
        .as_str()
        .unwrap_or_default()
        .contains("pinned"));
    still_pinned();
}

/// The nodes list shows the fingerprint recorded for each node, to compare
/// with the one the node printed, and reads the node through the pin.
#[tokio::test]
async fn the_nodes_list_shows_the_fingerprint_and_reads_the_node_through_it() {
    let node = crate::nodes::tls_tests::tls_node("127.0.0.1:0").await;
    let s = st("node-list-fingerprint");
    s.state
        .store
        .lock()
        .unwrap()
        .put_node(&pinned_node("good", &node.url(), &node.fingerprint))
        .unwrap();
    let other = crate::nodes::tls_tests::tls_node("127.0.0.1:0").await;
    s.state
        .store
        .lock()
        .unwrap()
        .put_node(&pinned_node("wrong", &other.url(), &node.fingerprint))
        .unwrap();
    let resp = super::get_nodes(State(s.state.clone()), RawQuery(None), keyed(KEY)).await;
    let list = body_json(resp).await;
    let of = |name: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == name)
            .unwrap_or_else(|| panic!("{name} not listed: {list}"))
            .clone()
    };
    let good = of("good");
    assert_eq!(good["fingerprint"], node.fingerprint.as_str());
    assert_eq!(good["health"]["online"], true, "{good}");
    let wrong = of("wrong");
    assert_eq!(wrong["health"]["online"], false, "{wrong}");
}

/// ⭐ Moving a node to a new certificate: the operator, with the API key,
/// sends the new fingerprint. It is checked against the node first (a wrong
/// one changes nothing), then replaces the old one, by editing the node or by
/// declaring it again. The node is stored directly (its address was judged
/// when it was declared); a new fingerprint alone does not move it.
#[tokio::test]
async fn a_new_fingerprint_replaces_the_pinned_one_once_the_node_proves_it() {
    let node = crate::nodes::tls_tests::tls_node("127.0.0.1:0").await;
    let url = format!("https://127.0.0.1:{}", node.addr.port());
    let s = st("node-repin");
    let old = "ee".repeat(32);
    s.state
        .store
        .lock()
        .unwrap()
        .put_node(&pinned_node("n", &url, &old))
        .unwrap();
    let stored = || {
        s.state
            .store
            .lock()
            .unwrap()
            .node("n")
            .unwrap()
            .unwrap()
            .fingerprint
    };
    let patch = |fp: String| {
        let state = s.state.clone();
        async move {
            super::patch_node(
                State(state),
                axum::extract::Path("n".to_string()),
                RawQuery(None),
                keyed(KEY),
                serde_json::json!({"fingerprint": fp}).to_string(),
            )
            .await
        }
    };
    // A fingerprint the node does not have: refused, nothing changes.
    let resp = patch("11".repeat(32)).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(stored(), old);
    // Not a fingerprint at all.
    assert_eq!(patch("zz".into()).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(stored(), old);
    // The node's own: replaced.
    let resp = patch(node.fingerprint.clone()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(stored(), node.fingerprint);

    // Declared again (POST, which judges its address as a new declaration):
    // the same decision, read where both routes take it.
    assert_eq!(
        super::node_pin_decision(&url, None, &node.fingerprint),
        Ok(node.fingerprint.clone()),
        "declared again without one: the pinned certificate is kept"
    );
    assert!(super::node_pin_decision(&url, Some("zz"), &node.fingerprint).is_err());
}

/// A token enrols one new node, and nothing about the ones already here: an
/// address that belongs to a declared node is refused under another name when
/// it comes with another certificate, or with none. The token is not spent.
#[tokio::test]
async fn registering_at_a_declared_nodes_address_leaves_its_certificate_alone() {
    trust_test_lan();
    let s = st("node-register-same-origin");
    let (ours, other) = ("aa".repeat(32), "bb".repeat(32));
    let url = "https://10.0.0.77:9443";
    let (token, _) = {
        let store = s.state.store.lock().unwrap();
        store.put_node(&pinned_node("nas", url, &ours)).unwrap();
        store.create_enrol_token(600).unwrap()
    };
    let pinned = || {
        let _ = s.state.store.lock().unwrap().node("nas").unwrap().unwrap();
        crate::nodes::pin_for(url)
    };
    let (status, v) = register_json(&s.state, &token, "zzz", url, Some(&other)).await;
    assert_eq!(
        pinned().as_deref(),
        Some(ours.as_str()),
        "nas is still called with its own certificate (register said {status}: {v})"
    );
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    let (status, v) = register_json(&s.state, &token, "zzz", "http://10.0.0.77:9443", None).await;
    assert!(!status.is_success(), "{status} {v}");
    assert_eq!(pinned().as_deref(), Some(ours.as_str()));
    // Two nodes behind one proxy share an address and its certificate.
    let shared = format!("{url}/second");
    let (status, v) = register_json(&s.state, &token, "zzz", &shared, Some(&ours)).await;
    assert_eq!(status, StatusCode::OK, "the token was kept: {v}");
}

/// Two rows already stored on one address with two certificates: both load,
/// and the node declared first keeps its own.
#[tokio::test]
async fn of_two_stored_nodes_on_one_address_the_first_declared_keeps_its_certificate() {
    let s = st("node-same-origin-stored");
    let (ours, other) = ("ac".repeat(32), "bc".repeat(32));
    let url = "https://10.0.0.78:9443";
    let mut first = pinned_node("nas", url, &ours);
    first.added_at = 100;
    let mut second = pinned_node("zzz", url, &other);
    second.added_at = 200;
    let store = s.state.store.lock().unwrap();
    store.put_node(&first).unwrap();
    store.put_node(&second).unwrap();
    assert_eq!(crate::nodes::pin_for(url).as_deref(), Some(ours.as_str()));
    assert_eq!(store.nodes().unwrap().len(), 2, "both rows still load");
    assert_eq!(crate::nodes::pin_for(url).as_deref(), Some(ours.as_str()));
    // Removing the second leaves the first pinned.
    assert!(store.delete_node("zzz").unwrap());
    assert_eq!(crate::nodes::pin_for(url).as_deref(), Some(ours.as_str()));
}

/// Declaring a new name at a declared node's address with another certificate
/// says so at once: the row would be stored, and never called with its own.
/// The node that is there can still be given its new certificate.
#[tokio::test]
async fn a_new_name_at_a_declared_address_with_another_certificate_is_refused() {
    trust_test_lan();
    let s = st("node-declare-same-origin");
    let (ours, other) = ("ad".repeat(32), "bd".repeat(32));
    let url = "https://10.0.0.79:9443".to_string();
    s.state
        .store
        .lock()
        .unwrap()
        .put_node(&pinned_node("nas", &url, &ours))
        .unwrap();
    let resp = super::post_node(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        serde_json::json!({"name": "zzz", "url": url, "api_key": "k", "fingerprint": other})
            .to_string(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let store = s.state.store.lock().unwrap();
    assert!(store.node("zzz").unwrap().is_none());
    assert_eq!(crate::nodes::pin_for(&url).as_deref(), Some(ours.as_str()));
}
