use super::testing::*;
use super::*;

/// One file, `book.epub`, 16 KiB. `private` changes the info dict, so the
/// two torrents have two info hashes and read the same path -- what an
/// upload seeded from its source's files is.
fn torrent_bytes(private: bool) -> Vec<u8> {
    let name = "book.epub";
    format!(
        "d8:announce19:https://t.example/a4:infod6:lengthi16384e4:name{}:{name}12:piece lengthi16384e6:pieces20:{}{}ee",
        name.len(),
        "A".repeat(20),
        if private { "7:privatei1e" } else { "" }
    )
    .into_bytes()
}

/// 2026-10-02: a bulk delete "with files" took the source torrents' files,
/// which the cross-seed uploads made from them also read, and 1 376 uploads went
/// on announcing empty folders as complete.
#[test]
fn deleting_a_torrent_with_its_files_keeps_the_ones_another_torrent_reads() {
    let s = state("delete-spares");
    let dir = s.dir.join("data");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("book.epub");
    std::fs::write(&file, vec![7u8; 16384]).unwrap();
    let root = dir.to_string_lossy().to_string();
    let (source, _) = add_torrent_bytes(
        &s.state,
        &torrent_bytes(false),
        "",
        &root,
        "",
        true,
        true,
        "hoard",
    )
    .expect("source added");
    let (upload, _) = add_torrent_bytes(
        &s.state,
        &torrent_bytes(true),
        "",
        &root,
        "",
        true,
        true,
        "hoard",
    )
    .expect("upload added");
    assert_ne!(source, upload);
    let sessions = vec!["hoard".to_string()];

    remove_one_torrent(&s.state, &source, &sessions, "", true).expect("source removed");
    assert!(
        file.exists(),
        "the upload still reads book.epub: it must stay"
    );

    remove_one_torrent(&s.state, &upload, &sessions, "", true).expect("upload removed");
    assert!(
        !file.exists(),
        "nothing reads it any more: deleting with files deletes it"
    );
}

/// `torrent_bytes(false)` seeded by `engine` from `dir`, next to whatever
/// copy another engine already holds -- what POST /copy does.
fn seed_copy(s: &TestState, engine: &str, dir: &std::path::Path) -> String {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("book.epub"), vec![7u8; 16384]).unwrap();
    let blob = torrent_bytes(false);
    let root = dir.to_string_lossy().to_string();
    let (ih, _) = s
        .state
        .engines
        .get(engine)
        .unwrap()
        .manager
        .add_torrent_bytes(&blob, &root, false, true)
        .expect("seeded");
    let hash = typhon_engine::torrent::hex_encode(&ih);
    s.state
        .store
        .lock()
        .unwrap()
        .insert_torrent(&hash, engine, &blob, &root, "", 0.0, false, "")
        .unwrap();
    hash
}

/// 2026-10-06: the *arr grabbed a race torrent into the hoard too, from a
/// payload of its own. The drain removed the race copy "with files", but
/// the store still listed the hoard copy, so the race files were kept for
/// a copy that never read them: 58 orphans on /race in a day.
#[test]
fn a_copy_with_its_own_payload_does_not_keep_this_one() {
    let s = state("delete-copy-elsewhere");
    let race = s.dir.join("race");
    let hoard = s.dir.join("hoard");
    let hash = seed_copy(&s, "race", &race);
    assert_eq!(seed_copy(&s, "hoard", &hoard), hash);

    remove_one_torrent(&s.state, &hash, &["race".to_string()], "race", true)
        .expect("race copy removed");
    assert!(
        !race.join("book.epub").exists(),
        "nothing reads the race payload any more"
    );
    assert!(
        hoard.join("book.epub").exists(),
        "the hoard copy's own payload stays"
    );
}

/// Two engines seeding ONE payload (POST /copy): the first removal keeps
/// the files the other copy reads, the last one takes them.
#[test]
fn a_copy_reading_the_same_files_keeps_them_until_it_goes() {
    let s = state("delete-copy-shared");
    let dir = s.dir.join("data");
    let hash = seed_copy(&s, "race", &dir);
    seed_copy(&s, "hoard", &dir);

    remove_one_torrent(&s.state, &hash, &["race".to_string()], "race", true)
        .expect("race copy removed");
    assert!(
        dir.join("book.epub").exists(),
        "the hoard copy still reads it"
    );
    remove_one_torrent(&s.state, &hash, &["hoard".to_string()], "hoard", true)
        .expect("hoard copy removed");
    assert!(!dir.join("book.epub").exists(), "the last reader is gone");
}

/// As an unqualified delete with files does.
fn remove_all_copies(state: &AppState, hash: &str) {
    let sessions = state.store.lock().unwrap().sessions_of(hash);
    assert!(!sessions.is_empty());
    remove_one_torrent(state, hash, &sessions, "", true).expect("removed");
}

/// Removing every copy at once takes every copy's own payload, not only
/// the one the last engine happened to read.
#[test]
fn removing_everywhere_takes_each_copys_files() {
    let s = state("delete-everywhere");
    let race = s.dir.join("race");
    let hoard = s.dir.join("hoard");
    let hash = seed_copy(&s, "race", &race);
    seed_copy(&s, "hoard", &hoard);

    remove_all_copies(&s.state, &hash);
    assert!(!race.join("book.epub").exists());
    assert!(!hoard.join("book.epub").exists());
}

/// A move is refused when this torrent's copy in another engine reads the
/// same files, and allowed when that copy has a payload of its own.
#[test]
fn a_move_is_refused_only_when_another_copy_reads_the_same_path() {
    let s = state("move-copy");
    let shared = s.dir.join("shared");
    let hash = seed_copy(&s, "race", &shared);
    seed_copy(&s, "hoard", &shared);
    let race = find_copy(&s.state, "race", &hash).unwrap();
    let plan = crate::jobsrun::plan_move_checked(&s.state, &race, &s.dir.join("dst"));
    assert_eq!(
        plan.refusal().map(|r| r.0),
        Some("shared"),
        "the hoard copy reads these files"
    );
    assert_eq!(plan.shared_with, vec![hash.clone()]);

    let t = state("move-copy-elsewhere");
    let hash = seed_copy(&t, "race", &t.dir.join("race"));
    seed_copy(&t, "hoard", &t.dir.join("hoard"));
    let race = find_copy(&t.state, "race", &hash).unwrap();
    let plan = crate::jobsrun::plan_move_checked(&t.state, &race, &t.dir.join("dst"));
    assert!(
        plan.refusal().is_none(),
        "the hoard copy reads its own payload"
    );
}

/// The daemon as it judges paths for real: no test leniency, and `roots` as
/// `[daemon] download_roots` (none: the rule of exclusion).
fn strict_roots(s: &mut TestState, roots: Vec<std::path::PathBuf>) {
    let mut r = (*s.state.boot_roots).clone();
    r.lenient_saves = false;
    r.download_roots = roots;
    s.state.boot_roots = std::sync::Arc::new(r);
}

/// `torrent_bytes(false)` added under `dir`, in pause, over a `book.epub`
/// already there. Nothing was downloaded nor checked.
fn paused_over_existing(s: &TestState, dir: &std::path::Path) -> (String, std::path::PathBuf) {
    std::fs::create_dir_all(dir).unwrap();
    let file = dir.join("book.epub");
    std::fs::write(&file, vec![7u8; 16384]).unwrap();
    let (hash, _) = add_torrent_bytes(
        &s.state,
        &torrent_bytes(false),
        "",
        &dir.to_string_lossy(),
        "",
        true,
        false,
        "hoard",
    )
    .expect("added");
    (hash, file)
}

fn held(s: &TestState, hash: &str) -> bool {
    find_copy(&s.state, "hoard", hash).is_some()
}

/// With no download roots, the folders the daemon opens itself (here the
/// folder of its config file) are never a place a delete with files reaches,
/// whatever save path a torrent was given before the roots existed.
// A runtime: an add that is not in seed mode queues a check.
#[tokio::test]
async fn deleting_with_files_keeps_a_file_in_the_daemon_folders() {
    let mut s = state("delete-files-daemon-dir");
    let (hash, file) = paused_over_existing(&s, &s.dir.join("data"));
    strict_roots(&mut s, Vec::new());

    remove_one_torrent(&s.state, &hash, &["hoard".to_string()], "", true)
        .expect("the torrent itself is removed");
    assert!(!held(&s, &hash), "the torrent is gone");
    assert!(
        file.exists(),
        "a file in the config folder is never deleted with a torrent"
    );
}

/// With download roots, a file outside them stays, also when the save path
/// only reaches it through a linked folder under the roots.
#[cfg(unix)]
// A runtime: an add that is not in seed mode queues a check.
#[tokio::test]
async fn deleting_with_files_keeps_a_file_outside_the_download_roots() {
    let mut s = state("delete-files-outside");
    let (roots, elsewhere) = (s.dir.join("downloads"), s.dir.join("elsewhere"));
    std::fs::create_dir_all(&roots).unwrap();
    let (out_hash, out_file) = paused_over_existing(&s, &elsewhere.join("plain"));

    let target = elsewhere.join("linked");
    let linked = roots.join("linked");
    std::fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(&target, &linked).unwrap();
    std::fs::write(target.join("book.epub"), vec![7u8; 16384]).unwrap();
    // Another info hash, the same file name: a second torrent.
    let (link_hash, _) = add_torrent_bytes(
        &s.state,
        &torrent_bytes(true),
        "",
        &linked.to_string_lossy(),
        "",
        true,
        false,
        "hoard",
    )
    .expect("added");
    strict_roots(&mut s, vec![roots.clone()]);

    let sessions = vec!["hoard".to_string()];
    remove_one_torrent(&s.state, &out_hash, &sessions, "", true).expect("removed");
    assert!(!held(&s, &out_hash));
    assert!(out_file.exists(), "outside the roots: kept");

    remove_one_torrent(&s.state, &link_hash, &sessions, "", true).expect("removed");
    assert!(!held(&s, &link_hash));
    assert!(
        target.join("book.epub").exists(),
        "under the roots by name only, outside once the folder link is resolved: kept"
    );
}

/// A data file that is itself a link (a cross-seed in symlink mode) under the
/// roots goes: deleting it removes the link, never what it points to, even
/// when that lies outside the roots.
#[cfg(unix)]
#[test]
fn deleting_with_files_takes_a_link_under_the_roots_not_its_target() {
    let mut s = state("delete-files-link");
    let (roots, elsewhere) = (s.dir.join("downloads"), s.dir.join("elsewhere"));
    std::fs::create_dir_all(&roots).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    let target = elsewhere.join("book.epub");
    std::fs::write(&target, vec![7u8; 16384]).unwrap();
    let link = roots.join("book.epub");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let (hash, _) = add_torrent_bytes(
        &s.state,
        &torrent_bytes(false),
        "",
        &roots.to_string_lossy(),
        "",
        true,
        true,
        "hoard",
    )
    .expect("added");
    strict_roots(&mut s, vec![roots.clone()]);

    remove_one_torrent(&s.state, &hash, &["hoard".to_string()], "", true).expect("removed");
    assert!(
        std::fs::symlink_metadata(&link).is_err(),
        "the link under the roots is deleted"
    );
    assert!(target.exists(), "its target is not");
}

/// The usual case is unchanged: a torrent added in seed mode over data under
/// the roots, never rechecked, still takes its files with it.
// A runtime: an add that is not in seed mode queues a check.
#[tokio::test]
async fn deleting_with_files_takes_a_seed_mode_torrents_files_under_the_roots() {
    let mut s = state("delete-files-seed-mode");
    let roots = s.dir.join("downloads");
    strict_roots(&mut s, vec![roots.clone()]);
    std::fs::create_dir_all(&roots).unwrap();
    let file = roots.join("book.epub");
    std::fs::write(&file, vec![7u8; 16384]).unwrap();
    let (hash, _) = add_torrent_bytes(
        &s.state,
        &torrent_bytes(false),
        "",
        &roots.to_string_lossy(),
        "",
        false,
        true,
        "hoard",
    )
    .expect("added");

    remove_one_torrent(&s.state, &hash, &["hoard".to_string()], "", true).expect("removed");
    assert!(!file.exists(), "its files go with it");

    // Every copy at once follows the same rule.
    let again = roots.join("again");
    std::fs::create_dir_all(&again).unwrap();
    let file = again.join("book.epub");
    std::fs::write(&file, vec![7u8; 16384]).unwrap();
    let (hash, _) = add_torrent_bytes(
        &s.state,
        &torrent_bytes(false),
        "",
        &again.to_string_lossy(),
        "",
        false,
        true,
        "hoard",
    )
    .expect("added");
    remove_all_copies(&s.state, &hash);
    assert!(!file.exists());
}

/// Removing every copy at once keeps a file outside the roots too.
// A runtime: an add that is not in seed mode queues a check.
#[tokio::test]
async fn deleting_with_files_everywhere_keeps_a_file_in_the_daemon_folders() {
    let mut s = state("delete-files-everywhere-dir");
    let (hash, file) = paused_over_existing(&s, &s.dir.join("data"));
    strict_roots(&mut s, Vec::new());
    remove_all_copies(&s.state, &hash);
    assert!(!held(&s, &hash));
    assert!(file.exists());
}
