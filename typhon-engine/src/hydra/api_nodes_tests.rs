//! Moves to a node as persistent jobs, node edit and key rotation.
//!
//! Each "node" here is a real HTTP server on loopback: either a fixture that
//! answers the two routes the watcher reads, or a whole second Hydranos router
//! for the key rotation, so both halves of that exchange are the shipped code.

use super::testing::*;
use super::*;

const KEY: &str = "0123456789abcdef0123456789abcdef";
const NODE_KEY: &str = "fedcba9876543210fedcba9876543210";

fn st(tag: &str) -> TestState {
    state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"))
}

fn torrent_bytes(name: &str) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend_from_slice(format!("d6:lengthi16384e4:name{}:{name}", name.len()).as_bytes());
    info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
    let mut piece = [0xCDu8; 20];
    piece[0] = name.as_bytes()[0];
    piece[1] = name.len() as u8;
    piece[2] = name.as_bytes()[name.len() - 1];
    info.extend_from_slice(&piece);
    info.push(b'e');
    let announce = "https://tracker.example/announce";
    let mut out = Vec::new();
    out.extend_from_slice(format!("d8:announce{}:{announce}4:info", announce.len()).as_bytes());
    out.extend_from_slice(&info);
    out.push(b'e');
    out
}

/// A torrent in this instance's race engine, saved under the test's own dir.
fn add_local(s: &TestState, name: &str) -> String {
    let engines = s.engines.engines();
    let engine = engines
        .iter()
        .find(|e| e.id == "race")
        .expect("race engine");
    let save = s.dir.join("data");
    std::fs::create_dir_all(&save).unwrap();
    let (ih, _) = engine
        .manager
        .add_torrent_bytes(&torrent_bytes(name), save.to_str().unwrap(), true, true)
        .unwrap_or_else(|e| panic!("add {name}: {e}"));
    typhon_engine::torrent::hex_encode(&ih)
}

fn sha1_of(data: &[u8]) -> Vec<u8> {
    use sha1::{Digest, Sha1};
    Sha1::digest(data).to_vec()
}

/// Three pieces of real data (the last one shorter), named after `name`.
fn content_of(name: &str) -> Vec<u8> {
    (0..(2 * 16384 + 5000))
        .map(|i: usize| name.as_bytes()[i % name.len()].wrapping_add((i / 7) as u8))
        .collect()
}

/// A single-file torrent whose piece hashes are the REAL hashes of `content`.
fn torrent_with_data(name: &str, content: &[u8]) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend_from_slice(
        format!("d6:lengthi{}e4:name{}:{name}", content.len(), name.len()).as_bytes(),
    );
    let hashes: Vec<u8> = content.chunks(16384).flat_map(sha1_of).collect();
    info.extend_from_slice(format!("12:piece lengthi16384e6:pieces{}:", hashes.len()).as_bytes());
    info.extend_from_slice(&hashes);
    info.push(b'e');
    let mut out = Vec::new();
    out.extend_from_slice(b"d4:info");
    out.extend_from_slice(&info);
    out.push(b'e');
    out
}

/// A torrent WITH its data on disk, in `s`'s race engine.
fn add_with_data(s: &TestState, name: &str) -> String {
    add_with_content(s, name, &content_of(name))
}

fn add_with_content(s: &TestState, name: &str, content: &[u8]) -> String {
    let save = s.dir.join("data");
    std::fs::create_dir_all(&save).unwrap();
    std::fs::write(save.join(name), content).unwrap();
    let engines = s.engines.engines();
    let engine = engines
        .iter()
        .find(|e| e.id == "race")
        .expect("race engine");
    let blob = torrent_with_data(name, content);
    // The test engines have no store to read piece hashes from.
    let source = blob.clone();
    engine
        .manager
        .set_blob_source(std::sync::Arc::new(move |_: &str| Some(source.clone())));
    let (ih, _) = engine
        .manager
        .add_torrent_bytes(&blob, save.to_str().unwrap(), true, true)
        .unwrap_or_else(|e| panic!("add {name}: {e}"));
    typhon_engine::torrent::hex_encode(&ih)
}

/// How a fixture node answers `POST /api/torrents/:hash/proof`.
#[derive(Clone)]
enum Prover {
    /// No such route: a node of a version before proofs (axum's 404).
    NoRoute,
    /// Holds `content` and answers truly.
    Honest(Vec<u8>),
    /// Answers a digest of other bytes.
    Wrong,
    /// Has the metainfo, not the data.
    Absent,
}

struct Served {
    url: String,
    _shutdown: tokio::sync::oneshot::Sender<()>,
}

async fn serve(app: axum::Router) -> Served {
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
    Served {
        url: format!("http://{addr}"),
        _shutdown: tx,
    }
}

/// A node hosting ONE engine, `vpn1`, and only the per-id page route: the
/// 4.3 poll (`/api/vpn1/page`) gets a 404 here, as it did on a real node.
async fn node_with_vpn1(hash: String, progress: f64) -> Served {
    node_with_vpn1_proving(hash, progress, Prover::NoRoute).await
}

async fn node_with_vpn1_proving(hash: String, progress: f64, prover: Prover) -> Served {
    use axum::routing::{get, post};
    let mut app = axum::Router::new();
    if !matches!(prover, Prover::NoRoute) {
        app = app.route(
            "/api/torrents/:hash/proof",
            post(move |body: String| {
                let prover = prover.clone();
                async move {
                    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
                    let nonce = crate::nodes::unhex(v["nonce"].as_str().unwrap()).unwrap();
                    assert!(nonce.len() >= 16, "a nonce of at least 16 bytes");
                    let rows: Vec<serde_json::Value> = v["pieces"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|i| {
                            let i = i.as_u64().unwrap() as usize;
                            match &prover {
                                Prover::Honest(c) => {
                                    let piece = c.chunks(16384).nth(i).unwrap();
                                    serde_json::json!({"index": i, "sha256": crate::nodes::proof_digest(&nonce, piece)})
                                }
                                Prover::Wrong => serde_json::json!({"index": i, "sha256": crate::nodes::proof_digest(&nonce, &[0u8; 16384])}),
                                _ => serde_json::json!({"index": i, "error": "absent"}),
                            }
                        })
                        .collect();
                    Json(serde_json::json!({"pieces": rows}))
                }
            }),
        );
    }
    let app = app
        .route("/api/engines", get(|| async { Json(serde_json::json!([{"id": "vpn1"}])) }))
        .route(
            "/api/engines/:id/page",
            get(move |Path(id): Path<String>| {
                let hash = hash.clone();
                async move {
                    if id != "vpn1" {
                        return (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "no engine"})));
                    }
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({"rows": [{"info_hash": hash, "progress": progress}], "total": 1})),
                    )
                }
            }),
        );
    serve(app).await
}

fn declare(s: &TestState, name: &str, url: &str, api_key: &str) {
    s.store
        .lock()
        .unwrap()
        .put_node(&crate::store::Node {
            name: name.into(),
            url: url.into(),
            api_key: api_key.into(),
            enabled: true,
            added_at: 1_700_000_000,
            fingerprint: String::new(),
        })
        .unwrap();
}

fn wait_job(s: &TestState, hash: &str, node: &str, engine: &str, deadline: i64) -> String {
    let params =
        serde_json::json!({"name": "x", "node": node, "engine": engine, "deadline": deadline})
            .to_string();
    s.store
        .lock()
        .unwrap()
        .create_waiting_job("handoff", hash, &params, 16384)
        .unwrap()
}

fn far_future() -> i64 {
    4_000_000_000
}

fn held_locally(s: &TestState, hash: &str) -> bool {
    find_torrent(&s.state, hash).is_some()
}

/// ⭐⭐ #69: a move to a node's EXTRA engine completes (once the node proved
/// it holds the data). 4.3 polled a route
/// that exists for race and hoard only, never confirmed, and kept the local
/// copy after six hours.
#[tokio::test]
async fn a_move_to_a_nodes_extra_engine_is_confirmed_and_drops_the_local_copy() {
    let s = st("handoff-vpn1");
    let hash = add_with_data(&s, "handoff-vpn1-alpha");
    let honest = Prover::Honest(content_of("handoff-vpn1-alpha"));
    let node = node_with_vpn1_proving(hash.clone(), 1.0, honest).await;
    declare(&s, "seedbox", &node.url, NODE_KEY);
    let id = wait_job(&s, &hash, "seedbox", "vpn1", far_future());

    assert_eq!(
        handoff_watch_once(&s.state).await,
        1,
        "one local copy dropped"
    );
    assert_eq!(s.store.lock().unwrap().job(&id).unwrap().state, "done");
    assert!(
        !held_locally(&s, &hash),
        "the local copy is gone once the node holds it all"
    );
}

/// ⭐⭐ A report of a full copy is not a proof of one: a node that says
/// "100 %" and holds none of the bytes leaves the local copy where it is.
#[tokio::test]
async fn a_full_copy_reported_without_the_data_keeps_the_local_copy() {
    let s = st("handoff-unproven");
    let hash = add_local(&s, "handoff-unproven-alpha");
    let node = node_with_vpn1(hash.clone(), 1.0).await;
    declare(&s, "seedbox", &node.url, NODE_KEY);
    let id = wait_job(&s, &hash, "seedbox", "vpn1", far_future());

    assert_eq!(handoff_watch_once(&s.state).await, 0, "nothing dropped");
    assert!(
        held_locally(&s, &hash),
        "the local copy stays until the node proves it holds the data"
    );
    assert_ne!(s.store.lock().unwrap().job(&id).unwrap().state, "done");
}

/// A node of a version without proofs (404 on the route) keeps the local
/// copy; the move waits, and its deadline still ends it.
#[tokio::test]
async fn a_node_without_the_proof_route_keeps_the_local_copy_until_the_deadline() {
    let s = st("handoff-noroute");
    let hash = add_with_data(&s, "handoff-noroute-alpha");
    let node = node_with_vpn1_proving(hash.clone(), 1.0, Prover::NoRoute).await;
    declare(&s, "seedbox", &node.url, NODE_KEY);
    let id = wait_job(&s, &hash, "seedbox", "vpn1", far_future());
    assert_eq!(handoff_watch_once(&s.state).await, 0);
    assert_eq!(s.store.lock().unwrap().job(&id).unwrap().state, "waiting");
    assert!(held_locally(&s, &hash));

    // Another torrent, the same node, its deadline passed.
    s.store.lock().unwrap().cancel_job(&id);
    let other = add_local(&s, "handoff-noroute-beta");
    let node = node_with_vpn1_proving(other.clone(), 1.0, Prover::NoRoute).await;
    declare(&s, "seedbox", &node.url, NODE_KEY);
    let id = wait_job(&s, &other, "seedbox", "vpn1", 1);
    assert_eq!(handoff_watch_once(&s.state).await, 0);
    let j = s.store.lock().unwrap().job(&id).unwrap();
    assert_eq!(
        j.state, "failed",
        "the deadline still ends an unproven move"
    );
    assert!(j.error.contains("local copy is kept"), "{}", j.error);
    assert!(held_locally(&s, &other));
}

/// ⭐⭐ A proof that does not match the local data ends the move as failed,
/// with the reason, and deletes nothing.
#[tokio::test]
async fn a_wrong_proof_fails_the_move_and_keeps_the_local_copy() {
    let s = st("handoff-wrong");
    let hash = add_with_data(&s, "handoff-wrong-alpha");
    let node = node_with_vpn1_proving(hash.clone(), 1.0, Prover::Wrong).await;
    declare(&s, "seedbox", &node.url, NODE_KEY);
    let id = wait_job(&s, &hash, "seedbox", "vpn1", far_future());
    assert_eq!(handoff_watch_once(&s.state).await, 0);
    let j = s.store.lock().unwrap().job(&id).unwrap();
    assert_eq!(j.state, "failed");
    assert!(j.error.contains("does not match"), "{}", j.error);
    assert!(j.error.contains("local copy is kept"), "{}", j.error);
    assert!(held_locally(&s, &hash));
    let save = s.dir.join("data").join("handoff-wrong-alpha");
    assert!(save.exists(), "the data is still on disk");
}

/// A node that says it lacks the pieces is asked again: no verdict yet.
#[tokio::test]
async fn a_node_without_the_pieces_leaves_the_move_waiting() {
    let s = st("handoff-absent");
    let hash = add_with_data(&s, "handoff-absent-alpha");
    let node = node_with_vpn1_proving(hash.clone(), 1.0, Prover::Absent).await;
    declare(&s, "seedbox", &node.url, NODE_KEY);
    let id = wait_job(&s, &hash, "seedbox", "vpn1", far_future());
    assert_eq!(handoff_watch_once(&s.state).await, 0);
    assert_eq!(s.store.lock().unwrap().job(&id).unwrap().state, "waiting");
    assert!(held_locally(&s, &hash));
}

/// ⭐⭐ Both halves are the shipped code: a real second Hydranos holding the
/// data proves it, and the same node stops proving once its data is damaged.
#[tokio::test]
async fn a_real_node_proves_the_data_it_holds_and_only_that() {
    let controller = st("proof-controller");
    let node = state_from(
        "proof-node",
        &format!("[daemon]\napi_key = \"{NODE_KEY}\"\n"),
    );
    let name = "proof-real-alpha";
    let hash = add_with_data(&controller, name);
    assert_eq!(add_with_data(&node, name), hash);
    let served = serve(crate::api::router(node.state.clone())).await;
    declare(&controller, "seedbox", &served.url, NODE_KEY);
    let rec = controller
        .store
        .lock()
        .unwrap()
        .node("seedbox")
        .unwrap()
        .unwrap();

    let verdict = prove_remote_copy(&controller.state, &rec, &hash).await;
    assert!(matches!(verdict, HandoffProof::Proven), "{verdict:?}");

    // The node's data changes under it: no proof any more.
    let file = node.dir.join("data").join(name);
    let mut bytes = std::fs::read(&file).unwrap();
    for b in bytes.iter_mut() {
        *b = b.wrapping_add(1);
    }
    std::fs::write(&file, &bytes).unwrap();
    let verdict = prove_remote_copy(&controller.state, &rec, &hash).await;
    assert!(!matches!(verdict, HandoffProof::Proven), "{verdict:?}");

    // The wrong key is refused, like on any other route.
    let (status, _, _) = crate::nodes::forward(
        &served.url,
        "wrong",
        reqwest::Method::POST,
        &format!("/api/torrents/{hash}/proof"),
        serde_json::json!({"nonce": "00".repeat(16), "pieces": [0]})
            .to_string()
            .into_bytes(),
    )
    .await
    .unwrap();
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);
    // A short nonce, too many pieces or one past the end are refused.
    for body in [
        serde_json::json!({"nonce": "00".repeat(8), "pieces": [0]}),
        serde_json::json!({"nonce": "zz".repeat(16), "pieces": [0]}),
        serde_json::json!({"nonce": "00".repeat(16), "pieces": (0..17).collect::<Vec<u32>>()}),
        serde_json::json!({"nonce": "00".repeat(16), "pieces": [3]}),
        serde_json::json!({"nonce": "00".repeat(16), "pieces": []}),
    ] {
        let (status, _, _) = crate::nodes::forward(
            &served.url,
            NODE_KEY,
            reqwest::Method::POST,
            &format!("/api/torrents/{hash}/proof"),
            body.to_string().into_bytes(),
        )
        .await
        .unwrap();
        assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{body}");
    }
}

/// The pieces asked for: at most `PROOF_SAMPLE`, always the last, distinct,
/// fewer when pieces are large, all of them for a small torrent.
#[test]
fn proof_pieces_include_the_last_and_respect_the_bounds() {
    use crate::nodes::{pick_proof_pieces, PROOF_MAX_BYTES, PROOF_SAMPLE};
    let mut rng = rand::thread_rng();
    for _ in 0..200 {
        let p = pick_proof_pieces(1000, 16 << 20, &mut rng);
        assert_eq!(p.len(), PROOF_SAMPLE);
        assert_eq!(*p.last().unwrap(), 999);
        assert!(p.windows(2).all(|w| w[0] < w[1]));
    }
    assert_eq!(pick_proof_pieces(3, 16384, &mut rng), vec![0, 1, 2]);
    assert_eq!(pick_proof_pieces(1, 16384, &mut rng), vec![0]);
    assert!(pick_proof_pieces(0, 16384, &mut rng).is_empty());
    let big = pick_proof_pieces(1000, 128 << 20, &mut rng);
    assert_eq!(big.len() as u64, PROOF_MAX_BYTES / (128 << 20));
    assert_eq!(*big.last().unwrap(), 999);
}

/// With no engine named, every engine of the node is asked: the far side's
/// category decided where the torrent went.
#[tokio::test]
async fn a_move_with_no_engine_named_is_found_in_whichever_engine_took_it() {
    let s = st("handoff-any");
    let hash = add_with_data(&s, "handoff-any-alpha");
    let honest = Prover::Honest(content_of("handoff-any-alpha"));
    let node = node_with_vpn1_proving(hash.clone(), 1.0, honest).await;
    declare(&s, "seedbox", &node.url, NODE_KEY);
    let id = wait_job(&s, &hash, "seedbox", "", far_future());
    assert_eq!(handoff_watch_once(&s.state).await, 1);
    assert_eq!(s.store.lock().unwrap().job(&id).unwrap().state, "done");
}

/// ⭐ #68: the wait is a row, so it is visible, carries progress, and a
/// passed deadline ends it as FAILED with the local copy kept.
#[tokio::test]
async fn an_incomplete_move_records_progress_and_fails_safe_at_its_deadline() {
    let s = st("handoff-partial");
    let hash = add_local(&s, "handoff-partial-alpha");
    let node = node_with_vpn1(hash.clone(), 0.5).await;
    declare(&s, "seedbox", &node.url, NODE_KEY);

    let id = wait_job(&s, &hash, "seedbox", "vpn1", far_future());
    assert_eq!(handoff_watch_once(&s.state).await, 0);
    let j = s.store.lock().unwrap().job(&id).unwrap();
    assert_eq!(j.state, "waiting", "still waiting");
    assert_eq!(
        j.progress_bytes, 8192,
        "half of 16 KiB, as the node reported"
    );

    // Another torrent the node never listed, past its deadline.
    s.store.lock().unwrap().cancel_job(&id);
    let other = add_local(&s, "handoff-partial-beta");
    let id = wait_job(&s, &other, "seedbox", "vpn1", 1);
    assert_eq!(handoff_watch_once(&s.state).await, 0);
    let j = s.store.lock().unwrap().job(&id).unwrap();
    assert_eq!(j.state, "failed");
    assert!(j.error.contains("local copy is kept"), "{}", j.error);
    assert!(held_locally(&s, &other));
}

/// ⭐ A cancelled move never deletes, even when the node reports complete.
#[tokio::test]
async fn a_cancelled_move_keeps_the_local_copy() {
    let s = st("handoff-cancel");
    let hash = add_local(&s, "handoff-cancel-alpha");
    let node = node_with_vpn1(hash.clone(), 1.0).await;
    declare(&s, "seedbox", &node.url, NODE_KEY);
    let id = wait_job(&s, &hash, "seedbox", "vpn1", far_future());

    let resp = super::delete_job(
        State(s.state.clone()),
        Path(id.clone()),
        RawQuery(None),
        keyed(KEY),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "a waiting job can be cancelled"
    );
    assert_eq!(handoff_watch_once(&s.state).await, 0);
    assert_eq!(s.store.lock().unwrap().job(&id).unwrap().state, "cancelled");
    assert!(held_locally(&s, &hash), "nothing deleted after a cancel");
}

/// A node removed while a move waits on it ends the move, local copy kept,
/// rather than polling nothing for six hours.
#[tokio::test]
async fn a_move_to_a_removed_node_fails_and_keeps_the_local_copy() {
    let s = st("handoff-gone");
    let hash = add_local(&s, "handoff-gone-alpha");
    let id = wait_job(&s, &hash, "nobody", "", far_future());
    assert_eq!(handoff_watch_once(&s.state).await, 0);
    let j = s.store.lock().unwrap().job(&id).unwrap();
    assert_eq!(j.state, "failed");
    assert!(j.error.contains("removed"), "{}", j.error);
    assert!(held_locally(&s, &hash));
}

/// A node that does not answer is asked again: no verdict, no deletion.
#[tokio::test]
async fn a_node_that_does_not_answer_leaves_the_move_waiting() {
    let s = st("handoff-down");
    let hash = add_local(&s, "handoff-down-alpha");
    declare(&s, "seedbox", "http://127.0.0.1:1", NODE_KEY);
    let id = wait_job(&s, &hash, "seedbox", "vpn1", far_future());
    assert_eq!(handoff_watch_once(&s.state).await, 0);
    assert_eq!(s.store.lock().unwrap().job(&id).unwrap().state, "waiting");
    assert!(held_locally(&s, &hash));
}

/// A waiting move shows on the Jobs list, with its state and destination.
#[tokio::test]
async fn a_waiting_move_is_listed_on_the_jobs_route() {
    let s = st("handoff-listed");
    let id = wait_job(&s, &"a".repeat(40), "seedbox", "vpn1", far_future());
    let v =
        body_json(super::get_jobs(State(s.state.clone()), RawQuery(None), keyed(KEY)).await).await;
    let row = v
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == serde_json::json!(id))
        .expect("listed");
    assert_eq!(row["type"], "handoff");
    assert_eq!(row["state"], "waiting");
    assert_eq!(row["params"]["node"], "seedbox");
}

// ---------------------------------------------------------------------------
// #70: edit, rename, key rotation
// ---------------------------------------------------------------------------

async fn patch(
    s: &TestState,
    name: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let resp = super::patch_node(
        State(s.state.clone()),
        Path(name.into()),
        RawQuery(None),
        keyed(KEY),
        body.to_string(),
    )
    .await;
    let code = resp.status();
    (code, body_json(resp).await)
}

#[tokio::test]
async fn a_node_can_be_renamed_and_its_waiting_moves_follow() {
    let s = st("node-rename");
    declare(&s, "alpha", "http://10.0.0.5:8199", NODE_KEY);
    declare(&s, "beta", "http://10.0.0.6:8199", NODE_KEY);
    let id = wait_job(&s, &"b".repeat(40), "alpha", "", far_future());

    let (code, _) = patch(&s, "alpha", serde_json::json!({"name": "beta"})).await;
    assert_eq!(
        code,
        StatusCode::CONFLICT,
        "a rename never merges two nodes"
    );
    let (code, _) = patch(&s, "alpha", serde_json::json!({"name": "a/b"})).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    let (code, v) = patch(&s, "alpha", serde_json::json!({"name": "gamma"})).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(v["name"], "gamma");

    let store = s.store.lock().unwrap();
    assert!(store.node("alpha").unwrap().is_none());
    assert_eq!(
        store.node("gamma").unwrap().unwrap().api_key,
        NODE_KEY,
        "the key went with it"
    );
    let p: serde_json::Value = serde_json::from_str(&store.job(&id).unwrap().params).unwrap();
    assert_eq!(p["node"], "gamma");
}

#[tokio::test]
async fn editing_a_node_is_refused_for_loopback_unknown_nodes_and_empty_bodies() {
    let s = st("node-edit-refusals");
    declare(&s, "alpha", "http://10.0.0.5:8199", NODE_KEY);
    let (code, _) = patch(
        &s,
        "alpha",
        serde_json::json!({"url": "http://127.0.0.1:8199"}),
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    let (code, _) = patch(&s, "alpha", serde_json::json!({})).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    let (code, _) = patch(&s, "nobody", serde_json::json!({"name": "x"})).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    // A new address that does not answer is not saved.
    let (code, _) = patch(
        &s,
        "alpha",
        serde_json::json!({"url": "http://192.0.2.1:1"}),
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert_eq!(
        s.store.lock().unwrap().node("alpha").unwrap().unwrap().url,
        "http://10.0.0.5:8199"
    );
}

/// ⭐⭐ The whole rotation, against a real second Hydranos: the node adopts a
/// key it minted, the controller stores it, the old key is refused from then
/// on, and the new one is in the node's default.toml for the next boot.
#[tokio::test]
async fn rotating_a_nodes_key_switches_both_sides_and_retires_the_old_key() {
    // The pending key is process-wide: nothing else may mint one meanwhile.
    let _pending = crate::nodes::PENDING_KEY_TEST_LOCK.lock().await;
    let controller = st("rotate-controller");
    let node = state_from(
        "rotate-node",
        &format!("[daemon]\napi_key = \"{NODE_KEY}\"\n"),
    );
    let served = serve(crate::api::router(node.state.clone())).await;
    declare(&controller, "seedbox", &served.url, NODE_KEY);

    let resp = super::post_node_rotate_key(
        State(controller.state.clone()),
        Path("seedbox".into()),
        RawQuery(None),
        keyed(KEY),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    let new_key = v["api_key"]
        .as_str()
        .expect("the new key is returned once")
        .to_string();
    assert_ne!(new_key, NODE_KEY);
    assert_eq!(
        v["health"]["online"], true,
        "the node answers the new key: {v}"
    );

    assert_eq!(
        controller
            .store
            .lock()
            .unwrap()
            .node("seedbox")
            .unwrap()
            .unwrap()
            .api_key,
        new_key
    );
    assert_eq!(node.state.cfg().daemon.api_key, new_key, "live on the node");
    let on_disk = std::fs::read_to_string(&node.state.config_path).unwrap();
    assert!(on_disk.contains(&new_key), "persisted for the next boot");
    assert!(
        !authorised(&node.state, &keyed(NODE_KEY), ""),
        "the old key is refused"
    );
    assert!(authorised(&node.state, &keyed(&new_key), ""));
}

/// The confirmation accepts the pending key and nothing else; the current
/// key cannot confirm a rotation it did not see.
#[tokio::test]
async fn a_confirmation_with_any_other_key_is_refused() {
    let node = state_from(
        "rotate-wrong",
        &format!("[daemon]\napi_key = \"{NODE_KEY}\"\n"),
    );
    for k in [NODE_KEY, "", "not-the-pending-key-at-all"] {
        let mut h = HeaderMap::new();
        if !k.is_empty() {
            h.insert("X-Api-Key", k.parse().unwrap());
        }
        let resp = super::post_api_key_confirm(State(node.state.clone()), h).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{k:?}");
    }
    assert_eq!(node.state.cfg().daemon.api_key, NODE_KEY);
}

/// Starting a rotation needs the current key, like any other route.
#[tokio::test]
async fn starting_a_rotation_needs_the_current_key() {
    let node = state_from(
        "rotate-guard",
        &format!("[daemon]\napi_key = \"{NODE_KEY}\"\n"),
    );
    let resp =
        super::post_api_key_rotate(State(node.state.clone()), RawQuery(None), keyed("wrong")).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

/// A node declared over cleartext http:// outside loopback is refused at the
/// declaration, with what to do; one already stored that way never settles a
/// move, so the local copy stays.
#[tokio::test]
async fn a_cleartext_node_is_refused_at_declaration_and_never_settles_a_move() {
    let s = st("node-cleartext");
    let body = serde_json::json!({
        "name": "far", "url": "http://192.0.2.50:8199", "api_key": NODE_KEY
    });
    let resp = super::post_node(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        body.to_string(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v = body_json(resp).await;
    let why = v["error"].as_str().unwrap_or_default();
    assert!(why.contains("https") && why.contains("WireGuard"), "{v}");
    assert!(s.store.lock().unwrap().node("far").unwrap().is_none());

    declare(&s, "old", "http://192.0.2.51:8199", NODE_KEY);
    let hash = add_local(&s, "node-cleartext-alpha");
    let id = wait_job(&s, &hash, "old", "vpn1", far_future());
    assert_eq!(handoff_watch_once(&s.state).await, 0);
    assert_eq!(s.store.lock().unwrap().job(&id).unwrap().state, "waiting");
    assert!(held_locally(&s, &hash));
}

/// How the fixture below fails a proof that names a damaged piece.
#[derive(Clone, Copy)]
enum Damage {
    /// The piece's row says so.
    PerPiece(&'static str),
    /// The whole request fails.
    WholeAnswer,
}

/// A node that reports 100 % with some pieces damaged: the ones the first proof
/// asked for (the last piece excepted), until `repaired` is set.
async fn damaged_node(
    hash: String,
    content: Vec<u8>,
    damage: Damage,
    repaired: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Served {
    use axum::routing::{get, post};
    let bad: std::sync::Arc<std::sync::Mutex<Option<Vec<u64>>>> = Default::default();
    let last = content.chunks(16384).count() as u64 - 1;
    let app = axum::Router::new()
        .route(
            "/api/torrents/:hash/proof",
            post(move |body: String| {
                let v: serde_json::Value = serde_json::from_str(&body).unwrap();
                let nonce = crate::nodes::unhex(v["nonce"].as_str().unwrap()).unwrap();
                let asked: Vec<u64> = v["pieces"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| i.as_u64().unwrap())
                    .collect();
                let mut bad = bad.lock().unwrap();
                let bad = bad
                    .get_or_insert_with(|| asked.iter().copied().filter(|i| *i != last).collect());
                let fine = repaired.load(std::sync::atomic::Ordering::SeqCst);
                let is_bad = |i: &u64| !fine && bad.contains(i);
                let whole = matches!(damage, Damage::WholeAnswer) && asked.iter().any(is_bad);
                let rows: Vec<serde_json::Value> = asked
                    .iter()
                    .map(|i| match damage {
                        Damage::PerPiece(why) if is_bad(i) => {
                            serde_json::json!({"index": i, "error": why})
                        }
                        _ => {
                            let piece = content.chunks(16384).nth(*i as usize).unwrap();
                            serde_json::json!({"index": i, "sha256": crate::nodes::proof_digest(&nonce, piece)})
                        }
                    })
                    .collect();
                let code = if whole {
                    StatusCode::INTERNAL_SERVER_ERROR
                } else {
                    StatusCode::OK
                };
                async move { (code, Json(serde_json::json!({ "pieces": rows }))) }
            }),
        )
        .route(
            "/api/engines/:id/page",
            get(move || {
                let hash = hash.clone();
                async move {
                    Json(serde_json::json!({"rows": [{"info_hash": hash, "progress": 1.0}]}))
                }
            }),
        );
    serve(app).await
}

/// A piece the node could not prove is asked for again until it proves it: the
/// local copy is not dropped because a later sample happened to miss it. Once
/// the node has repaired its copy, the move completes.
#[tokio::test]
async fn a_piece_the_node_could_not_prove_is_asked_again_before_the_local_copy_goes() {
    for (tag, damage) in [
        ("handoff-mismatch", Damage::PerPiece("mismatch")),
        ("handoff-gap", Damage::PerPiece("absent")),
        ("handoff-500", Damage::WholeAnswer),
    ] {
        let s = st(tag);
        let content: Vec<u8> = (0..200 * 16384usize)
            .map(|i| (i / 16384) as u8 ^ (i % 251) as u8)
            .collect();
        let hash = add_with_content(&s, tag, &content);
        let repaired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let node = damaged_node(hash.clone(), content, damage, repaired.clone()).await;
        declare(&s, "seedbox", &node.url, NODE_KEY);
        let id = wait_job(&s, &hash, "seedbox", "vpn1", far_future());
        for pass in 1..=60 {
            assert_eq!(
                handoff_watch_once(&s.state).await,
                0,
                "{tag}: local copy dropped at pass {pass}, the node's copy still damaged"
            );
        }
        assert!(held_locally(&s, &hash), "{tag}");
        assert!(s.dir.join("data").join(tag).exists(), "{tag}: data on disk");
        assert_eq!(s.store.lock().unwrap().job(&id).unwrap().state, "waiting");

        repaired.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(handoff_watch_once(&s.state).await, 1, "{tag}: repaired");
        assert_eq!(s.store.lock().unwrap().job(&id).unwrap().state, "done");
    }
}

/// A node that is slow to answer holds up its own moves only: a finished move
/// to another node is settled, and a passed deadline still ends its own.
#[tokio::test]
async fn a_slow_node_does_not_hold_up_the_moves_to_the_others() {
    use axum::routing::get;
    let s = st("handoff-slow");
    let engines: Vec<serde_json::Value> = (0..1000)
        .map(|i| serde_json::json!({ "id": format!("e{i}") }))
        .collect();
    let slow = serve(
        axum::Router::new()
            .route("/api/engines", get(move || async move { Json(engines) }))
            .route(
                "/api/engines/:id/page",
                get(|| async {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    Json(serde_json::json!({"rows": []}))
                }),
            ),
    )
    .await;
    declare(&s, "slow", &slow.url, NODE_KEY);
    let stuck = add_local(&s, "handoff-slow-alpha");
    let late = wait_job(&s, &stuck, "slow", "", 1);

    let hash = add_with_data(&s, "handoff-slow-beta");
    let honest = Prover::Honest(content_of("handoff-slow-beta"));
    let healthy = node_with_vpn1_proving(hash.clone(), 1.0, honest).await;
    declare(&s, "healthy", &healthy.url, NODE_KEY);
    let done = wait_job(&s, &hash, "healthy", "vpn1", far_future());

    let pass = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        handoff_watch_once(&s.state),
    )
    .await;
    let state_of = |id: &str| s.store.lock().unwrap().job(id).unwrap().state;
    assert_eq!(
        state_of(&done),
        "done",
        "the healthy node's move is settled"
    );
    assert_eq!(pass.ok(), Some(1), "the pass itself ends");
    assert_eq!(state_of(&late), "failed", "its deadline was looked at");
    assert!(held_locally(&s, &stuck));
}

/// A torrent whose files are being moved on this node is not dropped, and its
/// handoff not ended, until that move is over.
#[tokio::test]
async fn a_handoff_waits_for_a_local_move_of_the_same_torrent() {
    for kind in ["graduate", "move_data"] {
        let s = st(&format!("handoff-local-{kind}"));
        let name = format!("handoff-local-{kind}-alpha");
        let hash = add_with_data(&s, &name);
        let honest = Prover::Honest(content_of(&name));
        let node = node_with_vpn1_proving(hash.clone(), 1.0, honest).await;
        declare(&s, "seedbox", &node.url, NODE_KEY);
        let id = wait_job(&s, &hash, "seedbox", "vpn1", far_future());
        let local = s
            .store
            .lock()
            .unwrap()
            .create_job(kind, &hash, "{}", 16384)
            .unwrap();
        let state_of = |id: &str| s.store.lock().unwrap().job(id).unwrap().state;

        assert_eq!(handoff_watch_once(&s.state).await, 0, "{kind}");
        assert_eq!(state_of(&id), "waiting", "{kind}: neither done nor failed");
        assert!(held_locally(&s, &hash), "{kind}: still here");

        s.store.lock().unwrap().cancel_job(&local);
        assert_eq!(handoff_watch_once(&s.state).await, 1, "{kind}");
        assert_eq!(state_of(&id), "done", "{kind}");
        assert!(!held_locally(&s, &hash), "{kind}: dropped once proven");
    }
}

/// Three files of one piece each, `b` not to be downloaded, in the folder
/// "pack" of `s`'s hoard engine. `b_here`: its data is on the disk too, and the
/// torrent is held whole.
fn add_skipping_b(s: &TestState, b_here: bool) -> (String, Vec<u8>) {
    let content: Vec<u8> = (0..3u8).flat_map(|n| vec![n + 1; 16384]).collect();
    let mut blob = b"d4:infod5:filesl".to_vec();
    for name in ["a", "b", "c"] {
        blob.extend_from_slice(format!("d6:lengthi16384e4:pathl1:{name}ee").as_bytes());
    }
    blob.extend_from_slice(b"e4:name4:pack12:piece lengthi16384e6:pieces60:");
    blob.extend(content.chunks(16384).flat_map(sha1_of));
    blob.extend_from_slice(b"ee");
    let pack = s.dir.join("data").join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    for (name, data) in ["a", "b", "c"].iter().zip(content.chunks(16384)) {
        if *name != "b" || b_here {
            std::fs::write(pack.join(name), data).unwrap();
        }
    }
    let manager = &s.engines.get("hoard").unwrap().manager;
    let source = blob.clone();
    manager.set_blob_source(std::sync::Arc::new(move |_: &str| Some(source.clone())));
    let save = s.dir.join("data").display().to_string();
    let (ih, _) = manager
        .add_torrent_bytes(&blob, &save, true, b_here)
        .unwrap();
    manager
        .update_download_order(&ih, |o| o.set_file_priority(1, 3, 0))
        .unwrap();
    (typhon_engine::torrent::hex_encode(&ih), content)
}

/// A torrent with a file left out moves once the node has the others: only
/// their pieces are asked for.
#[tokio::test]
async fn a_move_of_a_torrent_that_skips_a_file_ends_with_the_others() {
    let s = st("handoff-partial");
    let (hash, mut theirs) = add_skipping_b(&s, false);
    theirs[16384..32768].fill(0);
    let node = node_with_vpn1_proving(hash.clone(), 1.0, Prover::Honest(theirs)).await;
    declare(&s, "seedbox", &node.url, NODE_KEY);
    let id = wait_job(&s, &hash, "seedbox", "vpn1", far_future());
    assert_eq!(handoff_watch_once(&s.state).await, 1);
    assert_eq!(s.store.lock().unwrap().job(&id).unwrap().state, "done");
    assert!(!held_locally(&s, &hash));
}

/// ⭐ A skipped file that is here all the same would go with the local copy, and
/// the node does not have it: the move is refused, or ends without deleting.
#[tokio::test]
async fn a_move_never_deletes_a_skipped_file_the_node_does_not_get() {
    let s = st("handoff-partial-held");
    let (hash, content) = add_skipping_b(&s, true);
    let node = node_with_vpn1_proving(hash.clone(), 1.0, Prover::Honest(content)).await;
    declare(&s, "seedbox", &node.url, NODE_KEY);
    s.store
        .lock()
        .unwrap()
        .insert_torrent(&hash, "hoard", b"d4:infodee", "", "", 0.0, true, "")
        .unwrap();
    let asked = serde_json::json!({
        "info_hash": hash, "from": "192.0.2.1:1", "engine": "vpn1", "then": "remove"
    });
    let resp = super::post_node_handoff(
        State(s.state.clone()),
        Path("seedbox".into()),
        RawQuery(None),
        keyed(KEY),
        asked.to_string(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let why = body_json(resp).await["error"].to_string();
    assert!(why.contains("b is set not to be downloaded"), "{why}");

    // Skipped once the move was under way.
    let id = wait_job(&s, &hash, "seedbox", "vpn1", far_future());
    assert_eq!(handoff_watch_once(&s.state).await, 0);
    assert_eq!(s.store.lock().unwrap().job(&id).unwrap().state, "failed");
    assert!(s.dir.join("data").join("pack").join("b").exists());
}

/// ⭐ "100 %" is of the files the node downloads: one that leaves out a file
/// wanted here has not got it all.
#[tokio::test]
async fn a_node_that_skips_a_file_wanted_here_has_no_full_copy() {
    let s = st("handoff-partial-theirs");
    let (hash, _) = add_skipping_b(&s, false);
    let node = serve(axum::Router::new().route(
        "/api/torrents/:hash/download-order",
        axum::routing::get(|| async {
            Json(serde_json::json!({"copies": [{"file_priorities": [1, 0, 0]}]}))
        }),
    ))
    .await;
    declare(&s, "seedbox", &node.url, NODE_KEY);
    let node = s.store.lock().unwrap().node("seedbox").unwrap().unwrap();
    match prove_remote_copy(&s.state, &node, &hash).await {
        HandoffProof::Retry(why, _) => assert!(why.contains("does not download c"), "{why}"),
        other => panic!("{other:?}"),
    }
}
