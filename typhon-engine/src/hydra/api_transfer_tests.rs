//! A torrent copied from node to node with its history. Both nodes are the
//! shipped router, each over its own store, engines and files.

use super::testing::*;
use super::*;
use crate::transferjob::run_all_once;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;

const KEY: &str = "0123456789abcdef0123456789abcdef";
const PIECE: usize = 16384;
const GIB: u64 = 1 << 30;

/// A node, which stores the torrents its engines verify against.
fn node(tag: &str) -> TestState {
    let s = state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    for (cat, engine) in [("films", "hoard"), ("quick", "race")] {
        put_category(&s, cat, engine, s.dir.join(cat).to_str().unwrap());
    }
    for e in s.engines.engines() {
        let store = s.store.clone();
        e.manager.set_blob_source(Arc::new(move |h: &str| {
            let store = store.lock().unwrap();
            store.torrent_blob(h).ok().flatten()
        }));
    }
    s
}

fn content() -> Vec<u8> {
    (0..(4 * PIECE + 5000)).map(|i| (i / 7) as u8).collect()
}

/// Five pieces, private or not, announced to a tracker nobody runs.
fn torrent(private: bool) -> Vec<u8> {
    use sha1::{Digest, Sha1};
    let data = content();
    let sums: Vec<u8> = data
        .chunks(PIECE)
        .flat_map(|c| Sha1::digest(c).to_vec())
        .collect();
    let url = "https://tracker.example/announce";
    let mut b = format!("d8:announce{}:{url}4:infod6:length", url.len()).into_bytes();
    b.extend(
        format!(
            "i{}e4:name5:a.mkv12:piece lengthi{PIECE}e6:pieces{}:",
            data.len(),
            sums.len()
        )
        .bytes(),
    );
    b.extend(sums);
    if private {
        b.extend(b"7:privatei1e");
    }
    b.extend(b"ee");
    b
}

/// The torrent in `engine`, holding the pieces of `data`, running.
async fn seed(s: &TestState, engine: &str, private: bool, data: &[u8]) -> String {
    let dir = s.dir.join(if engine == "race" { "quick" } else { "films" });
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.mkv"), data).unwrap();
    let category = if engine == "race" { "quick" } else { "films" };
    let (hash, _) = add_torrent_bytes(
        s,
        &torrent(private),
        category,
        "",
        "one,two",
        false,
        false,
        engine,
    )
    .unwrap();
    let t = find_copy(s, engine, &hash).unwrap();
    for _ in 0..500 {
        if !t.rechecking.load(SeqCst) && !t.held_for_proof() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!t.is_paused.load(SeqCst), "it runs");
    hash
}

/// What a year of seeding leaves.
fn age(s: &TestState, engine: &str, hash: &str) {
    let t = find_copy(s, engine, hash).unwrap();
    t.restore_lifetime(300 * GIB, 100 * GIB);
    t.added_time.store(1_500_000_000, SeqCst);
    t.completed_time.store(1_500_000_900, SeqCst);
    t.seed_secs.store(777_000, SeqCst);
    t.set_rate_limits(Some(4096), None);
    let store = s.store.lock().unwrap();
    store
        .set_share_limits_batch(&[hash.to_string()], Some(4.5), None, None)
        .unwrap();
    store.date_tag(hash, "one", 1_600_000_000);
}

/// How a node in front of `of` misbehaves, by method and path.
type Trouble = Arc<dyn Fn(&str, &str) -> Option<bool> + Send + Sync>;

/// `of` over HTTP, as the node "nas" of `to`. `trouble`: `Some(true)` loses the
/// answer, `Some(false)` the request.
async fn declare(of: &TestState, to: &TestState, trouble: Option<Trouble>) {
    let mut app = router(of.state.clone());
    if let Some(trouble) = trouble {
        app = app.layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let lost = trouble(req.method().as_str(), req.uri().path());
                async move {
                    let answered = match lost {
                        Some(false) => None,
                        _ => Some(next.run(req).await),
                    };
                    match (lost, answered) {
                        (None, Some(r)) => r,
                        _ => StatusCode::BAD_GATEWAY.into_response(),
                    }
                }
            },
        ));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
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

async fn call(
    s: &TestState,
    method: &str,
    uri: &str,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    let caller = crate::selection::Caller::new(s);
    let (status, v) = caller.call(method.parse().unwrap(), uri, Some(body)).await;
    (status.as_u16(), v)
}

async fn send(s: &TestState, hash: &str, from: &str, then: &str, mode: &str) -> serde_json::Value {
    let (status, v) = call(
        s,
        "POST",
        "/api/nodes/nas/handoff",
        serde_json::json!({
            "info_hash": hash, "from_engine": from, "engine": "hoard",
            "category": "films", "then": then, "mode": mode,
        }),
    )
    .await;
    assert_eq!(status, 200, "{v}");
    v
}

fn job(s: &TestState, v: &serde_json::Value) -> crate::store::Job {
    let store = s.store.lock().unwrap();
    store.job(v["job"].as_str().unwrap()).unwrap()
}

/// What the node says it ever moved: the carry-over and what it holds.
fn all_time(s: &TestState) -> (i64, i64) {
    let held = s.engines.engines().iter().flat_map(|e| e.manager.all());
    let (up, down) = held.fold((0, 0), |(u, d), t| {
        (
            u + t.total_uploaded.load(SeqCst) as i64,
            d + t.total_downloaded.load(SeqCst) as i64,
        )
    });
    let (cu, cd) = s.store.lock().unwrap().counter("global");
    (cu + up, cd + down)
}

/// The same, as the Trackers tab adds it up.
fn per_tracker(s: &TestState) -> (i64, i64) {
    crate::benchsampler::tracker_totals(&s.engines, &s.store, 0)
        .iter()
        .fold((0, 0), |(u, d), r| {
            (u + r.cum_uploaded, d + r.cum_downloaded)
        })
}

fn copy_of(
    s: &TestState,
    engine: &str,
    hash: &str,
) -> Arc<typhon_engine::torrent::meta::TorrentState> {
    find_copy(s, engine, hash).unwrap_or_else(|| panic!("no copy in {engine}"))
}

#[tokio::test]
async fn a_direct_move_takes_the_torrent_with_its_history_and_reports_no_download() {
    let (a, b) = (node("tr-move-a"), node("tr-move-b"));
    declare(&b, &a, None).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    age(&a, "hoard", &hash);
    let (a_before, b_before) = (all_time(&a), all_time(&b));
    assert_eq!(a_before, ((300 * GIB) as i64, (100 * GIB) as i64));
    let tail = copy_of(&a, "hoard", &hash).peer_id_or(*b"-HY5000-aaaaaaaaaaaa");

    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    assert_eq!(v["left_behind"], serde_json::json!([]));
    run_all_once(&a).await;
    let j = job(&a, &v);
    assert_eq!((j.state.as_str(), j.error.as_str()), ("done", ""));

    let t = copy_of(&b, "hoard", &hash);
    assert_eq!(std::fs::read(b.dir.join("films/a.mkv")).unwrap(), content());
    assert!(t.is_whole() && !t.is_paused.load(SeqCst) && !t.is_moving());
    assert_eq!(
        (
            t.total_uploaded.load(SeqCst),
            t.total_downloaded.load(SeqCst)
        ),
        (300 * GIB, 100 * GIB)
    );
    assert_eq!(t.added_time.load(SeqCst), 1_500_000_000);
    assert_eq!(t.completed_time.load(SeqCst), 1_500_000_900);
    assert!((777_000..777_060).contains(&t.seed_time_now(crate::transfer::now())));
    assert_eq!(t.rate_limits(), (4096, 0));
    // What a tracker is told of it: nothing moved, nothing completed.
    assert_eq!((t.session_uploaded(), t.session_downloaded()), (0, 0));
    assert_eq!(
        t.pending_announce_event.load(SeqCst)
            & typhon_engine::torrent::meta::ANNOUNCE_EVENT_COMPLETED,
        0
    );
    assert_ne!(
        t.peer_id_or(*b"-HY5000-aaaaaaaaaaaa"),
        tail,
        "another client"
    );
    {
        let store = b.store.lock().unwrap();
        assert_eq!(store.tags_and_pin(&hash, "hoard").0, ["one", "two"]);
        assert_eq!(store.tag_since(&hash).unwrap()["one"], 1_600_000_000);
        assert_eq!(store.share_limits_of(&hash).ratio, 4.5);
    }

    assert!(find_torrent(&a, &hash).is_none(), "A let go of it");
    assert!(!a.dir.join("films/a.mkv").exists());
    assert_eq!((all_time(&a), all_time(&b)), (a_before, b_before));
    assert_eq!((per_tracker(&a), per_tracker(&b)), (a_before, b_before));
    // A carry-over typed in reads back as typed, and counts nothing of A's.
    let typed = serde_json::json!({"total_uploaded": 7, "total_downloaded": 3});
    assert_eq!(call(&b, "POST", "/api/stats/baseline", typed).await.0, 200);
    let (_, read) = call(&b, "GET", "/api/stats/baseline", serde_json::json!({})).await;
    assert_eq!(
        (&read["baseline_uploaded"], &read["global_uploaded"]),
        (&7.into(), &7.into())
    );
    assert_eq!(read["global_downloaded"], 3);
    let none = serde_json::json!({"total_uploaded": 0, "total_downloaded": 0});
    assert_eq!(call(&b, "POST", "/api/stats/baseline", none).await.0, 200);
    // What B then does is B's, and stays when the torrent goes.
    t.total_uploaded.fetch_add(50, SeqCst);
    remove_one_torrent(&b, &hash, &["hoard".into()], "hoard", true).unwrap();
    assert_eq!((all_time(&b), per_tracker(&b)), ((50, 0), (50, 0)));
}

#[tokio::test]
async fn a_torrent_that_was_stopped_arrives_stopped() {
    let (a, b) = (node("tr-stop-a"), node("tr-stop-b"));
    declare(&b, &a, None).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    a.store
        .lock()
        .unwrap()
        .set_paused(&hash, "hoard", true)
        .unwrap();
    apply_pause_to_engine(&a, "hoard", &hash, true);
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "done");
    let t = copy_of(&b, "hoard", &hash);
    assert!(t.is_whole() && t.is_paused.load(SeqCst) && !t.is_moving());
    assert_eq!(
        b.store.lock().unwrap().paused_copy(&hash, "hoard"),
        Some(true)
    );
    assert_eq!(
        t.pending_announce_event.load(SeqCst),
        0,
        "nothing to tell a tracker"
    );
}

#[tokio::test]
async fn an_incomplete_torrent_brings_the_pieces_it_has() {
    let (a, b) = (node("tr-part-a"), node("tr-part-b"));
    declare(&b, &a, None).await;
    let mut part = content();
    part[PIECE..2 * PIECE].fill(0);
    let hash = seed(&a, "hoard", true, &part).await;
    let had = copy_of(&a, "hoard", &hash).held_bitfield();
    assert_eq!(had, [0b1011_1000]);
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "done");
    let t = copy_of(&b, "hoard", &hash);
    assert_eq!(t.held_bitfield(), had);
    assert_eq!(t.total_downloaded.load(SeqCst), 0);
    assert!(
        !t.is_paused.load(SeqCst) && !t.is_whole(),
        "it goes on with the rest"
    );
}

#[tokio::test]
async fn a_duplicate_takes_the_settings_and_starts_a_life_of_its_own() {
    let (a, b) = (node("tr-dup-a"), node("tr-dup-b"));
    declare(&b, &a, None).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    age(&a, "hoard", &hash);
    let v = send(&a, &hash, "hoard", "keep", "direct").await;
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "done");
    let (here, there) = (copy_of(&a, "hoard", &hash), copy_of(&b, "hoard", &hash));
    assert!(!here.is_paused.load(SeqCst) && !here.is_moving());
    assert_eq!(here.total_uploaded.load(SeqCst), 300 * GIB);
    assert!(there.is_whole() && !there.is_paused.load(SeqCst));
    assert_eq!(
        (
            there.total_uploaded.load(SeqCst),
            there.total_downloaded.load(SeqCst)
        ),
        (0, 0)
    );
    assert!(there.added_time.load(SeqCst) > 1_700_000_000, "added now");
    assert_eq!(there.rate_limits(), (4096, 0));
    assert_eq!(all_time(&b), (0, 0));
}

#[tokio::test]
async fn only_the_copy_that_was_selected_leaves() {
    let (a, b) = (node("tr-two-a"), node("tr-two-b"));
    declare(&b, &a, None).await;
    let hash = seed(&a, "race", true, &content()).await;
    assert_eq!(seed(&a, "hoard", true, &content()).await, hash);
    let v = send(&a, &hash, "race", "remove", "direct").await;
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "done");
    assert!(find_copy(&a, "race", &hash).is_none());
    let kept = copy_of(&a, "hoard", &hash);
    assert!(!kept.is_paused.load(SeqCst) && !kept.is_moving());
    assert!(a.dir.join("films/a.mkv").exists());
    assert!(copy_of(&b, "hoard", &hash).is_whole());
}

/// The answer to the commit is lost: the node has the torrent, and nobody here
/// knows. The copy here stays stopped, can be neither started nor cancelled,
/// and goes once the node is asked again.
#[tokio::test]
async fn a_lost_commit_answer_never_leaves_both_nodes_running() {
    let (a, b) = (node("tr-lost-a"), node("tr-lost-b"));
    let commits = Arc::new(AtomicUsize::new(0));
    let seen = commits.clone();
    let deaf = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let down = deaf.clone();
    let trouble: Trouble = Arc::new(move |_, path| {
        if path.ends_with("/commit") {
            seen.fetch_add(1, SeqCst);
            down.store(true, SeqCst);
            return Some(true);
        }
        down.load(SeqCst).then_some(false)
    });
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    run_all_once(&a).await;

    let j = job(&a, &v);
    assert_eq!(j.state, "waiting");
    assert!(
        !copy_of(&b, "hoard", &hash).is_paused.load(SeqCst),
        "B runs it"
    );
    let here = copy_of(&a, "hoard", &hash);
    apply_pause_to_engine(&a, "hoard", &hash, false);
    assert!(
        here.is_paused.load(SeqCst) && here.is_moving(),
        "A does not start it"
    );
    let (status, why) = call(
        &a,
        "DELETE",
        &format!("/api/jobs/{}", j.id),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, 409, "{why}");

    deaf.store(false, SeqCst);
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "done");
    assert!(find_torrent(&a, &hash).is_none());
    assert_eq!(
        commits.load(SeqCst),
        1,
        "the node was asked, not told again"
    );
}

/// The commit never arrived: the node says it is still receiving, and is told
/// again.
#[tokio::test]
async fn a_commit_that_never_arrived_is_sent_again() {
    let (a, b) = (node("tr-again-a"), node("tr-again-b"));
    let first = AtomicUsize::new(0);
    let trouble: Trouble = Arc::new(move |_, path| {
        (path.ends_with("/commit") && first.fetch_add(1, SeqCst) == 0).then_some(false)
    });
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    age(&a, "hoard", &hash);
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    assert!(copy_of(&a, "hoard", &hash).is_moving());
    assert!(
        copy_of(&b, "hoard", &hash).is_paused.load(SeqCst),
        "neither runs, neither is lost"
    );
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "done");
    let t = copy_of(&b, "hoard", &hash);
    assert_eq!(t.total_uploaded.load(SeqCst), 300 * GIB);
    assert!(!t.is_paused.load(SeqCst));
}

/// The node goes away in the middle: the copy here keeps running, and only what
/// is missing goes when it is back.
#[tokio::test]
async fn a_transfer_cut_short_resumes_where_it_was() {
    let (a, b) = (node("tr-cut-a"), node("tr-cut-b"));
    let puts = Arc::new(AtomicUsize::new(0));
    let seen = puts.clone();
    let trouble: Trouble = Arc::new(move |method, _| {
        (method == "PUT" && seen.fetch_add(1, SeqCst) == 2).then_some(false)
    });
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "waiting");
    let here = copy_of(&a, "hoard", &hash);
    assert!(
        !here.is_paused.load(SeqCst) && !here.is_moving(),
        "A goes on seeding"
    );
    let got = copy_of(&b, "hoard", &hash).held_bitfield()[0].count_ones() as usize;
    assert!((2..5).contains(&got), "{got} pieces arrived");
    let before = puts.load(SeqCst);
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "done");
    assert_eq!(
        puts.load(SeqCst) - before,
        5 - got,
        "only the missing pieces"
    );
}

#[tokio::test]
async fn a_cancelled_move_leaves_the_torrent_where_it_was() {
    let (a, b) = (node("tr-cancel-a"), node("tr-cancel-b"));
    let trouble: Trouble =
        Arc::new(move |method, path| (method == "PUT" && path.ends_with("/3")).then_some(false));
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    assert!(b.dir.join("films/a.mkv").exists());
    let id = job(&a, &v).id;
    let (status, v2) = call(
        &a,
        "DELETE",
        &format!("/api/jobs/{id}"),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, 200, "{v2}");
    assert_eq!(job(&a, &v).state, "cancelled");
    assert!(find_torrent(&b, &hash).is_none());
    assert!(!b.dir.join("films/a.mkv").exists(), "nor what it received");
    let here = copy_of(&a, "hoard", &hash);
    assert!(!here.is_paused.load(SeqCst) && here.is_whole() && !here.is_moving());
    run_all_once(&a).await;
    assert!(find_torrent(&b, &hash).is_none());
}

#[tokio::test]
async fn a_damaged_piece_is_refused_and_a_received_torrent_does_not_start() {
    let (a, b) = (node("tr-bad-a"), node("tr-bad-b"));
    let trouble: Trouble = Arc::new(|m, _| (m == "PUT").then_some(false));
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    let p: serde_json::Value = serde_json::from_str(&job(&a, &v).params).unwrap();
    let id = p["id"].as_str().unwrap();
    let put = |data: Vec<u8>| crate::transfer::take_piece(&b, id, 0, data);
    let status = |r: Result<(), crate::transfer::Refused>| r.map_err(|e| e.0.as_u16());
    assert_eq!(status(put(vec![1; PIECE]).await), Err(422));
    assert_eq!(status(put(vec![1; 10]).await), Err(400));
    let t = copy_of(&b, "hoard", &hash);
    assert_eq!(t.held_bitfield(), [0]);
    apply_pause_to_engine(&b, "hoard", &hash, false);
    assert!(t.is_paused.load(SeqCst), "it would download from the swarm");
    assert_eq!(status(put(content()[..PIECE].to_vec()).await), Ok(()));
    assert_eq!(t.held_bitfield(), [0x80]);
    assert_eq!(t.total_downloaded.load(SeqCst), 0);
    // A commit cannot claim what did not arrive.
    let record = crate::transfer::Record::of(&a, "hoard", &copy_of(&a, "hoard", &hash)).unwrap();
    let r = crate::transfer::commit(&b, id, record);
    assert_eq!(r.map_err(|e| e.0.as_u16()), Err(409));
}

#[tokio::test]
async fn a_private_torrent_goes_direct_and_a_public_one_fast() {
    for (private, mode) in [(true, "direct"), (false, "fast")] {
        let (a, b) = (node("tr-auto-a"), node("tr-auto-b"));
        declare(&b, &a, None).await;
        let hash = seed(&a, "hoard", private, &content()).await;
        let v = send(&a, &hash, "hoard", "remove", "").await;
        assert_eq!(v["mode"], mode, "private: {private}");
    }
}

/// A node of before these routes: direct is refused, and nothing is sent. It
/// never turns into a download by itself.
#[tokio::test]
async fn an_older_node_is_refused_a_direct_move() {
    let (a, b) = (node("tr-old-a"), node("tr-old-b"));
    let old = axum::Router::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, old).await });
    declare(&b, &a, None).await;
    {
        let store = a.store.lock().unwrap();
        let mut n = store.node("nas").unwrap().unwrap();
        n.url = format!("http://{addr}");
        store.put_node(&n).unwrap();
    }
    let hash = seed(&a, "hoard", true, &content()).await;
    let body = serde_json::json!({
        "info_hash": hash, "engine": "hoard", "category": "films", "then": "remove",
    });
    let (status, v) = call(&a, "POST", "/api/nodes/nas/handoff", body).await;
    assert_eq!(status, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("too old"), "{v}");
    assert!(!copy_of(&a, "hoard", &hash).is_paused.load(SeqCst));
}

async fn fetch(s: &TestState, hash: &str, then: &str) -> serde_json::Value {
    let (status, v) = call(
        s,
        "POST",
        "/api/nodes/nas/fetch",
        serde_json::json!({
            "info_hash": hash, "engine": "hoard", "from_engine": "hoard",
            "category": "films", "then": then,
        }),
    )
    .await;
    assert_eq!(status, 200, "{v}");
    v
}

#[tokio::test]
async fn a_fetch_leaves_the_node_its_copy_unless_told_to_move_it() {
    for (then, history) in [("keep", 0), ("remove", 300 * GIB)] {
        // Folders of their own: a file open since the first round is not the
        // one the second looks for.
        let tag = |n: &str| format!("tr-pull-{then}-{n}");
        let (a, b) = (node(&tag("a")), node(&tag("b")));
        declare(&a, &b, None).await;
        let hash = seed(&a, "hoard", true, &content()).await;
        age(&a, "hoard", &hash);
        let before = all_time(&a);
        let v = fetch(&b, &hash, then).await;
        run_all_once(&b).await;
        let j = job(&b, &v);
        assert_eq!((j.state.as_str(), j.error.as_str()), ("done", ""), "{then}");
        let t = copy_of(&b, "hoard", &hash);
        assert!(t.is_whole() && !t.is_paused.load(SeqCst), "{then}");
        assert_eq!(t.total_uploaded.load(SeqCst), history, "{then}");
        assert_eq!((all_time(&a), all_time(&b)), (before, (0, 0)), "{then}");
        match find_copy(&a, "hoard", &hash) {
            Some(t) => assert!(then == "keep" && !t.is_paused.load(SeqCst) && !t.is_moving()),
            None => assert_eq!(then, "remove"),
        }
    }
}

/// The daemon stops between the commit in the store and the engine: the next
/// start holds the torrent, then finishes, and counts nothing twice.
#[tokio::test]
async fn a_restart_finishes_a_commit_the_store_already_has() {
    let (a, b) = (node("tr-boot-a"), node("tr-boot-b"));
    declare(&b, &a, None).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    age(&a, "hoard", &hash);
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    let p: serde_json::Value = serde_json::from_str(&job(&a, &v).params).unwrap();
    let id = p["id"].as_str().unwrap();
    // Back to just after the commit: the engine knows nothing of it yet.
    let t = copy_of(&b, "hoard", &hash);
    b.engines
        .get("hoard")
        .unwrap()
        .manager
        .stop_torrent(&t.info_hash)
        .unwrap();
    t.restore_lifetime(0, 0);
    assert!(b
        .store
        .lock()
        .unwrap()
        .move_transfer(id, "done", "adopting")
        .unwrap());
    crate::transfer::hold_again(&b.engines, &b.store);
    assert!(t.is_moving());
    crate::transfer::tidy(&b);
    assert!(!t.is_moving() && !t.is_paused.load(SeqCst));
    assert_eq!(t.total_uploaded.load(SeqCst), 300 * GIB);
    assert_eq!(all_time(&b), (0, 0));
}

/// A move through the swarm: the node downloaded it, and that stays counted.
/// The history of the copy that leaves is added, once.
#[tokio::test]
async fn a_fast_move_adds_the_history_to_what_was_downloaded() {
    let (a, b) = (node("tr-fast-a"), node("tr-fast-b"));
    declare(&b, &a, None).await;
    let hash = seed(&a, "hoard", false, &content()).await;
    age(&a, "hoard", &hash);
    seed(&b, "hoard", false, &content()).await;
    let t = copy_of(&b, "hoard", &hash);
    t.restore_lifetime(5, 70_000);
    t.session_base_down.store(0, SeqCst);
    let before = all_time(&b);
    let (node, job) = {
        let store = a.store.lock().unwrap();
        let id = store.create_waiting_job("handoff", &hash, "{}", 1).unwrap();
        (store.node("nas").unwrap().unwrap(), store.job(&id).unwrap())
    };
    for _ in 0..2 {
        let sent = crate::transferjob::send_past(&a, &node, &job, "hoard", "hoard").await;
        assert_eq!(sent, Ok(true));
        assert_eq!(t.total_uploaded.load(SeqCst), 300 * GIB + 5);
        assert_eq!(t.total_downloaded.load(SeqCst), 100 * GIB + 70_000);
        assert_eq!(
            t.session_downloaded(),
            70_000,
            "what the tracker is told stands"
        );
        assert_eq!(t.added_time.load(SeqCst), 1_500_000_000);
        assert_eq!(all_time(&b), before);
    }
}

#[tokio::test]
async fn a_torrent_the_node_has_or_has_no_room_for_is_refused() {
    let (a, b) = (node("tr-room-a"), node("tr-room-b"));
    declare(&b, &a, None).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    let body = serde_json::json!({
        "info_hash": hash, "engine": "hoard", "category": "nowhere", "then": "remove",
    });
    let (status, v) = call(&a, "POST", "/api/nodes/nas/handoff", body.clone()).await;
    assert_eq!(status, 400, "an unknown category: {v}");
    assert!(find_torrent(&b, &hash).is_none());
    seed(&b, "race", true, &content()).await;
    let (status, v) = call(&a, "POST", "/api/nodes/nas/handoff", body).await;
    assert_eq!(status, 409, "{v}");
    assert!(!copy_of(&a, "hoard", &hash).is_paused.load(SeqCst));
}

fn id_of(s: &TestState, v: &serde_json::Value) -> String {
    let p: serde_json::Value = serde_json::from_str(&job(s, v).params).unwrap();
    p["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn a_torrent_added_again_survives_the_cancel_of_its_old_transfer() {
    let (a, b) = (node("tr-again-a"), node("tr-again-b"));
    let trouble: Trouble = Arc::new(|m, _| (m == "PUT").then_some(false));
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    let uri = format!("/api/torrents/{hash}?engine=hoard&delete_files=true");
    assert_eq!(call(&b, "DELETE", &uri, serde_json::json!({})).await.0, 200);
    seed(&b, "hoard", true, &content()).await;
    let _ = crate::transfer::cancel(&b, &id_of(&a, &v));
    assert!(b.dir.join("films/a.mkv").exists());
}

#[tokio::test]
async fn a_source_removed_while_committing_leaves_the_received_copy() {
    let (a, b) = (node("tr-gone-a"), node("tr-gone-b"));
    let trouble: Trouble = Arc::new(|_, p| p.ends_with("/commit").then_some(false));
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    assert!(copy_of(&b, "hoard", &hash).is_whole());
    remove_one_torrent(&a, &hash, &["hoard".into()], "hoard", true).unwrap();
    run_all_once(&a).await;
    assert!(b.dir.join("films/a.mkv").exists());
}

#[tokio::test]
async fn a_source_removed_during_a_fetch_leaves_the_received_copy() {
    let (a, b) = (node("tr-pullgone-a"), node("tr-pullgone-b"));
    let trouble: Trouble = Arc::new(|_, p| p.ends_with("/freeze").then_some(false));
    declare(&a, &b, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    fetch(&b, &hash, "remove").await;
    run_all_once(&b).await;
    assert!(copy_of(&b, "hoard", &hash).is_whole());
    remove_one_torrent(&a, &hash, &["hoard".into()], "hoard", true).unwrap();
    run_all_once(&b).await;
    assert!(b.dir.join("films/a.mkv").exists());
}

#[tokio::test]
async fn a_duplicate_whose_commit_answer_is_lost_ends_done() {
    let (a, b) = (node("tr-duplost-a"), node("tr-duplost-b"));
    let n = Arc::new(AtomicUsize::new(0));
    let trouble: Trouble = Arc::new(move |_, p| {
        (p.ends_with("/commit") && n.fetch_add(1, SeqCst) == 0).then_some(true)
    });
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    let v = send(&a, &hash, "hoard", "keep", "direct").await;
    for _ in 0..3 {
        run_all_once(&a).await;
    }
    assert_eq!(job(&a, &v).state, "done");
}

/// The torrent was removed on the node it was going to: that is an answer, not
/// something to send again. One added there since is another one.
#[tokio::test]
async fn a_torrent_removed_while_it_arrives_ends_the_move() {
    let (a, b) = (node("tr-rm-a"), node("tr-rm-b"));
    let trouble: Trouble =
        Arc::new(|m, path| (m == "PUT" && path.ends_with("/3")).then_some(false));
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    remove_one_torrent(&b, &hash, &["hoard".into()], "hoard", true).unwrap();
    assert_eq!(seed(&b, "hoard", true, &content()).await, hash);
    assert!(!copy_of(&b, "hoard", &hash).is_moving());
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "failed");
    for s in [&a, &b] {
        let t = copy_of(s, "hoard", &hash);
        assert!(t.is_whole() && !t.is_paused.load(SeqCst) && !t.is_moving());
        assert!(s.dir.join("films/a.mkv").exists());
    }
}

/// The source is removed when the node has everything but the word to take it
/// over: it still gets that, with the history.
#[tokio::test]
async fn a_move_ends_without_its_source_once_everything_has_gone() {
    let (a, b) = (node("tr-orphan-a"), node("tr-orphan-b"));
    let first = AtomicUsize::new(0);
    let trouble: Trouble = Arc::new(move |_, path| {
        (path.ends_with("/commit") && first.fetch_add(1, SeqCst) == 0).then_some(false)
    });
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    age(&a, "hoard", &hash);
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    remove_one_torrent(&a, &hash, &["hoard".into()], "hoard", true).unwrap();
    // Added again meanwhile: not the copy that moves, so it stays.
    assert_eq!(seed(&a, "hoard", true, &content()).await, hash);
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "done");
    let t = copy_of(&b, "hoard", &hash);
    assert!(t.is_whole() && !t.is_paused.load(SeqCst));
    assert_eq!(t.total_uploaded.load(SeqCst), 300 * GIB);
    let again = copy_of(&a, "hoard", &hash);
    assert!(!again.is_moving() && !again.is_paused.load(SeqCst));
    assert!(a.dir.join("films/a.mkv").exists());
}

/// The torrent is still listed where it comes from, its files are not there any
/// more: what arrived may be all there is.
#[tokio::test]
async fn a_cancel_leaves_what_arrived_when_the_source_lost_its_files() {
    let (a, b) = (node("tr-nofile-a"), node("tr-nofile-b"));
    let trouble: Trouble =
        Arc::new(|m, path| (m == "PUT" && path.ends_with("/3")).then_some(false));
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    typhon_engine::disk::evict_fds(&[a.dir.join("films/a.mkv")]);
    std::fs::remove_file(a.dir.join("films/a.mkv")).unwrap();
    let uri = format!("/api/jobs/{}", job(&a, &v).id);
    let (status, why) = call(&a, "DELETE", &uri, serde_json::json!({})).await;
    assert_eq!(status, 200, "{why}");
    assert!(b.dir.join("films/a.mkv").exists());
    let t = copy_of(&b, "hoard", &hash);
    assert!(t.is_paused.load(SeqCst) && !t.is_moving(), "stopped, free");
    assert_ne!(t.held_bitfield(), [0]);
}

/// The other node deletes its copy on this answer.
#[tokio::test]
async fn a_history_is_refused_while_pieces_are_missing() {
    let (a, b) = (node("tr-hist-a"), node("tr-hist-b"));
    declare(&b, &a, None).await;
    let hash = seed(&a, "hoard", false, &content()).await;
    age(&a, "hoard", &hash);
    let mut part = content();
    part[PIECE..2 * PIECE].fill(0);
    seed(&b, "hoard", false, &part).await;
    let (node, job) = {
        let store = a.store.lock().unwrap();
        let id = store.create_waiting_job("handoff", &hash, "{}", 1).unwrap();
        (store.node("nas").unwrap().unwrap(), store.job(&id).unwrap())
    };
    let sent = crate::transferjob::send_past(&a, &node, &job, "hoard", "hoard").await;
    assert!(
        sent.as_ref().is_err_and(|e| e.contains("1 pieces")),
        "{sent:?}"
    );
    assert_eq!(copy_of(&b, "hoard", &hash).total_uploaded.load(SeqCst), 0);
}

/// Cancelled for good while a new try is under way: that try stops nothing
/// here, and leaves nothing there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forced_cancel_during_a_retry_leaves_the_source_running() {
    use std::sync::atomic::AtomicBool;
    let (a, b) = (node("tr-force-a"), node("tr-force-b"));
    let gate = Arc::new([const { AtomicBool::new(false) }; 3]);
    let g = gate.clone();
    let trouble: Trouble = Arc::new(move |method, path| {
        let [armed, reached, open] = &*g;
        if method == "POST" && path == "/api/transfers" && armed.load(SeqCst) {
            reached.store(true, SeqCst);
            // The other tasks of this thread go on elsewhere meanwhile.
            tokio::task::block_in_place(|| {
                while !open.load(SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            });
        }
        path.ends_with("/commit").then_some(false)
    });
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    gate[0].store(true, SeqCst);
    let j = job(&a, &v);
    let cancelled = async {
        while !gate[1].load(SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let r = crate::transferjob::cancel(&a, &j, true).await;
        gate[2].store(true, SeqCst);
        r
    };
    let (_, r) = tokio::join!(run_all_once(&a), cancelled);
    r.unwrap();
    let t = copy_of(&a, "hoard", &hash);
    assert!(!t.is_paused.load(SeqCst) && !t.is_moving(), "A runs");
    assert!(find_torrent(&b, &hash).is_none(), "nothing stays on B");
}

/// Nobody sends any more: the node that did may be gone with its disk. What
/// arrived stays, and the move goes on from there should it come back.
#[tokio::test]
async fn a_transfer_nobody_sends_any_more_keeps_what_arrived() {
    let (a, b) = (node("tr-away-a"), node("tr-away-b"));
    let first = AtomicUsize::new(0);
    let trouble: Trouble = Arc::new(move |m, path| {
        (m == "PUT" && path.ends_with("/3") && first.fetch_add(1, SeqCst) == 0).then_some(false)
    });
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    let had = copy_of(&b, "hoard", &hash).held_bitfield();
    b.store.lock().unwrap().age_transfers(2 * 24 * 3600);
    crate::transfer::tidy(&b);
    let t = copy_of(&b, "hoard", &hash);
    assert!(t.is_paused.load(SeqCst) && !t.is_moving());
    assert_eq!(t.held_bitfield(), had);
    assert!(b.dir.join("films/a.mkv").exists());
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "done");
    assert!(t.is_whole() && !t.is_paused.load(SeqCst));
}

/// A transfer that is over is forgotten in the end, and what it brought is
/// still told apart from what this node moved.
#[tokio::test]
async fn old_transfers_are_purged_and_the_totals_stay_right() {
    let (a, b) = (node("tr-purge-a"), node("tr-purge-b"));
    declare(&b, &a, None).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    age(&a, "hoard", &hash);
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    let id = id_of(&a, &v);
    let known = || b.store.lock().unwrap().transfer(&id, "in").unwrap();
    crate::transfer::tidy(&b);
    assert_eq!(known().unwrap().state, "done");
    b.store.lock().unwrap().age_transfers(31 * 24 * 3600);
    crate::transfer::tidy(&b);
    assert_eq!(known(), None);
    let brought = || b.store.lock().unwrap().brought_in();
    assert_eq!(brought(), ((300 * GIB) as i64, (100 * GIB) as i64));
    let (_, read) = call(&b, "GET", "/api/stats/baseline", serde_json::json!({})).await;
    assert_eq!(read["baseline_uploaded"], 0);
    remove_one_torrent(&b, &hash, &["hoard".into()], "hoard", true).unwrap();
    assert_eq!((brought(), all_time(&b)), ((0, 0), (0, 0)));
}

/// What the receiving node lost since is not there, whatever it remembers.
#[tokio::test]
async fn a_move_keeps_its_source_when_the_received_files_are_gone() {
    let (a, b) = (node("tr-nofile-a"), node("tr-nofile-b"));
    let n = Arc::new(AtomicUsize::new(0));
    let trouble: Trouble = Arc::new(move |_, p| {
        (p.ends_with("/commit") && n.fetch_add(1, SeqCst) == 0).then_some(false)
    });
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    assert!(copy_of(&b, "hoard", &hash).is_whole());
    std::fs::remove_file(b.dir.join("films/a.mkv")).unwrap();
    for _ in 0..3 {
        run_all_once(&a).await;
    }
    assert!(a.dir.join("films/a.mkv").exists());
}

#[tokio::test]
async fn a_fetch_keeps_its_source_when_the_received_files_are_gone() {
    let (a, b) = (node("tr-pullnofile-a"), node("tr-pullnofile-b"));
    let n = Arc::new(AtomicUsize::new(0));
    let trouble: Trouble = Arc::new(move |_, p| {
        (p.ends_with("/freeze") && n.fetch_add(1, SeqCst) == 0).then_some(false)
    });
    declare(&a, &b, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    fetch(&b, &hash, "remove").await;
    run_all_once(&b).await;
    assert!(copy_of(&b, "hoard", &hash).is_whole());
    std::fs::remove_file(b.dir.join("films/a.mkv")).unwrap();
    for _ in 0..3 {
        run_all_once(&b).await;
    }
    assert!(a.dir.join("films/a.mkv").exists());
}

/// Two nodes over the same folder, as on a NAS: there is one copy, not two.
#[tokio::test]
async fn a_move_between_nodes_that_share_a_folder_keeps_the_files() {
    let (a, b) = (node("tr-share-a"), node("tr-share-b"));
    put_category(&b, "films", "hoard", a.dir.join("films").to_str().unwrap());
    declare(&b, &a, None).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    send(&a, &hash, "hoard", "remove", "direct").await;
    for _ in 0..100 {
        run_all_once(&a).await;
        if find_torrent(&a, &hash).is_none() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(a.dir.join("films/a.mkv").exists());
}

/// The same of a move through the swarm: the node downloaded nothing, it found
/// the files there.
#[tokio::test]
async fn a_fast_move_between_nodes_that_share_a_folder_keeps_the_files() {
    for shared in [true, false] {
        let tag = |n: &str| format!("tr-fshare-{shared}-{n}");
        let (a, b) = (node(&tag("a")), node(&tag("b")));
        if shared {
            put_category(&b, "films", "hoard", a.dir.join("films").to_str().unwrap());
        }
        declare(&b, &a, None).await;
        let hash = seed(&a, "hoard", false, &content()).await;
        if shared {
            send(&a, &hash, "hoard", "remove", "fast").await;
        } else {
            // What the swarm would have brought.
            assert_eq!(seed(&b, "hoard", false, &content()).await, hash);
            let t = copy_of(&b, "hoard", &hash);
            t.total_downloaded.store(t.meta.total_size, SeqCst);
            let params = serde_json::json!({
                "node": "nas", "engine": "hoard", "from_engine": "hoard", "deadline": i64::MAX,
            });
            let store = a.store.lock().unwrap();
            store
                .create_waiting_job("handoff", &hash, &params.to_string(), 1)
                .unwrap();
        }
        for _ in 0..200 {
            if handoff_watch_once(&a).await > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(find_torrent(&a, &hash).is_none(), "shared: {shared}");
        assert_eq!(a.dir.join("films/a.mkv").exists(), shared);
        assert!(copy_of(&b, "hoard", &hash).is_whole());
    }
}

/// A fetch from a node over the same folder.
#[tokio::test]
async fn a_fetch_between_nodes_that_share_a_folder_keeps_the_files() {
    let (a, b) = (node("tr-pshare-a"), node("tr-pshare-b"));
    put_category(&b, "films", "hoard", a.dir.join("films").to_str().unwrap());
    declare(&a, &b, None).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    fetch(&b, &hash, "remove").await;
    for _ in 0..100 {
        run_all_once(&b).await;
        if find_torrent(&a, &hash).is_none() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(find_torrent(&a, &hash).is_none());
    assert!(a.dir.join("films/a.mkv").exists());
}

/// The answer to the commit was lost, and so are the files since: "done" was
/// true once, and the source is still there.
#[tokio::test]
async fn a_source_waits_while_the_files_it_gave_are_gone() {
    let (a, b) = (node("tr-since-a"), node("tr-since-b"));
    let deaf = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let down = deaf.clone();
    let trouble: Trouble = Arc::new(move |_, path| {
        if path.ends_with("/commit") {
            down.store(true, SeqCst);
            return Some(true);
        }
        down.load(SeqCst).then_some(false)
    });
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    let (film, away) = (b.dir.join("films/a.mkv"), b.dir.join("away"));
    typhon_engine::disk::evict_fds(std::slice::from_ref(&film));
    std::fs::rename(&film, &away).unwrap();
    deaf.store(false, SeqCst);
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "waiting");
    assert!(a.dir.join("films/a.mkv").exists());
    std::fs::rename(&away, &film).unwrap();
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "done");
}

/// Right length, wrong bytes: the length of a file proves little.
#[tokio::test]
async fn a_move_keeps_its_source_when_what_arrived_reads_wrong() {
    let (a, b) = (node("tr-rot-a"), node("tr-rot-b"));
    let first = AtomicUsize::new(0);
    let trouble: Trouble = Arc::new(move |_, p| {
        (p.ends_with("/commit") && first.fetch_add(1, SeqCst) == 0).then_some(false)
    });
    declare(&b, &a, Some(trouble)).await;
    let hash = seed(&a, "hoard", true, &content()).await;
    let v = send(&a, &hash, "hoard", "remove", "direct").await;
    run_all_once(&a).await;
    std::fs::write(b.dir.join("films/a.mkv"), vec![9; content().len()]).unwrap();
    run_all_once(&a).await;
    assert_eq!(job(&a, &v).state, "failed");
    let t = copy_of(&a, "hoard", &hash);
    assert!(!t.is_paused.load(SeqCst) && !t.is_moving());
    assert!(a.dir.join("films/a.mkv").exists());
}
