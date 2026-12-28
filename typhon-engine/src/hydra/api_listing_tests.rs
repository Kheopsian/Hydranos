//! The torrent listing the *arr stack, cross-seed and autobrr poll: what each
//! `filter` word keeps, what `category`, `hashes` and `tag` narrow to, and the
//! order and the page the answer comes in.

use super::testing::*;
use super::*;
use tower::ServiceExt;

const KEY: &str = "0123456789abcdef0123456789abcdef";
const SIZE: u64 = 16_384;

/// A single-file torrent, unique per name.
fn torrent_bytes(name: &str) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend_from_slice(format!("d6:lengthi{SIZE}e4:name{}:{name}", name.len()).as_bytes());
    info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
    let mut piece = [0xCDu8; 20];
    for (i, b) in name.bytes().enumerate().take(20) {
        piece[i] = b;
    }
    info.extend_from_slice(&piece);
    info.push(b'e');
    let announce = "https://tracker.example/announce";
    let mut out = Vec::new();
    out.extend_from_slice(format!("d8:announce{}:{announce}4:info", announce.len()).as_bytes());
    out.extend_from_slice(&info);
    out.push(b'e');
    out
}

/// Every state a qBittorrent client can be told, in one order.
const STATES: [&str; 15] = [
    "downloading",
    "stalledDL",
    "checkingDL",
    "queuedDL",
    "allocating",
    "uploading",
    "stalledUP",
    "queuedUP",
    "checkingUP",
    "pausedDL",
    "pausedUP",
    "stoppedDL",
    "stoppedUP",
    "error",
    "missingFiles",
];

fn kept(filter: &str) -> Vec<&'static str> {
    STATES
        .iter()
        .copied()
        .filter(|s| qbit_filter_matches(s, filter))
        .collect()
}

/// ⭐ Each filter word keeps exactly its states: a state one filter takes in
/// too many is a torrent a client sees in a list it did not ask for, and one
/// too few is a torrent it never sees.
#[test]
fn each_filter_word_keeps_exactly_its_states() {
    assert_eq!(kept("all"), STATES.to_vec());
    assert_eq!(
        kept("downloading"),
        [
            "downloading",
            "stalledDL",
            "checkingDL",
            "queuedDL",
            "allocating"
        ]
    );
    assert_eq!(
        kept("seeding"),
        ["uploading", "stalledUP", "queuedUP", "checkingUP"]
    );
    assert_eq!(
        kept("completed"),
        [
            "uploading",
            "stalledUP",
            "queuedUP",
            "checkingUP",
            "pausedUP",
            "stoppedUP"
        ]
    );
    let paused = ["pausedDL", "pausedUP", "stoppedDL", "stoppedUP"];
    assert_eq!(kept("paused"), paused);
    assert_eq!(kept("stopped"), paused, "qBittorrent 5's word for it");
    assert_eq!(kept("active"), ["downloading", "uploading"]);
    assert_eq!(
        kept("inactive"),
        [
            "stalledDL",
            "stalledUP",
            "pausedDL",
            "pausedUP",
            "stoppedDL",
            "stoppedUP"
        ]
    );
    assert_eq!(kept("stalled"), ["stalledDL", "stalledUP"]);
    assert_eq!(kept("stalled_uploading"), ["stalledUP"]);
    assert_eq!(kept("stalled_downloading"), ["stalledDL"]);
    assert_eq!(kept("errored"), ["error", "missingFiles"]);
    assert_eq!(
        kept("checking"),
        ["checkingDL", "checkingUP"],
        "qBittorrent's word: it listed the whole library"
    );
    assert!(
        kept("moving").is_empty(),
        "no state of the list is moving: only a torrent a job moves is"
    );
    let running: Vec<&str> = STATES
        .iter()
        .copied()
        .filter(|s| !paused.contains(s))
        .collect();
    assert_eq!(kept("resumed"), running);
    assert_eq!(kept("running"), running);
    assert_eq!(
        kept("no-such-filter"),
        STATES.to_vec(),
        "an unknown word lists everything, never an empty queue"
    );
}

/// Same-typed values are ordered on their own terms (2 before 10, not after),
/// anything else on its rendered form.
#[test]
fn listing_values_are_ordered_on_their_own_terms() {
    use serde_json::json;
    use std::cmp::Ordering::*;
    assert_eq!(qbit_value_cmp(&json!("a"), &json!("b")), Less);
    assert_eq!(qbit_value_cmp(&json!(2), &json!(10)), Less);
    assert_eq!(qbit_value_cmp(&json!(2.5), &json!(2)), Greater);
    assert_eq!(qbit_value_cmp(&json!(7), &json!(7.0)), Equal);
    assert_eq!(qbit_value_cmp(&json!(false), &json!(true)), Less);
    assert_eq!(qbit_value_cmp(&json!(null), &json!(null)), Equal);
    // A number against a string: "5" against "\"5\"", the quote sorts first.
    assert_eq!(qbit_value_cmp(&json!(5), &json!("5")), Greater);
    assert_eq!(qbit_value_cmp(&json!("5"), &json!(5)), Less);
}

async fn listing(s: &TestState, query: &str) -> Vec<serde_json::Value> {
    let req = axum::http::Request::builder()
        .method("GET")
        .uri(format!("/api/v2/torrents/info?{query}"))
        .header("X-API-Key", KEY)
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = router(s.state.clone()).oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "{query}");
    match body_json(resp).await {
        serde_json::Value::Array(rows) => rows,
        other => panic!("{query}: not a list: {other}"),
    }
}

async fn names(s: &TestState, query: &str) -> Vec<String> {
    listing(s, query)
        .await
        .iter()
        .map(|r| r["name"].as_str().unwrap().to_string())
        .collect()
}

struct Library {
    s: TestState,
    hashes: Vec<String>,
}

/// la (race, tv, tags x,y), lb (race, films, tag y, stopped), lc (hoard, tv),
/// ld (hoard, no category).
fn library(tag: &str, with_data: bool) -> Library {
    let s = state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let dir = s.dir.join("data");
    std::fs::create_dir_all(&dir).unwrap();
    let mut hashes = Vec::new();
    for (name, engine, category, tags, paused) in [
        ("la", "race", "tv", "x,y", false),
        ("lb", "race", "films", "y", true),
        ("lc", "hoard", "tv", "", false),
        ("ld", "hoard", "", "", false),
    ] {
        if with_data {
            std::fs::write(dir.join(name), vec![0u8; SIZE as usize]).unwrap();
        }
        let (hash, _) = add_torrent_bytes(
            &s.state,
            &torrent_bytes(name),
            category,
            dir.to_str().unwrap(),
            tags,
            paused,
            true,
            engine,
        )
        .expect("added");
        hashes.push(hash);
    }
    Library { s, hashes }
}

/// ⭐ A client configured with one category gets that category, from every
/// engine, and a torrent with none is listed under the engine that holds it.
#[tokio::test]
async fn a_category_scopes_the_listing_across_engines() {
    let l = library("list-category", true);
    let s = &l.s;
    assert_eq!(names(s, "category=tv&sort=name").await, ["la", "lc"]);
    assert_eq!(
        names(s, "category=tv&sort=name&reverse=true").await,
        ["lc", "la"]
    );
    assert_eq!(names(s, "category=films").await, ["lb"]);
    assert_eq!(
        names(s, "category=hoard").await,
        ["ld"],
        "no category: the engine's own name"
    );
    assert!(names(s, "category=race").await.is_empty());
    assert!(names(s, "category=nothing").await.is_empty());
    assert_eq!(names(s, "sort=name").await, ["la", "lb", "lc", "ld"]);
    let rows = listing(s, "category=tv&sort=name").await;
    assert_eq!(rows[0]["category"], "tv");
    assert_eq!(rows[0]["tags"], "x,y");
    assert_eq!(rows[0]["hash"], l.hashes[0]);
}

/// Hashes name torrents, `all` names none in particular, and a category and
/// hashes together narrow to what both say.
#[tokio::test]
async fn hashes_narrow_the_listing_and_all_is_no_filter() {
    let l = library("list-hashes", true);
    let s = &l.s;
    let (a, b, c) = (&l.hashes[0], &l.hashes[1], &l.hashes[2]);
    assert_eq!(
        names(s, &format!("hashes={a}|{b}&sort=name")).await,
        ["la", "lb"]
    );
    assert_eq!(
        names(s, &format!("hashes={}%2C{}&sort=name", a.to_uppercase(), c)).await,
        ["la", "lc"],
        "comma as well, any case"
    );
    assert_eq!(
        names(s, "hashes=all&sort=name").await,
        ["la", "lb", "lc", "ld"]
    );
    assert_eq!(names(s, &format!("hashes={a}&category=tv")).await, ["la"]);
    assert!(names(s, &format!("hashes={b}&category=tv"))
        .await
        .is_empty());
    assert!(names(s, &format!("hashes={}", "9".repeat(40)))
        .await
        .is_empty());
}

/// A tag is matched whole, and a filter word keeps the torrents whose state
/// it names: the stopped one is the paused one and the rest are running.
#[tokio::test]
async fn tags_and_state_filters_narrow_the_listing() {
    let l = library("list-filters", true);
    let s = &l.s;
    assert_eq!(names(s, "tag=y&sort=name").await, ["la", "lb"]);
    assert_eq!(names(s, "tag=x").await, ["la"]);
    assert!(names(s, "tag=xy").await.is_empty(), "whole tags only");
    assert_eq!(names(s, "filter=paused").await, ["lb"]);
    assert_eq!(names(s, "filter=stopped").await, ["lb"]);
    assert_eq!(
        names(s, "filter=running&sort=name").await,
        ["la", "lc", "ld"]
    );
    assert_eq!(
        names(s, "filter=seeding&sort=name").await,
        ["la", "lc", "ld"],
        "the one that is stopped is not seeding"
    );
    assert_eq!(
        names(s, "filter=completed&sort=name").await,
        ["la", "lb", "lc", "ld"],
        "but it is completed"
    );
    assert!(names(s, "filter=downloading").await.is_empty());
    assert!(names(s, "filter=errored").await.is_empty());
    assert_eq!(names(s, "filter=paused&tag=y").await, ["lb"]);
    assert!(names(s, "filter=paused&tag=x").await.is_empty());
}

/// The page: `offset` skips, `limit` cuts, past the end is an empty page and
/// not the whole list again, and an empty list is `[]`.
#[tokio::test]
async fn the_listing_is_paged_the_way_qbittorrent_pages_it() {
    let l = library("list-page", true);
    let s = &l.s;
    assert_eq!(names(s, "sort=name&limit=2").await, ["la", "lb"]);
    assert_eq!(names(s, "sort=name&limit=2&offset=1").await, ["lb", "lc"]);
    assert_eq!(names(s, "sort=name&offset=3").await, ["ld"]);
    assert!(names(s, "sort=name&offset=4").await.is_empty());
    assert!(names(s, "sort=name&offset=40").await.is_empty());
    assert_eq!(
        names(s, "sort=name&limit=40").await,
        ["la", "lb", "lc", "ld"]
    );
    assert_eq!(names(s, "sort=name&reverse=true&limit=1").await, ["ld"]);
}

/// A running torrent whose data is not there is the errored one, and a
/// client that asks for errors gets it and nothing else.
#[tokio::test]
async fn a_running_torrent_with_no_data_is_the_errored_one() {
    let l = library("list-errored", false);
    let s = &l.s;
    assert_eq!(
        names(s, "filter=errored&sort=name").await,
        ["la", "lc", "ld"]
    );
    assert!(names(s, "filter=seeding").await.is_empty());
    assert_eq!(
        names(s, "filter=paused").await,
        ["lb"],
        "stopped, not errored"
    );
}

/// ⭐ A torrent whose data a job is moving reads as `moving`, which Sonarr and
/// Radarr treat as still downloading: they import once the files are where
/// they stay, never from the folder being emptied. Read as seeding, they
/// hardlinked the files from the old place in the middle of the move.
#[tokio::test]
async fn a_torrent_being_moved_reads_as_moving_until_its_job_ends() {
    let l = library("list-moving", true);
    let s = &l.s;
    let la = &l.hashes[0];
    let state_of = |rows: Vec<serde_json::Value>| rows[0]["state"].as_str().unwrap().to_string();
    let before = state_of(listing(s, &format!("hashes={la}")).await);
    assert_ne!(before, "moving");

    let job = s
        .state
        .store
        .lock()
        .unwrap()
        .create_job("move_data", la, "{}", 16_384)
        .unwrap();
    assert_eq!(
        state_of(listing(s, &format!("hashes={la}")).await),
        "moving"
    );
    assert_eq!(names(s, "filter=moving").await, ["la"]);
    assert!(
        !names(s, "filter=completed")
            .await
            .contains(&"la".to_string()),
        "a torrent being moved is not completed for a client"
    );
    assert_eq!(
        state_of(listing(s, "category=tv&sort=name").await),
        "moving",
        "the category shortcut too: it is what the *arr ask"
    );

    s.state.store.lock().unwrap().job_finish(&job, "").unwrap();
    assert_eq!(state_of(listing(s, &format!("hashes={la}")).await), before);
    assert!(names(s, "filter=moving").await.is_empty());
}

/// The listing's rows as they were made up to 4.14: the engine's JSON, the
/// native row over it, the qBittorrent row over that.
fn rows_through_the_native_row(s: &TestState, engine: &str, now: i64) -> Vec<serde_json::Value> {
    let store = s.state.store.read().unwrap();
    let stored = store.facts_by_session(engine).unwrap();
    let own = store.share_limits_all().unwrap();
    let limits = crate::sharelimits::engine_limits(&s.state, engine);
    s.state
        .engines
        .get(engine)
        .unwrap()
        .manager
        .all()
        .iter()
        .map(|t| {
            let hash = typhon_engine::torrent::hex_encode(&t.info_hash);
            let facts = stored.get(&hash).cloned().unwrap_or_default();
            let raw = typhon_engine::rpc::dispatch::torrent_to_json(t);
            let native = crate::row::build(&raw, &facts, "");
            let mut row = serde_json::json!(crate::qbitrow::build(&native, engine, now));
            row["tracker"] = serde_json::json!(t.live_trackers.read()[0][0]);
            let (up, down) = t.rate_limits();
            row["up_limit"] = qbit_limit_field(up).into();
            row["dl_limit"] = qbit_limit_field(down).into();
            let (seq, ends) = t.download_order_flags();
            row["seq_dl"] = seq.into();
            row["f_l_piece_prio"] = ends.into();
            let own = own.get(&hash).copied().unwrap_or_default();
            let share = crate::sharelimits::qbit_fields(&own, &limits);
            row.as_object_mut()
                .unwrap()
                .extend(share.as_object().unwrap().clone());
            row
        })
        .collect()
}

/// ⭐ The listing reads the engine directly, and says of every torrent what
/// the native row says: same state, same dates, same paths, same figures.
#[tokio::test]
async fn a_row_read_off_the_engine_is_the_one_the_native_row_gives() {
    use std::sync::atomic::Ordering::Relaxed;
    use typhon_engine::torrent::meta::TorrentStatus;
    let l = library("list-parity", true);
    let s = &l.s;
    let find = |hash: &str| find_torrent(&s.state, hash).unwrap().1;

    // Uploading, with figures of its own, limits of its own and a clock that
    // stands still (a running one may tick between the two readings).
    let la = find(&l.hashes[0]);
    la.total_uploaded.store(123_456, Relaxed);
    la.total_downloaded.store(SIZE / 3, Relaxed);
    la.scrape_seeders.store(42, Relaxed);
    la.scrape_leechers.store(7, Relaxed);
    la.peers_connected.store(3, Relaxed);
    la.set_rate_limits(Some(1000), Some(2000));
    crate::sharelimits::set_torrent_limits(&s.state, &l.hashes[..1], Some(1.5), Some(60), Some(-1))
        .unwrap();
    // Past what a JSON integer is read back as.
    find(&l.hashes[1]).total_uploaded.store(u64::MAX, Relaxed);
    // Parked, its disk not mounted.
    let lc = find(&l.hashes[2]);
    lc.status.store(TorrentStatus::Error as u8, Relaxed);
    lc.files_absent.store(true, Relaxed);
    // Under a check.
    find(&l.hashes[3]).rechecking.store(true, Relaxed);
    for hash in &l.hashes {
        let t = find(hash);
        t.seed_since.store(0, Relaxed);
        t.seed_secs.store(90, Relaxed);
    }

    let now = now_secs();
    let mut states = Vec::new();
    for engine in ["race", "hoard"] {
        let rows = serde_json::json!(engine_qbit_rows(&s.state, engine, now, None, None));
        let want = rows_through_the_native_row(s, engine, now);
        assert_eq!(want.len(), 2);
        assert_eq!(rows, serde_json::json!(want));
        for (row, want) in rows.as_array().unwrap().iter().zip(&want) {
            assert_eq!(row.to_string(), want.to_string());
            states.push(row["state"].as_str().unwrap().to_string());
        }
    }
    states.sort();
    assert_eq!(
        states,
        ["checkingUP", "missingFiles", "stalledUP", "stoppedUP"],
        "four torrents that differ"
    );

    // The category shortcut and the walk give the same row.
    let mut walked = listing(s, &format!("hashes={}", l.hashes[0])).await;
    let mut scoped = listing(s, "category=tv&sort=name").await;
    // The one clock left running between the two calls.
    walked[0]["time_active"] = 0.into();
    scoped[0]["time_active"] = 0.into();
    assert_eq!(scoped[0], walked[0]);
    assert_eq!(walked[0]["ratio_limit"], 1.5);
    assert_eq!(walked[0]["max_seeding_time"], 60);
    assert_eq!(walked[0]["up_limit"], 1000);
}

/// Any column sorts, text or number, both ways; one that does not exist
/// leaves the list whole.
#[tokio::test]
async fn the_listing_sorts_by_any_column() {
    use std::sync::atomic::Ordering::Relaxed;
    let l = library("list-sort", true);
    let s = &l.s;
    for (hash, up) in l.hashes.iter().zip([10u64, 2, 300, 40]) {
        let t = find_torrent(&s.state, hash).unwrap().1;
        t.total_uploaded.store(up, Relaxed);
    }
    assert_eq!(names(s, "sort=uploaded").await, ["lb", "la", "ld", "lc"]);
    assert_eq!(
        names(s, "sort=uploaded&reverse=true&limit=2&offset=1").await,
        ["ld", "la"]
    );
    let mut by_hash = l.hashes.clone();
    by_hash.sort();
    let got: Vec<String> = listing(s, "sort=hash")
        .await
        .iter()
        .map(|r| r["hash"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(got, by_hash);
    assert_eq!(names(s, "sort=nothing").await.len(), 4);
}

/// ⭐ `sync/maindata` lists the rows of `torrents/info`, each under its hash
/// and without repeating it, in the sorted order it has always been written.
#[tokio::test]
async fn sync_maindata_lists_the_rows_of_torrents_info_by_hash() {
    let l = library("list-maindata", true);
    let s = &l.s;
    for hash in &l.hashes {
        let t = find_torrent(&s.state, hash).unwrap().1;
        t.seed_since.store(0, std::sync::atomic::Ordering::Relaxed);
    }
    let req = axum::http::Request::builder()
        .uri("/api/v2/sync/maindata?rid=1")
        .header("X-API-Key", KEY)
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = router(s.state.clone()).oneshot(req).await.unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    let mut main: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(text, main.to_string(), "every key in sorted order");

    let torrents = main["torrents"].as_object_mut().unwrap();
    assert_eq!(torrents.len(), 4);
    for mut row in listing(s, "").await {
        let hash = row.as_object_mut().unwrap().remove("hash").unwrap();
        let keyed = &mut torrents[hash.as_str().unwrap()];
        assert!(keyed.get("hash").is_none());
        // The one clock left running between the two calls.
        row["time_active"] = 0.into();
        keyed["time_active"] = 0.into();
        assert_eq!(row, *keyed);
    }
}
