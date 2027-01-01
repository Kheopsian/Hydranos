//! What is set on a torrent goes with it to another node, and from one. Both
//! sides are the shipped router, each over its own store and engines.

use super::testing::*;
use super::*;

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn st(tag: &str) -> TestState {
    let s = state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    put_category(&s, "films", "hoard", s.dir.join("films").to_str().unwrap());
    s
}

/// Three files of a piece each, in the folder "pack".
fn torrent() -> (Vec<u8>, String) {
    let mut b = b"d4:infod5:filesl".to_vec();
    for path in ["5:a.mkv", "5:b.mkv", "5:c.nfo"] {
        b.extend_from_slice(format!("d6:lengthi16384e4:pathl{path}ee").as_bytes());
    }
    b.extend_from_slice(b"e4:name4:pack12:piece lengthi16384e6:pieces60:");
    b.extend_from_slice(&[b'x'; 60]);
    b.extend_from_slice(b"ee");
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&b).unwrap();
    let hash = typhon_engine::torrent::hex_encode(&meta.info_hash);
    (b, hash)
}

/// `of` as a node of `to`, over HTTP.
async fn declare(of: axum::Router, to: &TestState) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, of).await });
    to.store
        .lock()
        .unwrap()
        .put_node(&crate::store::Node {
            name: "nas".into(),
            url: format!("http://{addr}"),
            api_key: KEY.into(),
            enabled: true,
            added_at: 0,
            fingerprint: String::new(),
        })
        .unwrap();
}

async fn ask(s: &TestState, method: &str, uri: &str, body: serde_json::Value) -> serde_json::Value {
    let caller = crate::selection::Caller::new(s);
    let (status, v) = caller.call(method.parse().unwrap(), uri, Some(body)).await;
    assert!(status.is_success(), "{uri}: {status} {v}");
    v
}

/// The torrent in the hoard engine of `s`, stopped, with everything set.
async fn set_up(s: &TestState) -> String {
    let (bytes, hash) = torrent();
    add_torrent_bytes(s, &bytes, "films", "", "one,two", true, false, "hoard").unwrap();
    let of = |what: &str| format!("/api/torrents/{hash}/{what}?engine=hoard");
    for (what, body) in [
        ("limits", serde_json::json!({"up_kib": 100, "down_kib": 7})),
        (
            "share-limits",
            serde_json::json!({"ratio_limit": 2.5, "seeding_time_limit": 90}),
        ),
        ("download-order", serde_json::json!({"sequential": true})),
        (
            "download-order",
            serde_json::json!({"file_ids": [1], "priority": 7}),
        ),
        (
            "files/rename",
            serde_json::json!({"from": "a.mkv", "to": "z/first.mkv"}),
        ),
    ] {
        for _ in 0..100 {
            let t = find_torrent(s, &hash).unwrap().1;
            if !t.rechecking.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        ask(s, "POST", &of(what), body).await;
    }
    s.store
        .lock()
        .unwrap()
        .set_pinned(&hash, "hoard", true)
        .unwrap();
    hash
}

fn of(s: &TestState, hash: &str) -> crate::carried::Carried {
    let original = typhon_engine::torrent::metainfo::parse_torrent_bytes(&torrent().0).unwrap();
    let (engine, t) = find_torrent(s, hash).expect("held");
    crate::carried::Carried::here(s, &engine, hash, &t, &original)
}

/// ⭐ Everything set on it is there on the other node, and it runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_sent_to_a_node_keeps_its_settings() {
    let (here, there) = (st("carried-from"), st("carried-to"));
    let hash = set_up(&here).await;
    declare(super::router(there.state.clone()), &here).await;
    let body = serde_json::json!({
        "info_hash": hash, "from": "192.0.2.1:1", "engine": "hoard", "category": "films"
    });
    let v = ask(&here, "POST", "/api/nodes/nas/handoff", body).await;
    assert_eq!(v["left_behind"], serde_json::json!([]), "{v}");

    let sent = of(&there, &hash);
    assert_eq!(sent, of(&here, &hash));
    assert_eq!(sent.tags, ["one", "two"]);
    assert_eq!((sent.up_kib, sent.down_kib), (100, 7));
    assert_eq!((sent.share.ratio, sent.share.seeding_minutes), (2.5, 90));
    assert!(sent.sequential && !sent.first_last && sent.pinned);
    assert_eq!(sent.priorities, [1, 7, 1]);
    assert_eq!(sent.renames.len(), 1);
    let t = find_torrent(&there, &hash).unwrap().1;
    assert!(!t.is_paused.load(std::sync::atomic::Ordering::Relaxed));
}

/// ⭐ Two engines here hold it, each with settings of its own: the ones of the
/// copy named go. With none named, nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_settings_sent_are_those_of_the_copy_named() {
    let (here, there) = (st("carried-two-from"), st("carried-two-to"));
    let hash = set_up(&here).await;
    // The same torrent in the engine that is looked at first.
    let elsewhere = here.dir.join("race");
    let elsewhere = elsewhere.to_str().unwrap();
    add_torrent_bytes(
        &here,
        &torrent().0,
        "",
        elsewhere,
        "other",
        true,
        false,
        "race",
    )
    .unwrap();
    assert_eq!(find_torrent(&here, &hash).unwrap().0, "race");
    declare(super::router(there.state.clone()), &here).await;
    let mut body = serde_json::json!({
        "info_hash": hash, "from": "192.0.2.1:1", "engine": "hoard", "category": "films"
    });
    let caller = crate::selection::Caller::new(&here);
    let uri = "/api/nodes/nas/handoff";
    let (status, v) = caller
        .call(axum::http::Method::POST, uri, Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["engines"], serde_json::json!(["race", "hoard"]));
    assert!(find_torrent(&there, &hash).is_none());

    body["from_engine"] = serde_json::json!("hoard");
    ask(&here, "POST", uri, body).await;
    assert_eq!(of(&there, &hash).tags, ["one", "two"]);
    assert_eq!(of(&there, &hash).up_kib, 100);
}

/// ⭐ The same when this node is the one that fetches it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_fetched_from_a_node_keeps_its_settings() {
    let (here, there) = (st("carried-fetch"), st("carried-fetched"));
    let hash = set_up(&there).await;
    there
        .engines
        .get("hoard")
        .unwrap()
        .manager
        .set_seed_only(&typhon_engine::torrent::hex_decode(&hash).unwrap(), true)
        .unwrap();
    declare(super::router(there.state.clone()), &here).await;
    let body = serde_json::json!({"info_hash": hash, "engine": "hoard", "category": "films"});
    let v = ask(&here, "POST", "/api/nodes/nas/fetch", body).await;
    assert_eq!(v["left_behind"], serde_json::json!(["seed-only"]), "{v}");
    let mut set = of(&there, &hash);
    assert!(std::mem::take(&mut set.seed_only), "it has all to download");
    assert_eq!(of(&here, &hash), set);
}

/// A setting the node refuses stops the handoff: nothing of it stays there,
/// and the copy here is as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_that_refuses_a_setting_does_not_keep_the_torrent() {
    let (here, there) = (st("carried-refused"), st("carried-refuser"));
    let hash = set_up(&here).await;
    let node = super::router(there.state.clone()).layer(axum::middleware::from_fn(
        |req: axum::extract::Request, next: axum::middleware::Next| async move {
            if req.uri().path().ends_with("/share-limits") {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "the disk is full"})),
                )
                    .into_response();
            }
            next.run(req).await
        },
    ));
    declare(node, &here).await;
    let before = of(&here, &hash);
    let caller = crate::selection::Caller::new(&here);
    let body = serde_json::json!({
        "info_hash": hash, "from": "192.0.2.1:1", "engine": "hoard", "category": "films", "then": "remove"
    });
    let (status, v) = caller
        .call(
            axum::http::Method::POST,
            "/api/nodes/nas/handoff",
            Some(body),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let why = v["error"].as_str().unwrap();
    assert!(
        why.contains("share limits") && why.contains("the disk is full"),
        "{why}"
    );
    assert!(find_torrent(&there, &hash).is_none());
    assert_eq!(of(&here, &hash), before);
    assert!(here
        .store
        .lock()
        .unwrap()
        .waiting_jobs("handoff")
        .is_empty());
}
