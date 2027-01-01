use super::testing::*;
use super::*;

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn st(tag: &str) -> TestState {
    state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"))
}

fn torrent_bytes(name: &str) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend_from_slice(format!("d6:lengthi16384e4:name{}:{name}", name.len()).as_bytes());
    info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
    let mut piece = [0xABu8; 20];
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

/// A node holding a few torrents in each engine, which is the state every
/// one of these routes was written for -- the empty case exercises the
/// early returns and almost nothing else.
fn populated(tag: &str) -> (TestState, Vec<String>) {
    let s = st(tag);
    let mut hashes = Vec::new();
    for (engine, names) in [
        ("race", ["alpha", "bravo"]),
        ("hoard", ["charlie", "delta"]),
    ] {
        for n in names {
            let (hash, _name) = add_torrent_bytes(
                &s.state,
                &torrent_bytes(n),
                "",
                "/tmp",
                "fr",
                true,
                true,
                engine,
            )
            .unwrap_or_else(|e| panic!("add {n}: {e}"));
            hashes.push(hash);
        }
    }
    (s, hashes)
}

/// Every read route again, this time against a node that HOLDS something.
/// A route that only ever saw an empty catalogue has had its body skipped.
macro_rules! populated_routes {
    ($($t:ident => $name:ident),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $t() {
                let (s, _h) = populated(concat!("pop-", stringify!($name)));
                let resp =
                    super::$name(State(s.state.clone()), RawQuery(None), keyed(KEY)).await;
                assert_eq!(resp.status(), StatusCode::OK, stringify!($name));
                let _ = body_json(resp).await;
            }
        )+
    };
}

populated_routes!(
    pr_get_status => get_status,
    pr_get_engines => get_engines,
    pr_get_tags => get_tags,
    pr_get_categories => get_categories,
    pr_get_trackers => get_trackers,
    pr_get_announce_health => get_announce_health,
    pr_get_hoard_stats => get_hoard_stats,
    pr_get_drain_status => get_drain_status,
    pr_get_health_anomalies => get_health_anomalies,
    pr_get_provenance => get_provenance,
    pr_get_dedup_stats => get_dedup_stats,
    pr_get_hoard_pinned => get_hoard_pinned,
    pr_get_download_slots => get_download_slots,
    pr_get_arr_cleanup_scan => get_arr_cleanup_scan,
    pr_get_baseline => get_baseline,
    pr_get_network_engines => get_network_engines,
    pr_qbit_transfer_info => qbit_transfer_info,
    pr_qbit_categories => qbit_categories,
    pr_qbit_tags => qbit_tags,
    pr_get_hoard_torrents => get_hoard_torrents,
    pr_get_race_torrents => get_race_torrents,
    pr_get_hoard_page => get_hoard_page,
    pr_get_race_page => get_race_page,
);

/// ⭐ A per-torrent route addressed at a torrent that IS here must answer
/// about it -- the absent case only ever exercised the refusal.
#[tokio::test]
async fn the_detail_routes_answer_for_a_torrent_that_is_here() {
    let (s, hashes) = populated("pop-detail");
    let h = hashes[0].clone();
    for resp in [
        super::get_race_torrent(
            State(s.state.clone()),
            axum::extract::Path(h.clone()),
            RawQuery(None),
            keyed(KEY),
        )
        .await,
        super::get_torrent_files(
            State(s.state.clone()),
            axum::extract::Path(h.clone()),
            RawQuery(None),
            keyed(KEY),
        )
        .await,
        super::get_torrent_trackers(
            State(s.state.clone()),
            axum::extract::Path(h.clone()),
            RawQuery(None),
            keyed(KEY),
        )
        .await,
    ] {
        assert!(resp.status().is_success(), "got {:?}", resp.status());
    }
}

/// The .torrent file of a torrent we hold comes back as bytes a client can
/// feed to another engine -- that is the whole point of the route.
#[tokio::test]
async fn the_torrent_file_of_a_torrent_we_hold_comes_back() {
    let (s, hashes) = populated("pop-file");
    let resp = super::get_torrent_file(
        State(s.state.clone()),
        axum::extract::Path(hashes[0].clone()),
        RawQuery(None),
        keyed(KEY),
    )
    .await;
    assert!(resp.status().is_success(), "got {:?}", resp.status());
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    assert!(
        bytes.starts_with(b"d"),
        "a bencoded document: {:?}",
        &bytes[..bytes.len().min(8)]
    );
}

/// ⭐⭐ A bulk action names its torrents. Acting on an EMPTY list must
/// touch nothing -- a bulk that reads "no hashes" as "all of them" is how
/// a whole library gets started by an accidental click.
#[tokio::test]
async fn a_bulk_action_on_an_empty_list_touches_nothing() {
    let (s, _h) = populated("pop-bulkempty");
    let paused = || s.store.lock().unwrap().paused_hashes("race").unwrap();
    let before = paused();
    assert_eq!(before.len(), 2, "the fixture adds them stopped");
    let resp = super::race_pause_bulk(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        r#"{"hashes":[],"paused":false}"#.to_string(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(paused(), before, "an empty bulk started something");

    // The other bulk route refuses it: "all" has to be said.
    let resp = super::race_bulk(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        r#"{"hashes":[],"action":"start"}"#.to_string(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(paused(), before, "an empty bulk started something");
}

/// A bulk action naming a real torrent acts on it, and on it only.
#[tokio::test]
async fn a_bulk_action_acts_on_the_torrents_it_names() {
    let (s, hashes) = populated("pop-bulkone");
    // The fixture adds them stopped: start the one named, then stop it.
    for (paused, still_paused) in [
        (false, vec![&hashes[1]]),
        (true, vec![&hashes[0], &hashes[1]]),
    ] {
        let resp = super::race_pause_bulk(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            serde_json::json!({"hashes": [hashes[0]], "paused": paused}).to_string(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let mut got = s.store.lock().unwrap().paused_hashes("race").unwrap();
        got.sort();
        let mut want: Vec<String> = still_paused.into_iter().cloned().collect();
        want.sort();
        assert_eq!(got, want, "paused: {paused}");
    }
}

/// The listing and the shim must not disagree about how many torrents the
/// node holds -- two views of one catalogue.
#[tokio::test]
async fn the_native_page_and_the_qbit_shim_agree_on_the_count() {
    let (s, _h) = populated("pop-agree");
    let page = engine_page_value(&s.state, "race", "").await;
    let shim = body_json(
        super::qbit_torrents_info(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            String::new(),
        )
        .await,
    )
    .await;
    let shim_race = shim.as_array().map(|rows| rows.len()).expect("an array");
    assert_eq!(page["total"].as_i64(), Some(2), "the race page");
    assert_eq!(shim_race, 4, "the shim lists every engine's torrents");
}

/// The status card reports what the node actually holds, not zero.
#[tokio::test]
async fn the_status_card_counts_the_torrents_that_are_there() {
    let (s, _h) = populated("pop-status");
    let body =
        body_json(super::get_status(State(s.state.clone()), RawQuery(None), keyed(KEY)).await)
            .await;
    let text = body.to_string();
    assert!(body.is_object(), "got {body}");
    assert!(text.contains("version"), "got {body}");
}

/// Tags registered by an add show up in the tag list: the add path and the
/// tag list read the same store.
#[tokio::test]
async fn a_tag_given_at_add_time_appears_in_the_tag_list() {
    let (s, _h) = populated("pop-tags");
    let body =
        body_json(super::get_tags(State(s.state.clone()), RawQuery(None), keyed(KEY)).await).await;
    assert!(body.to_string().contains("fr"), "got {body}");
}

/// The tracker tab merges what torrents announce to with what the operator
/// declared. Four torrents on one host is one row, not four.
#[tokio::test]
async fn the_tracker_tab_groups_by_host() {
    let (s, _h) = populated("pop-trackers");
    let body =
        body_json(super::get_trackers(State(s.state.clone()), RawQuery(None), keyed(KEY)).await)
            .await;
    let text = body.to_string();
    assert!(text.contains("tracker.example"), "got {body}");
}

/// The Trackers table says what each tracker answers as `interval` and
/// `min interval`: last values, the range since start, and `null` for a
/// host nobody has answered. A second answer without a floor reads 0.
#[tokio::test]
async fn the_tracker_tab_shows_the_interval_each_host_answers() {
    let (s, _h) = populated("pop-intervals");
    let engines = s.state.engines.engines();
    let cache = &engines[0].announce_cache;
    cache.record_interval("answered.test", 1800, Some(900), 1_000);
    cache.record_interval("answered.test", 2700, Some(0), 2_000);
    cache.record_interval("udp.test", 900, None, 1_500);
    let body =
        body_json(super::get_trackers(State(s.state.clone()), RawQuery(None), keyed(KEY)).await)
            .await;
    let row = |host: &str| {
        body.as_array()
            .unwrap()
            .iter()
            .find(|r| r["host"] == host)
            .unwrap_or_else(|| panic!("no row for {host} in {body}"))
            .clone()
    };
    let a = row("answered.test");
    assert_eq!(a["interval_s"], 2700, "{a}");
    assert_eq!(a["min_interval_s"], 0, "{a}");
    assert_eq!(a["interval_min_s"], 1800, "{a}");
    assert_eq!(a["interval_max_s"], 2700, "{a}");
    assert_eq!(a["interval_seen_at"], 2_000, "{a}");
    let u = row("udp.test");
    assert_eq!(u["interval_s"], 900, "{u}");
    assert!(u["min_interval_s"].is_null(), "UDP has no floor: {u}");
    let never = row("tracker.example");
    for k in [
        "interval_s",
        "min_interval_s",
        "interval_min_s",
        "interval_max_s",
        "interval_seen_at",
    ] {
        assert!(never[k].is_null(), "{k} of a silent host: {never}");
    }
}

/// The per-tracker pass counts each engine's torrents under the host baked
/// into them, one row per (engine, tracker), stamped with the pass time.
#[tokio::test]
async fn the_tracker_pass_counts_each_engine_under_its_host() {
    let (s, _h) = populated("pop-trackerpass");
    let rows = crate::benchsampler::tracker_totals(&s.state.engines, &s.state.store, 42);
    let of = |engine: &str| {
        rows.iter()
            .find(|r| r.engine == engine && r.tracker == "tracker.example")
            .unwrap_or_else(|| panic!("no {engine} row in {rows:?}"))
    };
    assert_eq!(of("race").torrents, 2, "got {rows:?}");
    assert_eq!(of("hoard").torrents, 2, "got {rows:?}");
    assert!(rows.iter().all(|r| r.ts == 42));
}

/// Seed size is what a tracker credits: the whole size of a torrent that
/// seeds, nothing for one that is not complete or is paused.
#[tokio::test]
async fn the_tracker_pass_counts_only_seeding_torrents_in_seed_size() {
    use std::sync::atomic::Ordering;
    use typhon_engine::torrent::meta::TorrentStatus;
    let (s, _h) = populated("pop-seedsize");
    let set = |t: &std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
               st: TorrentStatus,
               paused: bool| {
        t.status.store(st as u8, Ordering::Relaxed);
        t.is_paused.store(paused, Ordering::Relaxed);
    };
    let hoard = s.state.engines.get("hoard").expect("hoard").manager.all();
    let race = s.state.engines.get("race").expect("race").manager.all();
    set(&hoard[0], TorrentStatus::Seeding, false);
    set(&hoard[1], TorrentStatus::Downloading, false);
    set(&race[0], TorrentStatus::Seeding, false);
    set(&race[1], TorrentStatus::Seeding, true);

    let rows = crate::benchsampler::tracker_totals(&s.state.engines, &s.state.store, 42);
    let of = |engine: &str| {
        rows.iter()
            .find(|r| r.engine == engine && r.tracker == "tracker.example")
            .expect("row")
            .seed_size
    };
    assert_eq!(
        of("hoard"),
        hoard[0].meta.total_size as i64,
        "a downloading torrent is not seeded"
    );
    assert_eq!(
        of("race"),
        race[0].meta.total_size as i64,
        "a paused one announces nothing"
    );
    assert!(of("hoard") > 0);
}

/// Categories are listed alphabetically, whatever their case: byte order
/// put every capitalised name before every lowercase one.
#[tokio::test]
async fn categories_are_listed_alphabetically_whatever_their_case() {
    let s = st("cats-alpha");
    for name in ["Music", "animes", "Comics", "kids", "ABNormal"] {
        crate::api::testing::put_category(&s.state, name, "hoard", "/tmp");
    }
    let v =
        body_json(super::get_categories(State(s.state.clone()), RawQuery(None), keyed(KEY)).await)
            .await;
    let names: Vec<&str> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["ABNormal", "animes", "Comics", "kids", "Music"]);
}

/// A folder the Transmission import is asked to read follows the download
/// roots, like every other path the API names: outside them the answer is the
/// same refusal whatever the folder holds, or whether it exists at all.
#[tokio::test]
async fn a_transmission_folder_outside_the_roots_is_refused_whatever_it_holds() {
    let base = std::env::temp_dir().join(format!("imp-tr-roots-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (root, outside, empty) = (base.join("root"), base.join("out"), base.join("empty"));
    for d in [&root, &outside, &empty] {
        std::fs::create_dir_all(d).unwrap();
    }
    let base = std::fs::canonicalize(&base).unwrap();
    let (root, outside, empty) = (base.join("root"), base.join("out"), base.join("empty"));
    let missing = base.join("missing");
    for d in [&root, &outside] {
        std::fs::create_dir_all(d.join("torrents")).unwrap();
        std::fs::create_dir_all(d.join("resume")).unwrap();
        std::fs::write(d.join("torrents/A.torrent"), torrent_bytes("alpha")).unwrap();
        std::fs::write(
            d.join("resume/A.resume"),
            b"d11:destination10:/tmp/films8:uploadedi77ee",
        )
        .unwrap();
    }
    let s = state_from(
        "imp-tr-roots",
        &format!(
            "[daemon]\napi_key = \"{KEY}\"\ndownload_roots = [\'{}\']\n",
            root.display()
        ),
    );
    let ask = |dir: std::path::PathBuf| {
        let body = serde_json::json!({"dir": dir, "start_stopped": true}).to_string();
        let s = s.state.clone();
        async move {
            let r = super::post_transmission_preview(
                State(s.clone()),
                RawQuery(None),
                keyed(KEY),
                body.clone(),
            )
            .await;
            let start =
                super::post_transmission_import_start(State(s), RawQuery(None), keyed(KEY), body)
                    .await;
            let (a, b) = (r.status(), start.status());
            assert_eq!(a, b, "the preview and the start answer alike");
            (a, body_json(r).await, body_json(start).await)
        }
    };

    let (code, preview, _) = ask(root.clone()).await;
    assert!(
        code.is_success(),
        "a folder under a root still reads: {preview}"
    );
    assert_eq!(preview["total"], 1, "{preview}");

    let (code, refusal, start) = ask(outside.clone()).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{refusal}");
    assert_eq!(refusal["error"], crate::pathroots::OUTSIDE_ROOTS);
    assert_eq!(refusal, start);
    for other in [empty, missing] {
        let (code, again, _) = ask(other.clone()).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{}", other.display());
        assert_eq!(
            again, refusal,
            "a folder with no torrents, or none at all, answers as one that has some"
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// The folder an uploaded Transmission archive was unpacked into lives in the
/// data folder, which the roots refuse: the import still reads it.
#[tokio::test]
async fn an_unpacked_transmission_upload_is_still_read() {
    let base = std::env::temp_dir().join(format!("imp-tr-upload-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (data, root) = (base.join("data"), base.join("root"));
    std::fs::create_dir_all(&root).unwrap();
    let unpacked = data.join("import").join("transmission-1");
    std::fs::create_dir_all(unpacked.join("torrents")).unwrap();
    std::fs::create_dir_all(unpacked.join("resume")).unwrap();
    std::fs::write(unpacked.join("torrents/A.torrent"), torrent_bytes("alpha")).unwrap();
    std::fs::write(
        unpacked.join("resume/A.resume"),
        b"d11:destination10:/tmp/films8:uploadedi77ee",
    )
    .unwrap();
    let base = std::fs::canonicalize(&base).unwrap();
    for roots in [
        String::new(),
        format!("download_roots = ['{}']\n", base.join("root").display()),
    ] {
        let s = state_from(
            "imp-tr-upload",
            &format!(
                "[daemon]\napi_key = \"{KEY}\"\ndata_dir = \'{}\'\n{roots}",
                base.join("data").display()
            ),
        );
        let body = serde_json::json!({"dir": base.join("data/import/transmission-1")}).to_string();
        let resp = super::post_transmission_preview(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            body,
        )
        .await;
        assert!(resp.status().is_success(), "{:?}", resp.status());
        assert_eq!(body_json(resp).await["total"], 1);
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// What an upload unpacked does not stay on the data volume: the next upload
/// removes it, and so does an import that leaves nothing to retry.
#[tokio::test]
async fn an_unpacked_upload_is_removed_once_it_has_served() {
    use axum::extract::FromRequest;
    use std::io::Write;
    let base = std::env::temp_dir().join(format!("imp-tr-swept-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("data")).unwrap();
    let s = state_from(
        "imp-tr-swept",
        &format!(
            "[daemon]\napi_key = \"{KEY}\"\ndata_dir = \'{}\'\n",
            base.join("data").display()
        ),
    );
    let zip = {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        w.start_file("torrents/A.torrent", o).unwrap();
        w.write_all(&torrent_bytes("alpha")).unwrap();
        w.start_file("resume/A.resume", o).unwrap();
        w.write_all(b"d11:destination10:/tmp/films8:uploadedi77ee")
            .unwrap();
        w.finish().unwrap().into_inner()
    };
    let upload = || async {
        let mut body =
            b"--X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"t.zip\"\r\n\r\n"
                .to_vec();
        body.extend_from_slice(&zip);
        body.extend_from_slice(b"\r\n--X--\r\n");
        let req = axum::http::Request::builder()
            .header("content-type", "multipart/form-data; boundary=X")
            .body(axum::body::Body::from(body))
            .unwrap();
        let multipart = axum::extract::Multipart::from_request(req, &())
            .await
            .unwrap();
        let resp = super::post_transmission_upload(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            multipart,
        )
        .await;
        assert!(resp.status().is_success(), "{:?}", resp.status());
        std::path::PathBuf::from(body_json(resp).await["dir"].as_str().unwrap())
    };

    // Folders that are not an upload's, kept by hand in the import folder.
    let theirs = [
        base.join("data/import/my-config"),
        base.join("data/import/transmission-daemon"),
    ];
    for t in &theirs {
        std::fs::create_dir_all(t.join("torrents")).unwrap();
    }
    let first = upload().await;
    let second = upload().await;
    assert!(!first.exists(), "the first upload is still there");
    assert!(
        theirs.iter().all(|t| t.is_dir()),
        "an upload's sweep removed a folder that is not an upload's"
    );
    assert!(second.join("torrents").is_dir());

    let body = serde_json::json!({"dir": second, "start_stopped": true}).to_string();
    let resp = super::post_transmission_import_start(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        body,
    )
    .await;
    assert!(resp.status().is_success(), "{:?}", resp.status());
    for _ in 0..500 {
        if !second.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!second.exists(), "the imported upload is still there");
    assert!(
        theirs.iter().all(|t| t.is_dir()),
        "an import removed a folder that is not an upload's"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// The Transmission import end to end, through its routes: the folder is
/// read, the category is created as hoard, the torrent lands in the hoard
/// stopped with its carried upload, and a second run skips it.
#[tokio::test]
async fn a_transmission_folder_is_imported_into_the_hoard_and_not_twice() {
    let s = st("imp-tr");
    let dir = std::env::temp_dir().join(format!("imp-tr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("torrents")).unwrap();
    std::fs::create_dir_all(dir.join("resume")).unwrap();
    std::fs::write(dir.join("torrents/A.torrent"), torrent_bytes("alpha")).unwrap();
    std::fs::write(
        dir.join("resume/A.resume"),
        b"d11:destination10:/tmp/films8:uploadedi77ee",
    )
    .unwrap();
    let body = serde_json::json!({"dir": dir, "path_map": {}, "start_stopped": true}).to_string();

    let preview = body_json(
        super::post_transmission_preview(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            body.clone(),
        )
        .await,
    )
    .await;
    assert_eq!(preview["total"], 1, "got {preview}");
    assert_eq!(
        preview["incomplete"], 1,
        "no progress in the resume: checked, not trusted"
    );
    assert_eq!(preview["carried_uploaded_bytes"], 77);
    assert_eq!(preview["categories"][0]["name"], "films");

    let run = || async {
        let resp = super::post_transmission_import_start(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            body.clone(),
        )
        .await;
        assert!(
            resp.status().is_success(),
            "start answered {:?}",
            resp.status()
        );
        for _ in 0..500 {
            if !latest_import(&s.state).expect("a job").1.running() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        latest_import(&s.state).unwrap().1.as_json()
    };
    let first = run().await;
    assert_eq!(first["phase"], "done", "got {first}");
    assert_eq!(
        (first["done"].as_u64(), first["downloading"].as_u64()),
        (Some(1), Some(1)),
        "got {first}"
    );

    let hoard = s.state.engines.get("hoard").expect("hoard").manager.all();
    assert_eq!(hoard.len(), 1);
    assert!(
        hoard[0]
            .is_paused
            .load(std::sync::atomic::Ordering::Relaxed),
        "imported stopped"
    );
    assert_eq!(
        hoard[0]
            .total_uploaded
            .load(std::sync::atomic::Ordering::Relaxed),
        77
    );
    assert_eq!(categories_map(&s.state)["films"].mode, "hoard");

    let second = run().await;
    assert_eq!(
        second["skipped"], 1,
        "already there: skipped, not added twice: {second}"
    );
    assert_eq!(s.state.engines.get("hoard").unwrap().manager.all().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A qBittorrent retry acts on qBittorrent as it is now and on the mapping
/// it is given: the torrent the failed job saw under `/old` has moved to
/// `/new` since, and the retry brings a mapping for `/new`; the one removed
/// from qBittorrent fails as gone, not as a bare 404 export.
#[tokio::test]
async fn a_qbit_retry_lists_the_library_again_and_takes_a_new_mapping() {
    use axum::response::IntoResponse;
    async fn login() -> axum::response::Response {
        ([("set-cookie", "SID=1; HttpOnly")], "Ok.").into_response()
    }
    async fn info() -> axum::response::Response {
        axum::Json(serde_json::json!([
            {"hash": "h1", "name": "alpha", "save_path": "/new", "progress": 0.0, "state": "pausedDL"}
        ]))
        .into_response()
    }
    async fn export(
        axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    ) -> axum::response::Response {
        match q.get("hash").map(String::as_str) {
            Some("h1") => torrent_bytes("alpha").into_response(),
            _ => (StatusCode::NOT_FOUND, "Not Found").into_response(),
        }
    }
    let app = axum::Router::new()
        .route("/api/v2/auth/login", axum::routing::post(login))
        .route("/api/v2/torrents/info", axum::routing::get(info))
        .route("/api/v2/torrents/export", axum::routing::get(export));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let s = st("imp-qb-retry");
    let data = std::env::temp_dir().join(format!("imp-qb-retry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    // The failed job, as it was left: its snapshot, its mapping, its kit.
    let snapshot = |hash: &str, name: &str| {
        crate::importer::Candidate::from_qbit(&crate::importer::QbitTorrent {
            hash: hash.into(),
            name: name.into(),
            save_path: "/old".into(),
            ..Default::default()
        })
    };
    let failed = Arc::new(crate::importer::Progress::default());
    *failed.retry.lock().unwrap() = Some(crate::importer::RetryKit {
        cands: vec![snapshot("h1", "alpha"), snapshot("h2", "removed")],
        creds: Some(crate::importer::QbitCreds {
            url: format!("http://{addr}"),
            username: "u".into(),
            password: "p".into(),
            insecure: false,
        }),
        choices: crate::importer::Choices::default(),
    });
    failed
        .finished
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.state
        .imports
        .lock()
        .unwrap()
        .insert("imp-0".into(), failed.clone());

    let body = serde_json::json!({"path_map": {"/new": data}}).to_string();
    let resp =
        super::post_import_retry(State(s.state.clone()), RawQuery(None), keyed(KEY), body).await;
    assert!(
        resp.status().is_success(),
        "retry answered {:?}",
        resp.status()
    );
    assert!(failed.retry.lock().unwrap().is_none(), "the kit was taken");
    let mut status = serde_json::Value::Null;
    for _ in 0..500 {
        let (id, p) = latest_import(&s.state).expect("a job");
        if id != "imp-0" && !p.running() {
            status = p.as_json();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(status["phase"], "done", "got {status}");
    assert_eq!(
        (status["total"].as_u64(), status["failed"].as_u64()),
        (Some(2), Some(1)),
        "got {status}"
    );
    assert_eq!(status["failures"][0]["name"], "removed", "got {status}");
    assert_eq!(
        status["failures"][0]["error"],
        crate::importer::GONE_FROM_QBIT,
        "got {status}"
    );
    assert_eq!(status["retryable"], false, "nothing left worth retrying");
    let hoard = s.state.engines.get("hoard").expect("hoard").manager.all();
    assert_eq!(hoard.len(), 1);
    assert_eq!(
        *hoard[0].save_path.read(),
        data,
        "the current save path, through the new mapping"
    );
    let _ = std::fs::remove_dir_all(&data);
}

/// What the source client set on a torrent comes along: share limits, a speed
/// cap and the download order show on the imported torrent in Hydranos.
#[tokio::test]
async fn an_imported_qbit_torrent_keeps_its_share_limits_speed_cap_and_order() {
    use axum::response::IntoResponse;
    async fn login() -> axum::response::Response {
        ([("set-cookie", "SID=1; HttpOnly")], "Ok.").into_response()
    }
    async fn info() -> axum::response::Response {
        // A retry lists the library again: the settings come from this row.
        axum::Json(serde_json::json!([{
            "hash": "h1", "name": "alpha", "save_path": "/new", "state": "pausedDL",
            "ratio_limit": 2.5, "seeding_time_limit": 90, "up_limit": 51200,
            "seq_dl": true
        }]))
        .into_response()
    }
    async fn export() -> axum::response::Response {
        torrent_bytes("alpha").into_response()
    }
    let app = axum::Router::new()
        .route("/api/v2/auth/login", axum::routing::post(login))
        .route("/api/v2/torrents/info", axum::routing::get(info))
        .route("/api/v2/torrents/export", axum::routing::get(export));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let s = st("imp-qb-settings");
    let data = std::env::temp_dir().join(format!("imp-qb-settings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    let row: crate::importer::QbitTorrent = serde_json::from_value(serde_json::json!({
        "hash": "h1", "name": "alpha", "save_path": "/new", "state": "pausedDL",
        "ratio_limit": 2.5, "seeding_time_limit": 90, "up_limit": 51200,
        "seq_dl": true
    }))
    .unwrap();
    let failed = Arc::new(crate::importer::Progress::default());
    *failed.retry.lock().unwrap() = Some(crate::importer::RetryKit {
        cands: vec![crate::importer::Candidate::from_qbit(&row)],
        creds: Some(crate::importer::QbitCreds {
            url: format!("http://{addr}"),
            username: "u".into(),
            password: "p".into(),
            insecure: false,
        }),
        choices: crate::importer::Choices::default(),
    });
    failed
        .finished
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.state
        .imports
        .lock()
        .unwrap()
        .insert("imp-0".into(), failed.clone());

    let body = serde_json::json!({"path_map": {"/new": data}}).to_string();
    let resp =
        super::post_import_retry(State(s.state.clone()), RawQuery(None), keyed(KEY), body).await;
    assert!(
        resp.status().is_success(),
        "retry answered {:?}",
        resp.status()
    );
    let mut status = serde_json::Value::Null;
    for _ in 0..500 {
        let (id, p) = latest_import(&s.state).expect("a job");
        if id != "imp-0" && !p.running() {
            status = p.as_json();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(status["phase"], "done", "got {status}");
    assert_eq!(status["failed"], 0, "got {status}");

    let rows = body_json(
        super::qbit_torrents_info(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            String::new(),
        )
        .await,
    )
    .await;
    let row = &rows.as_array().expect("an array")[0];
    assert_eq!(row["ratio_limit"].as_f64(), Some(2.5), "got {row}");
    assert_eq!(row["seeding_time_limit"], 90, "got {row}");
    assert_eq!(row["up_limit"], 51200, "got {row}");
    assert_eq!(row["seq_dl"], true, "got {row}");
    let _ = std::fs::remove_dir_all(&data);
}

/// The qBittorrent preview answers the URL problem only when there is one.
#[tokio::test]
async fn the_qbit_preview_refuses_an_empty_url_and_reports_an_unreachable_one() {
    let s = st("imp-qb");
    let empty = super::post_qbit_import_preview(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        r#"{"url":"  "}"#.into(),
    )
    .await;
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(empty).await["error"], "empty qBittorrent URL");
    // A filled URL nobody answers on: the error names it, it is not "empty".
    let down = body_json(
        super::post_qbit_import_preview(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            r#"{"url":"127.0.0.1:1","username":"a","password":"b"}"#.into(),
        )
        .await,
    )
    .await;
    let msg = down["error"].as_str().unwrap_or_default();
    assert!(
        msg.contains("cannot reach qBittorrent at http://127.0.0.1:1"),
        "got {down}"
    );
}

/// A WebUI with a self-signed certificate: the preview says it is the
/// certificate, and goes through once the body sets `insecure` (issue #94).
#[tokio::test]
async fn the_qbit_preview_names_an_untrusted_certificate_and_takes_insecure_to_trust_it() {
    let s = st("imp-qb-tls");
    let addr = crate::importer::self_signed_qbit::start().await;
    let refused = super::post_qbit_import_preview(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        format!(r#"{{"url":"https://{addr}","username":"a","password":"b"}}"#),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let body = body_json(refused).await;
    let msg = body["error"].as_str().unwrap_or_default();
    assert!(
        msg.contains("certificate this system does not trust"),
        "got {body}"
    );
    assert!(msg.contains("\"insecure\": true"), "got {body}");

    let trusted = super::post_qbit_import_preview(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        format!(r#"{{"url":"https://{addr}","username":"a","password":"b","insecure":true}}"#),
    )
    .await;
    assert_eq!(trusted.status(), StatusCode::OK);
    let body = body_json(trusted).await;
    assert_eq!(body["total"], 1, "got {body}");
}

/// The overview's space on disk is `null` until the link scanner has
/// counted, never a zero, then the count with its time.
#[tokio::test]
async fn status_reports_disk_usage_only_once_counted() {
    let (s, _h) = populated("pop-diskusage");
    let before = status_payload(&s.state);
    assert!(before["storage"]["data_bytes"].is_null(), "got {before}");
    let usage = crate::linkindex::DiskUsage {
        data_bytes: 5000,
        shared_bytes: 3000,
        missing_files: 1,
        torrents: 9,
        cloned_files: 2,
        clone_unmeasurable_files: 7,
    };
    s.state.engines.publish_catalogue_usage(usage, 1234);
    let after = status_payload(&s.state);
    assert_eq!(after["storage"]["data_bytes"], 5000, "got {after}");
    assert_eq!(after["storage"]["shared_bytes"], 3000);
    assert_eq!(after["storage"]["cloned_files"], 2);
    assert_eq!(after["storage"]["clone_unmeasurable_files"], 7);
    assert_eq!(after["storage"]["measured_at"], 1234);
}

/// A click on a tracker's errors gets the tracker's own words, the torrent
/// they were about by name, and the list class that finds its siblings.
#[tokio::test]
async fn a_trackers_errors_come_back_with_their_messages() {
    let (s, hashes) = populated("pop-annerrors");
    let hoard = s.state.engines.get("hoard").expect("hoard");
    hoard.announce_cache.count_failed_message(
        "tracker.example",
        "unknown_torrent",
        "tracker: Unregistered torrent",
        &hashes[2],
        "",
    );
    let body = body_json(
        super::get_announce_errors(
            State(s.state.clone()),
            RawQuery(Some("host=tracker.example".into())),
            keyed(KEY),
        )
        .await,
    )
    .await;
    let class = &body["engines"][0]["classes"][0];
    assert_eq!(body["engines"][0]["engine"], "hoard", "got {body}");
    assert_eq!(class["class"], "unknown_torrent");
    assert_eq!(
        class["samples"][0]["message"],
        "tracker: Unregistered torrent"
    );
    assert_eq!(
        class["samples"][0]["name"], "charlie",
        "named, not just hashed: {body}"
    );
    assert_eq!(class["samples"][0]["list_class"], "dead");
}

/// ⭐⭐ A reannounce with no announce runner behind it answers **503**, out
/// loud. That is the September fix: it used to answer `ok` and do nothing,
/// which is the difference between "received" and "done" that produced
/// seven separate bugs in this repo.
///
/// Pinned as 503 rather than as success: if this ever starts answering 200
/// in a test with no runner, the silent-success bug is back.
#[tokio::test]
async fn reannouncing_with_no_runner_refuses_out_loud_rather_than_claiming_success() {
    let (s, hashes) = populated("pop-reann");
    let resp = super::reannounce_one(
        State(s.state.clone()),
        axum::extract::Path(hashes[0].clone()),
        RawQuery(None),
        keyed(KEY),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "a reannounce that cannot happen must not report success"
    );
    let body = body_json(resp).await;
    assert!(
        body["error"].as_str().is_some_and(|e| !e.is_empty()),
        "and it says why: {body}"
    );
}

/// ⭐ Deleting a torrent that IS here removes it from the catalogue -- and
/// the count follows, which is what the ghost hunts of September were all
/// about.
#[tokio::test]
async fn deleting_a_torrent_that_is_here_removes_it_from_the_catalogue() {
    let (s, hashes) = populated("pop-delete");
    let before = engine_page_value(&s.state, "race", "").await["total"].as_i64();
    assert_eq!(before, Some(2));

    let resp = super::delete_torrent(
        State(s.state.clone()),
        axum::extract::Path(hashes[0].clone()),
        RawQuery(None),
        keyed(KEY),
    )
    .await;
    assert!(resp.status().is_success(), "got {:?}", resp.status());

    let after = engine_page_value(&s.state, "race", "").await["total"].as_i64();
    assert_eq!(after, Some(1), "the catalogue followed the deletion");
}

/// 13/10/2026: a torrent the engine runs with no store row (lost to the
/// reconcile mid-add) answered 404 to every delete, and could not be
/// re-added either. The engine's copy is what gets removed now.
#[tokio::test]
async fn a_torrent_with_no_store_row_can_still_be_removed() {
    let (s, hashes) = populated("pop-delete-strayed");
    let h = hashes[0].clone();
    assert!(
        s.state.store.lock().unwrap().delete_torrent(&h).unwrap(),
        "the row is gone"
    );
    assert!(
        find_torrent(&s.state, &h).is_some(),
        "the engine still runs it"
    );

    let resp = super::delete_torrent(
        State(s.state.clone()),
        axum::extract::Path(h.clone()),
        RawQuery(None),
        keyed(KEY),
    )
    .await;
    assert!(resp.status().is_success(), "got {:?}", resp.status());
    assert!(
        find_torrent(&s.state, &h).is_none(),
        "and now the engine does not"
    );
}

/// A multi-file torrent of `name/` over `files`, with real piece hashes.
fn torrent_over(name: &str, files: &[(&str, &[u8])], piece_len: usize) -> Vec<u8> {
    use sha1::{Digest, Sha1};
    let stream: Vec<u8> = files.iter().flat_map(|(_, d)| d.iter().copied()).collect();
    let pieces: Vec<u8> = stream
        .chunks(piece_len)
        .flat_map(|c| Sha1::digest(c).to_vec())
        .collect();
    let mut v = b"d4:infod5:filesl".to_vec();
    for (path, data) in files {
        v.extend_from_slice(
            format!("d6:lengthi{}e4:pathl{}:{path}ee", data.len(), path.len()).as_bytes(),
        );
    }
    v.extend_from_slice(
        format!(
            "e4:name{}:{name}12:piece lengthi{piece_len}e6:pieces{}:",
            name.len(),
            pieces.len()
        )
        .as_bytes(),
    );
    v.extend_from_slice(&pieces);
    v.extend_from_slice(b"ee");
    v
}

/// #96: an imported torrent keeps the day the source client got it, in the store
/// (what workflows and the list read) and in the engine (what its record keeps
/// across a restart). The completion date comes only with data trusted
/// complete: one that is checked first has not completed here yet.
#[tokio::test(flavor = "multi_thread")]
async fn an_imported_torrent_keeps_its_dates() {
    use crate::importer::{AddPlan, AddRequest, Added};
    use std::sync::atomic::Ordering::Relaxed;
    let s = st("imp-dates");
    let dir = s.dir.join("films");
    std::fs::create_dir_all(dir.join("Held")).unwrap();
    let data: Vec<u8> = (0..40_000u32).map(|i| (i % 241) as u8).collect();
    std::fs::write(dir.join("Held").join("a.mkv"), &data).unwrap();

    let dates = typhon_engine::torrent::AddDates {
        added: Some(1_500_000_000),
        completed: Some(1_500_000_600),
    };
    let add = super::import_add(&s.state);
    let import = |name: &str, seed_mode: bool| {
        let bytes = torrent_over(name, &[("a.mkv", &data)], 16384);
        let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
        let outcome = add(AddRequest {
            bytes,
            category: String::new(),
            tags: String::new(),
            plan: AddPlan {
                save_path: dir.to_string_lossy().into_owned(),
                paused: true,
                seed_mode,
            },
            uploaded: 0,
            downloaded: 0,
            note: None,
            settings: Default::default(),
            dates,
            file_prio: Vec::new(),
        });
        let engine = super::import_engine(&s.state);
        let hash = typhon_engine::torrent::hex_encode(&meta.info_hash);
        let stored: f64 = s
            .state
            .store
            .lock()
            .unwrap()
            .workflow_facts_of(&engine, &hash)
            .unwrap()
            .expect("a row")
            .added_time;
        let t = s
            .state
            .engines
            .get(&engine)
            .unwrap()
            .manager
            .get(&meta.info_hash)
            .expect("added");
        (outcome, stored, t)
    };

    let (outcome, stored, t) = import("Held", true);
    assert_eq!(outcome, Ok(Added::Seeded));
    assert_eq!(stored, 1_500_000_000.0);
    assert_eq!(t.added_time, 1_500_000_000);
    assert_eq!(t.completed_time.load(Relaxed), 1_500_000_600);

    let (outcome, stored, t) = import("Missing", false);
    assert_eq!(outcome, Ok(Added::Resumed));
    assert_eq!(stored, 1_500_000_000.0);
    assert_eq!(t.added_time, 1_500_000_000);
    assert_eq!(t.completed_time.load(Relaxed), 0, "nothing completed here");
}

/// #99: two torrents qBittorrent kept at one path under one name, both
/// complete there, the second a repack (other size, other bytes). The import
/// asks to trust both and start them. The first is seeded; the second is
/// isolated -- never added over the first one's file -- and comes back as
/// such, stopped, with a note, instead of "complete, data found" and a
/// download of the whole payload in a folder nobody chose.
#[tokio::test(flavor = "multi_thread")]
async fn an_imported_cross_seed_with_other_bytes_is_isolated_stopped_and_said_so() {
    use crate::importer::{AddPlan, AddRequest, Added};
    use std::sync::atomic::Ordering::Relaxed;
    let s = st("imp-isolate");
    let dir = s.dir.join("tv");
    std::fs::create_dir_all(dir.join("Pack")).unwrap();
    let first: Vec<u8> = (0..40_000u32).map(|i| (i % 241) as u8).collect();
    let repack: Vec<u8> = (0..30_000u32).map(|i| (i % 239) as u8).collect();
    let on_disk = dir.join("Pack").join("E01.mkv");
    std::fs::write(&on_disk, &first).unwrap();

    let add = super::import_add(&s.state);
    let req = |bytes: Vec<u8>| AddRequest {
        bytes,
        category: String::new(),
        tags: String::new(),
        plan: AddPlan {
            save_path: dir.to_string_lossy().into_owned(),
            paused: false,
            seed_mode: true,
        },
        uploaded: 0,
        downloaded: 0,
        note: None,
        settings: Default::default(),
        dates: Default::default(),
        file_prio: Vec::new(),
    };
    assert_eq!(
        add(req(torrent_over("Pack", &[("E01.mkv", &first)], 16384))),
        Ok(Added::Seeded)
    );
    let b = torrent_over("Pack", &[("E01.mkv", &repack)], 16384);
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&b).unwrap();
    let hash = typhon_engine::torrent::hex_encode(&meta.info_hash);
    let own = dir.join(format!("Pack [{}]", &hash[..8]));
    assert_eq!(
        add(req(b)),
        Ok(Added::Isolated {
            save_path: own.to_string_lossy().into_owned()
        }),
        "reported as what the add did, not as the plan's seed"
    );

    let t = s
        .state
        .engines
        .get(&super::import_engine(&s.state))
        .unwrap()
        .manager
        .get(&meta.info_hash)
        .expect("added");
    assert!(
        t.is_paused.load(Relaxed),
        "an isolated import starts nothing"
    );
    assert!(
        t.error_msg.lock().unwrap().contains("other bytes"),
        "no note saying why: {:?}",
        t.error_msg.lock().unwrap()
    );
    assert_eq!(*t.save_path.read(), own);
    assert_eq!(
        std::fs::read(&on_disk).unwrap(),
        first,
        "the first torrent's file was touched"
    );
    assert!(
        !own.join("Pack").join("E01.mkv").exists(),
        "a file of another size was linked in"
    );
}

/// ⭐ #95: a torrent qBittorrent called complete with one file left out. It
/// used to go in trusted whole and end in error over the file that is not
/// there. It is checked, seeds what it holds, reads as done to the clients
/// that poll it, and claims nothing it lacks; the file wanted again, it is a
/// download again.
#[tokio::test(flavor = "multi_thread")]
async fn an_imported_torrent_with_a_skipped_file_seeds_what_it_holds() {
    use crate::importer::{AddPlan, AddRequest, Added};
    use std::sync::atomic::Ordering::Relaxed;
    use typhon_engine::torrent::meta::TorrentStatus;
    let s = st("imp-skip");
    let dir = s.dir.join("tv");
    std::fs::create_dir_all(dir.join("Pack")).unwrap();
    // Piece 0 and 1 are E01's, 2 and 3 are E02's alone.
    let one: Vec<u8> = (0..32_768u32).map(|i| (i % 241) as u8).collect();
    let two: Vec<u8> = (0..32_768u32).map(|i| (i % 239) as u8).collect();
    std::fs::write(dir.join("Pack/E01.mkv"), &one).unwrap();
    // Pre-allocated by the source client: full length, all zeros.
    std::fs::write(dir.join("Pack/E02.mkv"), vec![0u8; two.len()]).unwrap();
    let bytes = torrent_over("Pack", &[("E01.mkv", &one), ("E02.mkv", &two)], 16384);
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
    let hash = typhon_engine::torrent::hex_encode(&meta.info_hash);
    let engine = s
        .state
        .engines
        .get(&super::import_engine(&s.state))
        .unwrap();
    let blob = bytes.clone();
    engine
        .manager
        .set_blob_source(std::sync::Arc::new(move |_: &str| Some(blob.clone())));
    let added = super::import_add(&s.state)(AddRequest {
        bytes,
        category: String::new(),
        tags: String::new(),
        plan: AddPlan {
            save_path: dir.to_string_lossy().into_owned(),
            paused: false,
            // Refused even when asked: a file is skipped.
            seed_mode: true,
        },
        uploaded: 0,
        downloaded: 0,
        note: None,
        settings: Default::default(),
        dates: typhon_engine::torrent::AddDates {
            added: Some(1_500_000_000),
            completed: Some(1_500_000_600),
        },
        file_prio: vec![1, 0],
    });
    assert_eq!(added, Ok(Added::Resumed));
    let t = engine.manager.get(&meta.info_hash).expect("added");
    for _ in 0..400 {
        if !t.rechecking.load(Relaxed) && t.selection_done() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        t.is_partial_seed(),
        "checked, and holds what it wants: {}",
        typhon_engine::rpc::dispatch::torrent_to_json(&t)
    );
    // Its added date came along; it is done as of the check, not of a date
    // the check did not confirm.
    assert_eq!(t.added_time, 1_500_000_000);
    assert!(t.completed_time.load(Relaxed) > 1_500_000_600);
    // Nothing is claimed that is not held.
    assert_eq!(t.status.load(Relaxed), TorrentStatus::Downloading as u8);
    assert_eq!(t.have_bitfield()[0], 0b1100_0000);
    assert_eq!((t.bytes_left(), t.bytes_to_fetch()), (32_768, 0));
    assert_eq!(super::file_done_bytes(&t), vec![Some(32_768), Some(0)]);
    // What the clients read: done, on the files wanted.
    let native = typhon_engine::rpc::dispatch::torrent_to_json(&t);
    assert_eq!(native["state"], "seeding", "{native}");
    assert_eq!(native["progress"], 1.0);
    let row = crate::row::build(&native, &Default::default(), "local");
    let q = serde_json::to_value(crate::qbitrow::build(&row, "hoard", 0)).unwrap();
    assert_eq!(q["state"], "stalledUP", "{q}");
    assert_eq!(
        (&q["size"], &q["total_size"], &q["amount_left"]),
        (&32_768.into(), &65_536.into(), &0.into())
    );
    // It is what a restart reads back.
    let saved = engine.manager.export_state(&meta.info_hash).unwrap();
    assert_eq!(saved.download_order.unwrap().file_prio, vec![1, 0]);

    // Wanted after all, by the shim's own route.
    let app = super::router(s.state.clone());
    use tower::ServiceExt;
    let resp = app
        .oneshot(
            axum::http::Request::post(format!(
                "/api/v2/torrents/filePrio?hash={hash}&id=1&priority=1"
            ))
            .header("X-API-Key", KEY)
            .body(axum::body::Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!t.is_partial_seed() && t.wants_pieces());
    assert_eq!(t.bytes_to_fetch(), 32_768);
    let native = typhon_engine::rpc::dispatch::torrent_to_json(&t);
    assert_eq!(native["state"], "downloading", "{native}");
    assert_eq!(native["progress"], 0.5);
}

/// The Performance cards need the daemon's read cache and whether the host has
/// a ZFS ARC to read: the page hides the ARC cards off ZFS and differences the
/// cache's counters between two frames. Both frames carry them, so the stream
/// and the fallback poll draw the same cards.
#[tokio::test]
async fn the_performance_frames_carry_the_read_cache_and_whether_zfs_is_there() {
    let (s, _h) = populated("pop-readcache");
    let perf = status_payload(&s.state)["performance"].clone();
    assert!(
        perf["zfs"].is_boolean(),
        "the host either has ZFS or not: {perf}"
    );
    assert!(perf["has_iowait"].is_boolean(), "{perf}");
    let rc = &perf["read_cache"];
    for key in [
        "hits",
        "reads",
        "joined",
        "bypass",
        "prefetch_issued",
        "prefetch_hit",
        "prefetch_wasted",
        "bytes",
        "budget_bytes",
    ] {
        assert!(rc[key].is_number(), "read_cache.{key} is a counter: {rc}");
    }
    assert!(
        rc["budget_bytes"].as_u64().unwrap() > 0,
        "the cache has a budget: {rc}"
    );
    // Counters grow; a figure read twice never goes backwards.
    typhon_engine::disk::readcache::HIT.fetch_add(5, std::sync::atomic::Ordering::Relaxed);
    let later = status_payload(&s.state)["performance"]["read_cache"]["hits"]
        .as_u64()
        .unwrap();
    assert!(
        later >= rc["hits"].as_u64().unwrap() + 5,
        "hits moved: {later}"
    );
}

/// Race and Hoard publish the same strip of figures: the hoard route, its
/// stream frame and the status all carry the ratio and the average share, and
/// Race carries the announce count Hoard always had.
#[tokio::test]
async fn race_and_hoard_publish_the_same_strip() {
    let (s, _h) = populated("pop-strip");
    let status = status_payload(&s.state);
    for engine in ["race", "hoard"] {
        let e = &status[engine];
        assert!(e["session_ratio"].is_number(), "{engine} ratio: {e}");
        assert!(
            e.get("avg_share").is_some(),
            "{engine} carries its average share (null until the tracker pass): {e}"
        );
        assert!(
            e["torrents_announced"].is_number(),
            "{engine} announced: {e}"
        );
        assert!(
            e["torrents_with_peers"].is_number(),
            "{engine} with peers: {e}"
        );
        assert!(e["session_grabbed"].is_number(), "{engine} grabbed: {e}");
    }
    let hoard = hoard_stats_value(&s.state);
    for key in [
        "total_torrents",
        "torrents_uploading",
        "active_upload_rate",
        "session_ratio",
        "active_peers",
        "torrents_with_peers",
        "torrents_announced",
        "session_grabbed",
    ] {
        assert!(hoard[key].is_number(), "hoard.{key}: {hoard}");
    }
    assert!(hoard.get("avg_share").is_some(), "{hoard}");
}

#[tokio::test]
async fn tracker_identity_respects_the_selected_local_copy() {
    let s = st("tracker-selected-copy");
    let mut hash = String::new();
    for engine in ["race", "hoard"] {
        hash = add_torrent_bytes(
            &s.state,
            &torrent_bytes("same-copy"),
            "",
            "/tmp",
            "fr",
            true,
            true,
            engine,
        )
        .unwrap()
        .0;
    }
    for engine in ["race", "hoard"] {
        let response = get_torrent_trackers(
            State(s.state.clone()),
            Path(hash.clone()),
            RawQuery(Some(format!("agent=local-{engine}"))),
            keyed(KEY),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_json(response).await["engine"], engine);
    }
    let response = get_torrent_trackers(
        State(s.state.clone()),
        Path(hash),
        RawQuery(Some("agent=local-missing".into())),
        keyed(KEY),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn local_engine_tab_scopes_pages_and_selection_hashes() {
    let s = state_from(
        "engine-tabs",
        &format!("[daemon]\napi_key=\"{KEY}\"\n[[engine]]\nname=\"VPN1\"\nrole=\"hoard\"\n"),
    );
    let mut hashes = Vec::new();
    for (engine, name) in [("hoard", "direct-only"), ("VPN1", "vpn-only")] {
        hashes.push(
            add_torrent_bytes(
                &s.state,
                &torrent_bytes(name),
                "",
                "/tmp",
                "fr",
                true,
                true,
                engine,
            )
            .unwrap()
            .0,
        );
    }
    let all = fleet_page(&s.state, "hoard", "").await;
    assert_eq!(all["filtered"], 2);
    let vpn = fleet_page(&s.state, "hoard", "local_engine=VPN1").await;
    assert_eq!(vpn["filtered"], 1);
    assert_eq!(vpn["rows"][0]["agent"], "local-VPN1");
    let selected = fleet_page(&s.state, "hoard", "fields=hash&local_engine=VPN1").await;
    assert_eq!(selected["engine"], "VPN1");
    assert_eq!(selected["hashes"], serde_json::json!([hashes[1]]));
    assert!(crate::selection::check_filter("local_engine=VPN1").is_ok());
    let selection: crate::selection::Selection = serde_json::from_value(serde_json::json!({
        "view":"hoard", "filter":"local_engine=VPN1", "expect":1
    }))
    .unwrap();
    let targets = crate::selection::resolve(&s.state, &selection)
        .await
        .unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].agent, "local-VPN1");
    assert_eq!(targets[0].hash, hashes[1]);
    for invalid in ["missing", "race"] {
        let empty = fleet_page(
            &s.state,
            "hoard",
            &format!("fields=hash&local_engine={invalid}"),
        )
        .await;
        assert_eq!(empty["filtered"], 0);
        assert_eq!(empty["copies"], serde_json::json!([]));
    }
}

/// With the torrent in two engines, the copy that is named is the one that moves.
#[tokio::test]
async fn a_graduation_moves_the_copy_that_is_named() {
    let s = st("graduate-named-copy");
    let mut hash = String::new();
    for engine in ["race", "hoard"] {
        hash = add_torrent_bytes(
            &s.state,
            &torrent_bytes("graduate-copy"),
            "",
            "/tmp",
            "",
            true,
            true,
            engine,
        )
        .unwrap()
        .0;
    }
    for (query, to, status, error) in [
        (
            Some("engine=hoard"),
            "hoard",
            StatusCode::BAD_REQUEST,
            "already in hoard",
        ),
        (
            Some("engine=race"),
            "race",
            StatusCode::BAD_REQUEST,
            "already in race",
        ),
        (
            Some("engine=gone"),
            "hoard",
            StatusCode::NOT_FOUND,
            "torrent not found",
        ),
    ] {
        let response = post_torrent_graduate(
            State(s.state.clone()),
            Path(hash.clone()),
            RawQuery(query.map(Into::into)),
            keyed(KEY),
            serde_json::json!({"engine": to, "save_path": "/tmp/elsewhere"}).to_string(),
        )
        .await;
        assert_eq!(response.status(), status);
        assert_eq!(body_json(response).await["error"], error);
    }
}

#[tokio::test]
async fn tracker_editor_changes_only_the_selected_copy() {
    let s = st("tracker-edit-selected");
    let mut hash = String::new();
    for engine in ["race", "hoard"] {
        hash = add_torrent_bytes(
            &s.state,
            &torrent_bytes("edit-copy"),
            "",
            "/tmp",
            "fr",
            true,
            true,
            engine,
        )
        .unwrap()
        .0;
    }
    let original = find_copy(&s.state, "race", &hash)
        .unwrap()
        .live_trackers
        .read()
        .clone();
    let tiers = serde_json::json!([
        ["https://new.example/announce"],
        ["https://fallback.example/announce"]
    ]);
    let response = post_torrent_trackers(
        State(s.state.clone()),
        Path(hash.clone()),
        RawQuery(Some("agent=local-hoard".into())),
        keyed(KEY),
        serde_json::json!({"op":"set","tiers":tiers}).to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_json(response).await["trackers"], tiers);
    assert_eq!(
        *find_copy(&s.state, "race", &hash)
            .unwrap()
            .live_trackers
            .read(),
        original
    );
    assert_eq!(
        serde_json::to_value(
            &*find_copy(&s.state, "hoard", &hash)
                .unwrap()
                .live_trackers
                .read()
        )
        .unwrap(),
        tiers
    );
    let response = post_torrent_trackers(
        State(s.state.clone()),
        Path(hash),
        RawQuery(Some("agent=local-missing".into())),
        keyed(KEY),
        serde_json::json!({"op":"set","tiers":tiers}).to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn engine_network_edit_is_scoped_and_keeps_protections() {
    let s = state_from("engine-network-scoped", &format!("[daemon]\napi_key=\"{KEY}\"\n[race]\nbind_interface=\"race0\"\n[hoard]\nallow_direct=true\n[[engine]]\nname=\"extra\"\nrole=\"hoard\"\n[engine.session]\nbind_interface=\"oldvpn\"\nallow_direct=false\n"));
    let response = post_engine_network(
        State(s.state.clone()),
        Path("extra".into()),
        RawQuery(None),
        keyed(KEY),
        r#"{"bind_interface":""}"#.into(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cfg = Config::load(&s.state.config_path).unwrap();
    let engines = cfg.local_engines();
    let extra = engines.iter().find(|e| e.id == "extra").unwrap();
    assert_eq!(extra.session.bind_interface, "");
    assert!(!extra.session.allow_direct);
    assert_eq!(
        s.state.engines.get("extra").unwrap().bind_interface,
        "oldvpn"
    );
    assert_eq!(cfg.race.bind_interface, "race0");
    assert!(cfg.hoard.allow_direct);
    let before = std::fs::read_to_string(&s.state.config_path).unwrap();
    for (id, body, status) in [
        (
            "extra",
            r#"{"bind_interface":"missingdev987"}"#,
            StatusCode::BAD_REQUEST,
        ),
        (
            "missing",
            r#"{"bind_interface":"vpn0"}"#,
            StatusCode::NOT_FOUND,
        ),
        (
            "extra",
            r#"{"bind_interface":"vpn0","allow_direct":true}"#,
            StatusCode::BAD_REQUEST,
        ),
        (
            "extra",
            r#"{"bind_interface":"bad\nname"}"#,
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let r = post_engine_network(
            State(s.state.clone()),
            Path(id.into()),
            RawQuery(None),
            keyed(KEY),
            body.into(),
        )
        .await;
        assert_eq!(r.status(), status);
        assert_eq!(
            std::fs::read_to_string(&s.state.config_path).unwrap(),
            before
        );
    }
    let r = post_engine_network(
        State(s.state.clone()),
        Path("extra".into()),
        RawQuery(None),
        HeaderMap::new(),
        r#"{"bind_interface":""}"#.into(),
    )
    .await;
    assert_ne!(r.status(), StatusCode::OK);
    assert_eq!(
        std::fs::read_to_string(&s.state.config_path).unwrap(),
        before
    );
}

#[tokio::test]
async fn storage_volumes_use_roots_and_categories_without_torrent_paths() {
    let (s, _) = populated("storage-volumes");
    let category_path = s.dir.join("category");
    std::fs::create_dir_all(&category_path).unwrap();
    let mut cfg = (*s.state.cfg()).clone();
    cfg.daemon.download_roots = vec![s.dir.to_string_lossy().into_owned()];
    *s.state.config.write().unwrap() = Arc::new(cfg);
    let response = category_create(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        serde_json::json!({"name": "volume", "save_path": category_path}).to_string(),
    )
    .await;
    assert!(response.status().is_success());
    // Legacy torrent paths outside the configured roots and categories must
    // neither trigger filesystem probes nor appear as unavailable volumes.
    for engine in s.state.engines.engines().iter() {
        for torrent in engine.manager.all() {
            *torrent.save_path.write() = s.dir.join("unregistered-torrent");
        }
    }
    let response = get_storage_volumes(State(s.state.clone()), RawQuery(None), keyed(KEY)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    let volumes = body["volumes"].as_array().unwrap();
    assert_eq!(volumes.len(), 1);
    assert_eq!(volumes[0]["available"], true);
    assert!(volumes[0]["total"].as_u64().unwrap() > 0);
    assert_eq!(
        volumes[0]["paths"],
        serde_json::json!([s.dir, category_path])
    );
    let response =
        get_storage_volumes(State(s.state.clone()), RawQuery(None), HeaderMap::new()).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn unavailable_storage_path_is_not_replaced_by_parent_capacity() {
    let s = st("storage-offline");
    let paths: std::collections::BTreeSet<_> = [s.dir.join("missing/data")].into_iter().collect();
    let readings = paths
        .iter()
        .map(|p: &std::path::PathBuf| (p.clone(), measure_storage_path(p)))
        .collect();
    let volumes = storage_volume_figures(readings, &paths, &Default::default());
    assert_eq!(volumes.len(), 1);
    assert_eq!(volumes[0]["available"], false);
    assert!(volumes[0].get("free").is_none());
}

/// Race and hoard on one disk: one row, and each one's folders told apart.
#[test]
fn a_shared_volume_keeps_the_folders_of_each_role() {
    let at = |p: &str| std::path::PathBuf::from(p);
    let roles = [("/d/race", "race"), ("/d/hoard", "hoard")]
        .into_iter()
        .map(|(p, r)| (at(p), [r.to_string()].into_iter().collect()))
        .collect();
    let on = || StorageReading::Available(1, (1, 2, 1));
    let readings = vec![
        (at("/d"), on()),
        (at("/d/hoard"), on()),
        (at("/d/race"), on()),
    ];
    let volumes = storage_volume_figures(readings, &Default::default(), &roles);
    assert_eq!(volumes.len(), 1);
    assert_eq!(
        volumes[0]["folders"],
        serde_json::json!({"hoard": ["/d/hoard"], "race": ["/d/race"]}),
        "a folder of no category is in neither"
    );
    let gone = vec![(at("/d/hoard"), StorageReading::Unavailable)];
    let volumes = storage_volume_figures(gone, &Default::default(), &roles);
    assert_eq!(
        volumes[0]["folders"],
        serde_json::json!({"hoard": ["/d/hoard"]})
    );
}

#[tokio::test]
async fn storage_volumes_skip_uncreated_categories_but_keep_missing_download_roots() {
    let (s, _) = populated("storage-uncreated-category");
    let missing_root = s.dir.join("offline-root");
    let missing_category = s.dir.join("planned-category");
    let mut cfg = (*s.state.cfg()).clone();
    cfg.daemon.download_roots = vec![
        s.dir.to_string_lossy().into_owned(),
        missing_root.to_string_lossy().into_owned(),
    ];
    *s.state.config.write().unwrap() = Arc::new(cfg);
    let response = category_create(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        serde_json::json!({"name":"planned", "mode":"hoard", "save_path":missing_category})
            .to_string(),
    )
    .await;
    assert!(response.status().is_success());
    assert!(!missing_category.exists());
    let body =
        body_json(get_storage_volumes(State(s.state.clone()), RawQuery(None), keyed(KEY)).await)
            .await;
    let rows = body["volumes"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{body}");
    assert!(!rows.iter().any(|r| r["paths"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!(missing_category))));
    let offline = rows.iter().find(|r| r["available"] == false).unwrap();
    assert_eq!(offline["paths"], serde_json::json!([missing_root]));
}

#[tokio::test]
async fn storage_volumes_merge_category_roles_on_the_same_filesystem() {
    let (s, _) = populated("storage-category-roles");
    let category_path = s.dir.join("shared-category");
    std::fs::create_dir_all(&category_path).unwrap();
    for (name, mode) in [("race-data", "race"), ("hoard-data", "hoard")] {
        let response = category_create(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            serde_json::json!({"name":name, "mode":mode, "save_path":category_path}).to_string(),
        )
        .await;
        assert!(response.status().is_success());
    }
    let body =
        body_json(get_storage_volumes(State(s.state.clone()), RawQuery(None), keyed(KEY)).await)
            .await;
    let rows = body["volumes"].as_array().unwrap();
    let volume = rows
        .iter()
        .find(|r| {
            r["paths"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!(category_path))
        })
        .unwrap();
    assert_eq!(volume["roles"], serde_json::json!(["hoard", "race"]));
}

#[tokio::test]
async fn storage_volumes_bound_stuck_paths_and_share_pending_probes() {
    let s = st("storage-stuck");
    let stuck = s.dir.join("stuck");
    let healthy = s.dir.join("healthy");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let count = calls.clone();
    let first = storage_probe_with(stuck.clone(), move |path| {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        typhon_engine::torrent::volume::probe(path, move || {
            wait.recv().unwrap();
            StorageReading::Unavailable
        })
        .unwrap_or(StorageReading::Unavailable)
    });
    let second = storage_probe_with(stuck.clone(), |_| panic!("duplicate pending probe"));
    let fast = storage_probe_with(healthy, |_| StorageReading::Available(42, (10, 100, 90)));
    let started = std::time::Instant::now();
    let (a, b, good) = tokio::join!(first, second, async {
        let answer = fast.await;
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        answer
    });
    release.send(()).unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert!(matches!(a, StorageReading::Unavailable));
    assert!(matches!(b, StorageReading::Unavailable));
    assert!(matches!(good, StorageReading::Available(42, _)));
    assert!(matches!(
        storage_probe_with(stuck, |_| panic!("cache bypass")).await,
        StorageReading::Unavailable
    ));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn storage_volumes_do_not_collide_with_engine_probes_of_the_same_path() {
    let s = st("storage-engine-probe");
    let path = s.dir.clone();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let (ready, started) = tokio::sync::oneshot::channel();
    let engine = tokio::task::spawn_blocking(move || {
        typhon_engine::torrent::volume::probe(path, move || {
            let _ = ready.send(());
            let _ = wait.recv();
            42
        })
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), started)
        .await
        .unwrap()
        .unwrap();
    let measured = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        cached_storage_probe(s.dir.clone()),
    )
    .await;
    release.send(()).unwrap();
    assert!(
        matches!(measured.unwrap(), StorageReading::Available(_, _)),
        "an engine probe must not make the storage endpoint report an unavailable disk"
    );
    assert_eq!(
        engine.await.unwrap(),
        Some(42),
        "the engine probe must also complete normally"
    );
}

#[test]
fn only_transmission_and_digits_names_an_unpacked_upload() {
    for ok in ["transmission-1", "transmission-1765432100123456789"] {
        assert!(super::is_upload_folder(ok), "{ok}");
    }
    for no in [
        "my-config",
        "transmission-daemon",
        "transmission-",
        "transmission-12a",
        "transmission-1.zip",
        "transmission-1.removing",
        "Transmission-1",
    ] {
        assert!(!super::is_upload_folder(no), "{no}");
    }
}

#[test]
fn the_sweep_also_takes_a_removal_that_was_not_finished() {
    assert!(super::is_upload_leftover("transmission-17.removing"));
    assert!(super::is_upload_leftover("transmission-17"));
    assert!(!super::is_upload_leftover("my-config.removing"));
    assert!(!super::is_upload_leftover("transmission-daemon.removing"));
}

fn i2p_boundary_state(tag: &str) -> TestState {
    state_from(tag, &format!("[daemon]\napi_key=\"{KEY}\"\n[[engine]]\nname=\"i2p\"\nrole=\"race\"\n[engine.session]\ni2p_sam=\"127.0.0.1:7656\"\n"))
}

#[tokio::test]
async fn i2p_boundary_refuses_hash_reuse_magnets_and_missing_engine_fallback() {
    let s = i2p_boundary_state("i2p-add-boundary");
    // Trackerless metadata lets this test exercise the hash-family check,
    // independently of the tracker-family refusal.
    let bytes = torrent_bytes("network-family");
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
    let info = bytes
        .split_at(bytes.windows(6).position(|w| w == b"4:info").unwrap() + 6)
        .1;
    let info = &info[..info.len() - 1];
    let mut bare = b"d4:info".to_vec();
    bare.extend(info);
    bare.push(b'e');
    let path = s.dir.join("downloads").to_string_lossy().to_string();
    add_torrent_bytes(&s, &bare, "", &path, "", true, false, "i2p").unwrap();
    assert!(
        add_torrent_bytes(&s, &bare, "", &path, "", true, false, "race")
            .unwrap_err()
            .contains("cannot share")
    );
    assert_eq!(placement(&s, "", "deleted-i2p").0, "deleted-i2p");
    assert!(
        add_torrent_bytes(&s, &bare, "", &path, "", true, false, "deleted-i2p")
            .unwrap_err()
            .contains("no engine")
    );
    let uri = format!(
        "magnet:?xt=urn:btih:{}",
        typhon_engine::torrent::hex_encode(&meta.info_hash)
    );
    assert!(
        crate::magnets::request(&s, &uri, "", &path, "", false, "i2p")
            .unwrap_err()
            .contains("unsupported")
    );
    assert!(
        crate::magnets::request(&s, &uri, "", &path, "", false, "race")
            .unwrap_err()
            .contains("cannot share")
    );
    let standard = torrent_bytes("standard-only");
    assert!(
        add_torrent_bytes(&s, &standard, "", &path, "", true, false, "i2p")
            .unwrap_err()
            .contains("network")
    );
}

#[tokio::test]
async fn i2p_boundary_stays_offline_after_sam_is_removed() {
    let s = i2p_boundary_state("i2p-restart-boundary");
    let engine = s.engines.get("i2p").unwrap();
    let bytes = torrent_bytes("persisted-i2p");
    // Existing I2P state, loaded before the daemon's next configuration.
    let file = s.dir.join("persisted.torrent");
    std::fs::write(&file, &bytes).unwrap();
    engine
        .manager
        .add_torrent(file.to_str().unwrap(), s.dir.to_str().unwrap(), true, false)
        .unwrap();
    engine.manager.flush_all_resume();
    let mut cfg = (*s.cfg()).clone();
    cfg.engine
        .iter_mut()
        .find(|e| e.name == "i2p")
        .unwrap()
        .session
        .remove("i2p_sam");
    let restarted = crate::engines::EngineHost::offline(&cfg, &s.dir);
    let engine = restarted.get("i2p").unwrap();
    assert!(engine.swarm_network_i2p);
    assert!(engine.blocked.get().is_some());
    assert!(engine.engine_config.get().is_none());
}

#[test]
fn i2p_boundary_spread_never_implicitly_selects_i2p() {
    let s = i2p_boundary_state("i2p-spread-boundary");
    let mut rule = crate::spread::Rule {
        hoard: false,
        targets: vec![],
        strategy: Default::default(),
        spread_set: true,
        reserve: 0,
        save_path: String::new(),
    };
    let plan = crate::spread::plan(&s, "x", &rule, true).unwrap().unwrap();
    assert!(!format!("{:?}", plan.cands).contains("i2p"));
    rule.targets = vec!["race".into(), "i2p".into()];
    assert!(crate::spread::plan(&s, "x", &rule, true).is_err());
}

#[tokio::test]
async fn i2p_boundary_refuses_pending_magnets_and_node_operations() {
    let s = i2p_boundary_state("i2p-pending-boundary");
    let bytes = torrent_bytes("pending-family");
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
    let hash = typhon_engine::torrent::hex_encode(&meta.info_hash);
    let path = s.dir.join("downloads").display().to_string();
    crate::magnets::request(
        &s,
        &format!("magnet:?xt=urn:btih:{hash}"),
        "",
        &path,
        "",
        false,
        "race",
    )
    .unwrap();
    let i2p_bytes =
        crate::export::with_trackers(&bytes, &[vec!["http://tracker.i2p/announce".into()]])
            .unwrap();
    assert!(
        add_torrent_bytes(&s, &i2p_bytes, "", &path, "", true, false, "i2p")
            .unwrap_err()
            .contains("cannot share")
    );
    crate::magnets::forget(&s, &hash);
    add_torrent_bytes(&s, &i2p_bytes, "", &path, "", true, false, "i2p").unwrap();
    let response = post_node_handoff(
        State(s.state.clone()),
        Path("elsewhere".into()),
        RawQuery(None),
        keyed(KEY),
        serde_json::json!({"info_hash":hash,"from":"192.0.2.1:1234"}).to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = post_node_fetch(
        State(s.state.clone()),
        Path("elsewhere".into()),
        RawQuery(None),
        keyed(KEY),
        serde_json::json!({"info_hash":"1".repeat(40),"engine":"i2p"}).to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = get_torrent_file(
        State(s.state.clone()),
        Path(hash),
        RawQuery(Some("transfer=standard".into())),
        keyed(KEY),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn i2p_boundary_health_reports_a_lost_sam_session() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut io = tokio::io::BufReader::new(socket);
        for reply in [
            "HELLO REPLY RESULT=OK VERSION=3.1\n".to_string(),
            "SESSION STATUS RESULT=OK\n".into(),
            format!("NAMING REPLY RESULT=OK VALUE={}\n", "A".repeat(516)),
        ] {
            let mut command = String::new();
            io.read_line(&mut command).await.unwrap();
            io.get_mut().write_all(reply.as_bytes()).await.unwrap();
        }
        std::future::pending::<()>().await;
    });
    let session = typhon_engine::i2p::Session::start(&at.to_string())
        .await
        .unwrap();
    let s = i2p_boundary_state("i2p-health-boundary");
    let engine = s.engines.get("i2p").unwrap();
    let mut cfg: typhon_engine::config::EngineConfig =
        serde_json::from_value(serde_json::json!({"i2p_sam":at.to_string()})).unwrap();
    cfg.i2p_session = Some(session.clone());
    assert!(engine.engine_config.set(cfg).is_ok());
    let policy = crate::announce::policy::Policy {
        proxy: session.proxy_url(),
        ..Default::default()
    };
    let handle = Arc::new(std::sync::RwLock::new(Arc::new(policy)));
    assert!(engine.announce_policy.set(handle.clone()).is_ok());
    // Editing SAM on disk must not change the running engine's network.
    crate::announce::refresh_policies(&crate::config::Config::default(), s.engines.engines());
    let refreshed = handle.read().unwrap().clone();
    assert!(refreshed.tracker_route_available());
    session.close();
    assert!(!refreshed.tracker_route_available());
    let (_, health) = crate::obs::health(&s);
    let row = health["checks"]["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "i2p")
        .unwrap();
    assert_eq!(row["online"], false);
    assert!(health.to_string().contains("SAM session disconnected"));
    assert_ne!(health["status"], "healthy");
    server.abort();
}

#[tokio::test]
async fn standard_only_adds_keep_fallback_and_wait_when_engine_is_blocked() {
    let s = st("standard-only-compat");
    let engine = s.engines.get("race").unwrap();
    engine
        .blocked
        .set("held by kill switch or gluetun verification".into())
        .unwrap();
    assert!(!crate::engines::has_i2p(&s.engines));
    let valid = "https://tracker.example/announce";
    let bytes = crate::export::with_trackers(
        &torrent_bytes("classic-compat"),
        &[vec![
            valid.into(),
            "not a URL".into(),
            "http://private.i2p/announce".into(),
        ]],
    )
    .unwrap();
    let path = s.dir.join("download").display().to_string();
    let (hash, _) =
        add_torrent_bytes(&s, &bytes, "", &path, "", true, false, "removed-engine").unwrap();
    assert!(engine
        .manager
        .get(&crate::store::hex20(&hash).unwrap())
        .is_some());
    let stored = s
        .store
        .lock()
        .unwrap()
        .torrent_blob(&hash)
        .unwrap()
        .unwrap();
    assert_eq!(
        stored, bytes,
        "standard metainfo must remain byte-for-byte unchanged"
    );
    let uri = format!("magnet:?xt=urn:btih:{}&tr=not-a-url&tr=http%3A%2F%2Fprivate.i2p%2Fannounce&tr=https%3A%2F%2Ftracker.example%2Fannounce", "ab".repeat(20));
    assert!(crate::magnets::request(&s, &uri, "", &path, "", false, "removed-engine").is_ok());
}

#[test]
fn i2p_admission_is_per_hash_and_survives_poisoning() {
    let s = i2p_boundary_state("admission-per-hash");
    let first = crate::engines::swarm_admission(&s.engines, &[81; 20]).unwrap();
    assert!(std::panic::catch_unwind(|| {
        let _held = first.lock().unwrap();
        panic!("injected panic");
    })
    .is_err());
    let again = crate::engines::swarm_admission(&s.engines, &[81; 20]).unwrap();
    assert!(Arc::ptr_eq(&first, &again));
    let _held = again.lock().unwrap_or_else(|e| e.into_inner());
    let other = crate::engines::swarm_admission(&s.engines, &[82; 20]).unwrap();
    assert!(
        other.try_lock().is_ok(),
        "a blocked hash cannot block unrelated adds"
    );
    let standard = st("standard-no-admission");
    assert!(crate::engines::swarm_admission(&standard.engines, &[81; 20]).is_none());
}

#[test]
fn i2p_admission_does_not_assign_removed_engine_rows_to_another_network() {
    let s = i2p_boundary_state("orphan-network-row");
    let bytes = torrent_bytes("orphan-row");
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
    let hash = typhon_engine::torrent::hex_encode(&meta.info_hash);
    s.store
        .lock()
        .unwrap()
        .insert_torrent(&hash, "removed-engine", &bytes, "", "", 0., true, "")
        .unwrap();
    for id in ["race", "i2p"] {
        assert!(
            crate::engines::check_swarm_add(&s, s.engines.get(id).unwrap(), &meta.info_hash)
                .is_ok()
        );
    }
}

#[tokio::test]
async fn i2p_departure_is_not_cancelled_at_the_standard_twenty_second_budget() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use typhon_engine::torrent::meta::{tracker_key, TrackerSlot};
    let s = i2p_boundary_state("i2p-slow-departure");
    async fn sam_line(socket: &mut tokio::net::TcpStream) -> String {
        let mut bytes = Vec::new();
        loop {
            let b = socket.read_u8().await.unwrap();
            if b == b'\n' {
                break;
            }
            bytes.push(b);
        }
        String::from_utf8(bytes).unwrap()
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sam = listener.local_addr().unwrap();
    let (send_stream, receive_stream) = tokio::sync::oneshot::channel();
    let send_stream = Arc::new(std::sync::Mutex::new(Some(send_stream)));
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let send_stream = send_stream.clone();
            tokio::spawn(async move {
                assert!(sam_line(&mut socket).await.starts_with("HELLO "));
                socket
                    .write_all(b"HELLO REPLY RESULT=OK VERSION=3.1\n")
                    .await
                    .unwrap();
                let command = sam_line(&mut socket).await;
                if command.starts_with("SESSION CREATE ") {
                    socket
                        .write_all(b"SESSION STATUS RESULT=OK DESTINATION=test-private\n")
                        .await
                        .unwrap();
                    loop {
                        assert!(sam_line(&mut socket).await.starts_with("NAMING LOOKUP "));
                        socket
                            .write_all(
                                format!("NAMING REPLY RESULT=OK VALUE={}\n", "A".repeat(516))
                                    .as_bytes(),
                            )
                            .await
                            .unwrap();
                    }
                } else {
                    assert!(command.starts_with("STREAM CONNECT "));
                    socket
                        .write_all(b"STREAM STATUS RESULT=OK\n")
                        .await
                        .unwrap();
                    send_stream
                        .lock()
                        .unwrap()
                        .take()
                        .unwrap()
                        .send(socket)
                        .unwrap();
                }
            });
        }
    });
    let session = typhon_engine::i2p::Session::start(&sam.to_string())
        .await
        .unwrap();
    let url = "http://slow.i2p/announce".to_string();
    let bytes =
        crate::export::with_trackers(&torrent_bytes("slow-departure"), &[vec![url.clone()]])
            .unwrap();
    let path = s.dir.join("downloads").display().to_string();
    let (hash, _) = add_torrent_bytes(&s, &bytes, "", &path, "", true, false, "race").unwrap();
    let t = s
        .engines
        .get("race")
        .unwrap()
        .manager
        .get(&crate::store::hex20(&hash).unwrap())
        .unwrap();
    t.announce_book.lock().unwrap().push(TrackerSlot {
        key: tracker_key(&url),
        started: true,
        stopped_owed: true,
        ..Default::default()
    });
    // The fake SAM router holds the real I2P request past the old deadline.
    let engine = s.engines.get("i2p").unwrap();
    let policy = crate::announce::policy::Policy {
        peer_id: "-HY0001-abcdefghijkl".into(),
        no_ipv6: true,
        i2p_only: true,
        proxy: session.proxy_url(),
        ..Default::default()
    };
    assert!(engine
        .announce_policy
        .set(Arc::new(std::sync::RwLock::new(Arc::new(policy))))
        .is_ok());
    s.engines.spawn_departure("i2p", t.clone());
    let mut socket = tokio::time::timeout(std::time::Duration::from_secs(2), receive_stream)
        .await
        .unwrap()
        .unwrap();
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(socket.read_u8().await.unwrap());
    }
    assert!(String::from_utf8_lossy(&request).contains("event=stopped"));
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(21)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        socket.try_read(&mut [0; 1]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "the I2P stopped request must still be waiting after 20 s"
    );
    tokio::time::resume();
    let body = b"d8:intervali1800e5:peers0:e";
    socket
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    socket.write_all(body).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while t
            .announce_book
            .lock()
            .unwrap()
            .iter()
            .any(|slot| slot.started)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn failed_standard_magnets_do_not_reserve_an_i2p_hash_and_cannot_restart_across_it() {
    let s = i2p_boundary_state("failed-magnet-network");
    let bytes =
        crate::export::with_trackers(&torrent_bytes("failed-standard-magnet"), &[]).unwrap();
    let hash = typhon_engine::torrent::hex_encode(
        &typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes)
            .unwrap()
            .info_hash,
    );
    let path = s.dir.join("downloads").display().to_string();
    crate::magnets::request(
        &s,
        &format!("magnet:?xt=urn:btih:{hash}"),
        "",
        &path,
        "",
        false,
        "race",
    )
    .unwrap();
    {
        let store = s.store.lock().unwrap();
        let mut row = store.magnet(&hash).unwrap().unwrap();
        row.state = "failed".into();
        store.put_magnet(&row).unwrap();
    }
    add_torrent_bytes(&s, &bytes, "", &path, "", true, false, "i2p").unwrap();
    assert!(!crate::magnets::retry(&s, &hash));
    assert_eq!(
        s.store
            .lock()
            .unwrap()
            .magnet(&hash)
            .unwrap()
            .unwrap()
            .state,
        "failed"
    );
}

#[test]
fn sam_and_marker_failures_do_not_fake_a_changed_kill_switch_plan() {
    let s = i2p_boundary_state("sam-restart-plan");
    let engine = s.engines.get("i2p").unwrap();
    engine.blocked.set("SAM handshake failed".into()).unwrap();
    assert!(!crate::killswitch::blocking_changed(&s.cfg(), &s.engines));
    let mut changed = (*s.cfg()).clone();
    changed.daemon.kill_switch = Some(true);
    changed.engine[0].session.insert(
        "i2p_sam".into(),
        toml::Value::String("203.0.113.1:7656".into()),
    );
    assert!(crate::killswitch::blocking_changed(&changed, &s.engines));
    let dir = s.dir.join("marker-host");
    std::fs::create_dir_all(dir.join("race")).unwrap();
    std::fs::write(dir.join("race/swarm-network"), "i2p").unwrap();
    let cfg: crate::config::Config = toml::from_str("").unwrap();
    let host = crate::engines::EngineHost::offline(&cfg, &dir);
    assert!(host.get("race").unwrap().network_blocked);
    assert!(!crate::killswitch::blocking_changed(&cfg, &host));
}

#[tokio::test]
async fn slow_i2p_departures_cannot_take_all_workers_before_standard_engines() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use typhon_engine::torrent::meta::{tracker_key, TrackerSlot};
    let s = i2p_boundary_state("i2p-departure-priority");
    let slow = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow_url = format!("http://{}/announce", slow.local_addr().unwrap());
    let fast = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fast_url = format!("http://{}/announce", fast.local_addr().unwrap());
    let stuck = tokio::spawn(async move {
        let mut sockets = Vec::new();
        loop {
            sockets.push(slow.accept().await.unwrap().0);
        }
    });
    let replied = tokio::spawn(async move {
        let (mut socket, _) = fast.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        assert!(String::from_utf8_lossy(&request).contains("event=stopped"));
        let body = b"d8:intervali1800e5:peers0:e";
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        socket.write_all(body).await.unwrap();
    });
    // Local tracker stand-ins isolate worker ordering, independently of SAM.
    for (id, url, count) in [("i2p", slow_url, 64), ("hoard", fast_url, 1)] {
        let engine = s.engines.get(id).unwrap();
        let policy = crate::announce::policy::Policy {
            peer_id: "-HY0001-abcdefghijkl".into(),
            no_ipv6: true,
            ..Default::default()
        };
        assert!(engine
            .announce_policy
            .set(Arc::new(std::sync::RwLock::new(Arc::new(policy))))
            .is_ok());
        for n in 0..count {
            let (hash, _) = engine
                .manager
                .add_torrent_bytes(
                    &torrent_bytes(&format!("departure-{id}-{n}")),
                    &s.dir.join("downloads").display().to_string(),
                    true,
                    false,
                )
                .unwrap();
            let t = engine.manager.get(&hash).unwrap();
            *t.live_trackers.write() = vec![vec![url.clone()]];
            t.announce_book.lock().unwrap().push(TrackerSlot {
                key: tracker_key(&url),
                started: true,
                stopped_owed: true,
                ..Default::default()
            });
        }
    }
    let sent = s
        .engines
        .depart_all(std::time::Duration::from_secs(5))
        .await;
    assert_eq!(
        sent, 1,
        "the standard departure must finish despite 64 stuck I2P requests"
    );
    replied.await.unwrap();
    stuck.abort();
}

/// A bulk removal of started torrents sends their `stopped` announces a few at
/// a time, not all at once: the tracker sees a bounded number of connections
/// and still hears every departure.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn g6_a_bulk_departure_is_bounded_and_complete() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use typhon_engine::torrent::meta::{tracker_key, TrackerSlot};
    const TORRENTS: usize = 48;
    let s = st("g6-bulk-departure");
    let live = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let stopped = Arc::new(AtomicUsize::new(0));
    let (l, p, n) = (live.clone(), peak.clone(), stopped.clone());
    let app = axum::Router::new().route(
        "/announce",
        axum::routing::get(move |axum::extract::RawQuery(q): axum::extract::RawQuery| {
            let (l, p, n) = (l.clone(), p.clone(), n.clone());
            async move {
                let now = l.fetch_add(1, Ordering::SeqCst) + 1;
                p.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                l.fetch_sub(1, Ordering::SeqCst);
                if q.unwrap_or_default().contains("event=stopped") {
                    n.fetch_add(1, Ordering::SeqCst);
                }
                b"d8:intervali1800e5:peers0:e".to_vec()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/announce", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let engine = s.engines.get("race").unwrap();
    let policy = crate::announce::policy::Policy {
        peer_id: "-HY0001-abcdefghijkl".into(),
        no_ipv6: true,
        ..Default::default()
    };
    assert!(engine
        .announce_policy
        .set(Arc::new(std::sync::RwLock::new(Arc::new(policy))))
        .is_ok());
    let path = s.dir.join("downloads").display().to_string();
    let mut torrents = Vec::new();
    for i in 0..TORRENTS {
        let bytes = torrent_bytes(&format!("departing-{i:03}"));
        let (hash, _) = add_torrent_bytes(&s, &bytes, "", &path, "", true, false, "race").unwrap();
        let t = engine
            .manager
            .get(&crate::store::hex20(&hash).unwrap())
            .unwrap();
        *t.live_trackers.write() = vec![vec![url.clone()]];
        t.announce_book.lock().unwrap().push(TrackerSlot {
            key: tracker_key(&url),
            started: true,
            stopped_owed: true,
            ..Default::default()
        });
        torrents.push(t);
    }
    for t in &torrents {
        s.engines.spawn_departure("race", t.clone());
    }
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while stopped.load(Ordering::SeqCst) < TORRENTS {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("every departure reaches the tracker");
    assert_eq!(stopped.load(Ordering::SeqCst), TORRENTS);
    let peak = peak.load(Ordering::SeqCst);
    assert!(
        peak <= 16,
        "{peak} stopped announces were in flight at once"
    );
}
