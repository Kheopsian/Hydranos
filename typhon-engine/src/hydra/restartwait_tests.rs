use crate::api::testing::{body_json, keyed, state_from, TestState};
use axum::http::StatusCode;
use serde_json::{json, Value};
use tower::ServiceExt;

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn st(tag: &str) -> TestState {
    let config = format!(
        "[daemon]\napi_key = \"{KEY}\"\ncreate_torrent_folder = true\n\
         [race]\nlisten_port = 1\nmax_connections = 100\nmax_ratio = 1.0\n\
         [hoard]\nlisten_port = 2\n[network]\nmode = \"direct\"\n"
    );
    state_from(tag, &config)
}

async fn send(s: &TestState, method: &str, path: &str, body: Value) -> Value {
    let mut ask = axum::http::Request::builder().method(method).uri(path);
    *ask.headers_mut().unwrap() = keyed(KEY);
    let ask = ask.body(axum::body::Body::from(body.to_string())).unwrap();
    let r = crate::api::router(s.state.clone())
        .oneshot(ask)
        .await
        .unwrap();
    let code = r.status();
    let answer = body_json(r).await;
    assert_eq!(code, StatusCode::OK, "{method} {path}: {answer}");
    answer
}

/// As every page reads it.
async fn waiting(s: &TestState) -> Value {
    send(s, "GET", "/api/status", json!(null)).await["restart_waiting"].clone()
}

fn change(section: &str, key: &str, value: Value) -> Value {
    json!({"changes": [{"section": section, "key": key, "value": value}]})
}

#[tokio::test]
async fn a_saved_setting_waits_unless_it_is_in_use_at_once() {
    let s = st("wait-settings");
    assert_eq!(waiting(&s).await, json!([]));
    for live in [
        change("race", "max_ratio", json!(2.5)),
        change("daemon", "create_torrent_folder", json!(false)),
    ] {
        send(&s, "POST", "/api/settings", live).await;
    }
    assert_eq!(waiting(&s).await, json!([]));

    // Saved twice, it is one setting.
    for n in [200, 300] {
        let body = change("race", "max_connections", json!(n));
        send(&s, "POST", "/api/settings", body).await;
    }
    assert_eq!(waiting(&s).await, json!(["race.max_connections"]));
}

#[tokio::test]
async fn a_network_change_undone_before_the_restart_waits_no_more() {
    let s = st("wait-network");
    let socks =
        json!({"mode": "socks5", "fields": {"socks5_host": "10.0.0.1", "socks5_port": 1080}});
    send(&s, "POST", "/api/network/mode", socks).await;
    assert_eq!(waiting(&s).await, json!(["network"]));
    let direct = json!({"mode": "direct", "fields": {}});
    send(&s, "POST", "/api/network/mode", direct).await;
    assert_eq!(waiting(&s).await, json!([]));
}

#[tokio::test]
async fn an_engine_waits_until_it_is_taken_back() {
    let s = st("wait-engine");
    let engine = json!({"id": "vpn1", "role": "hoard", "listen_port": 16181});
    send(&s, "POST", "/api/engines", engine).await;
    assert_eq!(waiting(&s).await, json!(["engine.vpn1"]));
    send(&s, "DELETE", "/api/engines/vpn1", json!(null)).await;
    assert_eq!(waiting(&s).await, json!([]));
}

#[test]
fn an_engine_that_runs_waits_to_go() {
    let w = super::RestartWait::default();
    w.engine_removed("vpn1");
    assert_eq!(w.list(), ["engine.vpn1"]);
}

#[tokio::test]
async fn a_reset_waits_for_the_restart() {
    let s = st("wait-reset");
    send(&s, "POST", "/api/settings/reset", json!(null)).await;
    assert_eq!(waiting(&s).await, json!(["reset"]));
}
