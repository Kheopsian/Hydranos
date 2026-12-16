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

// ------------------------------------------------- the last look before a delete

fn match_of(hash: &str) -> rulesrun::Match {
    rulesrun::Match {
        info_hash: hash.to_string(),
        name: "book.epub".into(),
        engine: "hoard".into(),
        total_size: 16384.0,
        payload: None,
        actions: vec![Action::Delete { with_files: true }],
    }
}

fn run_pass(
    s: &TestState,
    w: &Workflow,
    hash: &str,
    timed: Option<&rulesrun::TimedPass>,
) -> (rulesrun::PassReport, Vec<crate::store::ActivityEntry>) {
    let mut report = rulesrun::PassReport::default();
    apply_matches_inner(
        &s.state,
        w,
        &[match_of(hash)],
        &Default::default(),
        &mut report,
        &|_, _, _, _| Ok(()),
        timed,
    );
    let log = s.state.store.lock().unwrap().workflow_activity(10).unwrap();
    (report, log)
}

/// The torrent was chosen on facts that no longer hold: it is not deleted, and
/// the report and the activity say so.
#[test]
fn d151_a_torrent_that_no_longer_matches_is_not_deleted() {
    let mut s = st("d151-stale");
    let roots = s.dir.join("downloads");
    std::fs::create_dir_all(&roots).unwrap();
    strict_roots(&mut s, vec![roots.clone()]);
    let (hash, file) = seeded(&s, &roots);
    // Decided when the torrent was incomplete; it is complete now.
    let mut w = deleting();
    w.when = Node::Cond(Cond {
        field: "progress".into(),
        op: Op::Lt,
        value: "50".into(),
        hold: None,
        tag: None,
    });
    let (report, log) = run_pass(&s, &w, &hash, None);
    assert_eq!(report.applied, 0);
    assert_eq!(report.skipped, 1);
    assert_eq!(report.stale, 1);
    assert!(file.exists(), "its file is still there");
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].outcome, "skipped");
    assert!(log[0].detail.contains("no longer matches"), "{log:?}");
    // And the torrent is still held by its engine.
    let (still, _) = run_pass(&s, &deleting(), &hash, None);
    assert_eq!(still.applied, 1, "a torrent that still matches goes");
    assert_eq!(still.stale, 0);
}

/// The look reads the pass's own record of `for` conditions: a torrent whose
/// condition has not held long enough on that record is spared, one that has is
/// deleted.
#[test]
fn d151_the_last_look_uses_the_same_timing() {
    let mut s = st("d151-timing");
    let roots = s.dir.join("downloads");
    std::fs::create_dir_all(&roots).unwrap();
    strict_roots(&mut s, vec![roots.clone()]);
    let (hash, file) = seeded(&s, &roots);
    let mut w = deleting();
    w.when = Node::Cond(Cond {
        field: "progress".into(),
        op: Op::Ge,
        value: "100".into(),
        hold: Some("7d".into()),
        tag: None,
    });
    let now = crate::store::now_secs();
    let timed_with = |since: i64| {
        let timed = rules::timed_conditions(&w.when).unwrap();
        let mut rows = rules::SinceRows::new();
        rows.entry(timed[0].key.clone())
            .or_default()
            .insert(hash.clone(), since);
        rulesrun::TimedPass {
            timed,
            timing: std::sync::Arc::new(rules::Timing::new(now, rows)),
            written: 0,
        }
    };
    let young = timed_with(now - 3600);
    let (report, _) = run_pass(&s, &w, &hash, Some(&young));
    assert_eq!((report.applied, report.stale), (0, 1));
    assert!(file.exists());
    let old = timed_with(now - 8 * 86400);
    let (report, _) = run_pass(&s, &w, &hash, Some(&old));
    assert_eq!((report.applied, report.stale), (1, 0));
    assert!(!file.exists());
}
