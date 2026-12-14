//! A workflow that deletes with files: what it takes, and what it says about
//! a file it keeps.

use super::*;
use crate::api::testing::{state_from, TestState};
use crate::rules::{Action, Cond, Node, Op, Trigger};

fn st(tag: &str) -> TestState {
    state_from(
        tag,
        "[daemon]\napi_key = \"0123456789abcdef0123456789abcdef\"\n",
    )
}

/// The daemon as it judges paths for real: no test leniency, and `roots` as
/// `[daemon] download_roots` (none: the rule of exclusion).
fn strict_roots(s: &mut TestState, roots: Vec<std::path::PathBuf>) {
    let mut r = (*s.state.boot_roots).clone();
    r.lenient_saves = false;
    r.download_roots = roots;
    s.state.boot_roots = std::sync::Arc::new(r);
}

fn deleting() -> Workflow {
    Workflow {
        id: "del".into(),
        name: "del".into(),
        enabled: true,
        position: 0,
        trigger: Trigger::Schedule,
        interval_secs: rules::DEFAULT_INTERVAL_SECS,
        when: Node::Cond(Cond {
            field: "progress".into(),
            op: Op::Ge,
            value: "100".into(),
            hold: None,
            tag: None,
        }),
        then: vec![Action::Delete { with_files: true }],
        cap: rules::DEFAULT_CAP,
    }
}

/// One file, `book.epub`, 16 KiB, added in seed mode over the file already
/// in `dir`.
fn seeded(s: &TestState, dir: &std::path::Path) -> (String, std::path::PathBuf) {
    std::fs::create_dir_all(dir).unwrap();
    let file = dir.join("book.epub");
    std::fs::write(&file, vec![7u8; 16384]).unwrap();
    let blob = format!(
        "d8:announce19:https://t.example/a4:infod6:lengthi16384e4:name9:book.epub12:piece lengthi16384e6:pieces20:{}ee",
        "A".repeat(20)
    );
    let (hash, _) = crate::api::add_torrent_bytes(
        &s.state,
        blob.as_bytes(),
        "",
        &dir.to_string_lossy(),
        "",
        false,
        true,
        "hoard",
    )
    .expect("added");
    (hash, file)
}

fn pass(s: &TestState, hash: &str) -> Vec<crate::store::ActivityEntry> {
    let w = deleting();
    let m = rulesrun::Match {
        info_hash: hash.to_string(),
        name: "book.epub".into(),
        engine: "hoard".into(),
        total_size: 16384.0,
        payload: None,
        actions: vec![Action::Delete { with_files: true }],
    };
    let mut report = rulesrun::PassReport::default();
    apply_matches_with(
        &s.state,
        &w,
        &[m],
        &Default::default(),
        &mut report,
        &|_, _, _, _| Ok(()),
    );
    assert_eq!(report.applied, 1, "the torrent is removed either way");
    s.state.store.lock().unwrap().workflow_activity(10).unwrap()
}

/// A seed-mode torrent under the roots, never rechecked: the workflow takes
/// its files, and the activity has nothing to add.
#[test]
fn deleting_with_files_in_a_workflow_takes_a_seed_mode_torrents_files() {
    let mut s = st("wf-delete-files-in");
    let roots = s.dir.join("downloads");
    std::fs::create_dir_all(&roots).unwrap();
    strict_roots(&mut s, vec![roots.clone()]);
    let (hash, file) = seeded(&s, &roots);
    let log = pass(&s, &hash);
    assert!(!file.exists(), "its file went with it");
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].outcome, "applied");
    assert_eq!(log[0].detail, "");
}

/// A file the delete keeps is said in the activity, with the reason.
#[test]
fn deleting_with_files_in_a_workflow_says_why_a_file_was_kept() {
    let mut s = st("wf-delete-files-out");
    let (hash, file) = seeded(&s, &s.dir.join("data"));
    strict_roots(&mut s, Vec::new());
    let log = pass(&s, &hash);
    assert!(file.exists(), "a file in the daemon's folders stays");
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].outcome, "applied");
    assert!(
        log[0].detail.contains("download_roots"),
        "the reason is in the activity: {:?}",
        log[0].detail
    );
}
