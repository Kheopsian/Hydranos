use super::testing::*;
use super::*;

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn torrent_bytes(name: &str) -> Vec<u8> {
    let info = format!(
        "d6:lengthi16384e4:name{}:{name}12:piece lengthi16384e6:pieces20:{}e",
        name.len(),
        name.chars().next().unwrap().to_string().repeat(20)
    );
    let announce = "https://tracker.example/announce";
    format!("d8:announce{}:{announce}4:info{info}e", announce.len()).into_bytes()
}

/// One row per torrent even when two engines hold it, with the tracker
/// it announces to; `hashes=all` names every torrent; a deleted tag is
/// gone from the torrents too.
#[tokio::test]
async fn the_shim_answers_like_qbittorrent() {
    let s = state_from("shim-fid", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
    let a = torrent_bytes("alpha");
    let (ha, _) =
        add_torrent_bytes(&s.state, &a, "", "/tmp", "keep,drop", true, true, "race").unwrap();
    add_torrent_bytes(&s.state, &a, "", "/tmp", "keep,drop", true, true, "hoard").unwrap();
    assert!(s
        .state
        .store
        .lock()
        .unwrap()
        .tags_of(&ha)
        .contains(&"drop".to_string()));
    let (hb, _) = add_torrent_bytes(
        &s.state,
        &torrent_bytes("bravo"),
        "",
        "/tmp",
        "",
        true,
        true,
        "hoard",
    )
    .unwrap();

    let r = qbit_torrents_info(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        String::new(),
    )
    .await;
    let rows = body_json(r).await;
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 2, "alpha once, bravo once: {rows:?}");
    assert!(rows
        .iter()
        .all(|r| r["tracker"] == "https://tracker.example/announce"));

    let mut form = Fields::new();
    form.insert("hashes".into(), "all".into());
    let mut all = qbit_hashes(&s.state, &form);
    all.sort();
    let mut want = vec![ha.clone(), hb];
    want.sort();
    assert_eq!(all, want);

    let mut form = Fields::new();
    form.insert("tags".into(), "drop".into());
    qbit_delete_tags(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        Form(form),
    )
    .await;
    assert_eq!(
        s.state.store.lock().unwrap().tags_of(&ha),
        vec!["keep".to_string()]
    );
}

/// A bulk verb is one transaction: every torrent it names changes, or none.
/// One commit per hash held the store for half an hour on a large library.
#[tokio::test]
async fn a_bulk_verb_writes_its_torrents_in_one_commit() {
    let s = state_from(
        "shim-onecommit",
        &format!(
            "[daemon]
api_key = \"{KEY}\"
"
        ),
    );
    let add = |name: &str| {
        let bytes = torrent_bytes(name);
        add_torrent_bytes(&s.state, &bytes, "", "/tmp", "", false, true, "hoard")
            .unwrap()
            .0
    };
    let (first, second) = (add("alpha"), add("bravo"));
    let mut form = Fields::new();
    form.insert("hashes".into(), format!("{first}|{second}"));
    form.insert("tags".into(), "new".into());
    form.insert("category".into(), "films".into());
    // The second torrent refuses every write: what the verb wrote to the first
    // one before reaching it must not stay.
    s.state.store.lock().unwrap().execute_batch_for_tests(&format!(
        "CREATE TRIGGER refuse BEFORE UPDATE ON torrents WHEN NEW.info_hash = '{second}'          BEGIN SELECT RAISE(ABORT, 'refused'); END"
    ));

    assert!(set_paused(&s.state, &form, true).is_err());
    assert!(retag(&s.state, &form, true).is_err());
    qbit_set_category(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        Form(form),
    )
    .await;
    qbit_set_force_start(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        format!("hashes={first}|{second}&value=true"),
    )
    .await;

    let store = s.state.store.lock().unwrap();
    assert!(store.paused_hashes("hoard").unwrap().is_empty(), "pause");
    assert!(store.tags_of(&first).is_empty(), "addTags");
    assert_eq!(
        store.category_of(&first, "hoard").unwrap_or_default(),
        "",
        "setCategory"
    );
    assert!(store.pinned("hoard").unwrap().is_empty(), "setForceStart");
}
