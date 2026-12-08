//! The bound on a pass that graduates: what takes one of its places, and what
//! it costs when every torrent is refused.

use super::*;
use crate::api::testing::{state_from, TestState};
use crate::rules::{Action, Cond, Node, Op, Trigger};
use std::cell::RefCell;

fn st(tag: &str) -> TestState {
    state_from(
        tag,
        "[daemon]\napi_key = \"0123456789abcdef0123456789abcdef\"\n",
    )
}

fn graduating() -> Workflow {
    Workflow {
        id: "grad".into(),
        name: "grad".into(),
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
        then: vec![Action::Graduate {
            to: "films".into(),
            allow_breaking_hardlinks: false,
        }],
        cap: rules::DEFAULT_CAP,
    }
}

fn matches(n: usize) -> Vec<rulesrun::Match> {
    (0..n)
        .map(|i| rulesrun::Match {
            info_hash: format!("{i:040x}"),
            name: format!("t{i}"),
            engine: "race".into(),
            total_size: 1.0,
            payload: None,
            actions: vec![Action::Graduate {
                to: "films".into(),
                allow_breaking_hardlinks: false,
            }],
        })
        .collect()
}

/// Run one pass with a graduation that is refused for the first `refused`
/// torrents and queued for the others. Answers the report and the hashes
/// that were queued.
fn pass(s: &TestState, n: usize, refused: usize) -> (rulesrun::PassReport, Vec<String>) {
    let w = graduating();
    let ms = matches(n);
    let queued = RefCell::new(Vec::new());
    let refuse: std::collections::HashSet<String> = ms
        .iter()
        .take(refused)
        .map(|m| m.info_hash.clone())
        .collect();
    let mut report = rulesrun::PassReport::default();
    apply_matches_with(
        &s.state,
        &w,
        &ms,
        &Default::default(),
        &mut report,
        &|_engine, hash, _category, _allow| {
            if refuse.contains(hash) {
                Err("moving would break hardlinks (hardlinks)".to_string())
            } else {
                queued.borrow_mut().push(hash.to_string());
                Ok(())
            }
        },
    );
    (report, queued.into_inner())
}

/// ⭐ Twenty torrents whose graduation is refused sit at the head of the
/// order, one that is accepted behind them. They keep their category and
/// match again every pass: if each took one of the places, the rule would be
/// blocked for good. A refusal takes none; the pass reaches the twenty-first.
#[test]
fn refused_graduations_do_not_take_the_places_of_the_pass() {
    let s = st("grad-cap-refused");
    let (report, queued) = pass(&s, rules::MAX_GRADUATIONS_PER_PASS + 1, 20);

    assert_eq!(queued, vec![format!("{:040x}", 20)], "the one that passes");
    assert_eq!(report.applied, 1);
    assert_eq!(report.failed, 20);
    assert!(!report.capped, "nothing was left over");

    // The twenty refusals are in the activity, each with its reason.
    let log = s
        .state
        .store
        .lock()
        .unwrap()
        .workflow_activity(1000)
        .unwrap();
    let failed: Vec<_> = log.iter().filter(|e| e.outcome == "failed").collect();
    assert_eq!(failed.len(), 20);
    assert!(failed.iter().all(|e| e.detail.contains("(hardlinks)")));
    assert_eq!(log.iter().filter(|e| e.outcome == "applied").count(), 1);
}

/// The twenty places are still twenty: a hundred accepted graduations queue
/// twenty, the rest wait for the next pass, and the report says so.
#[test]
fn twenty_queued_graduations_still_end_the_pass() {
    let s = st("grad-cap-twenty");
    let (report, queued) = pass(&s, 100, 0);
    assert_eq!(queued.len(), rules::MAX_GRADUATIONS_PER_PASS);
    assert_eq!(report.applied, rules::MAX_GRADUATIONS_PER_PASS);
    assert_eq!(report.failed, 0);
    assert!(report.capped);

    // Exactly twenty matches is not a capped pass: nothing is left over.
    let (report, queued) = pass(&s, rules::MAX_GRADUATIONS_PER_PASS, 0);
    assert_eq!(queued.len(), rules::MAX_GRADUATIONS_PER_PASS);
    assert!(!report.capped);
}

/// Refusals are free of places but not of cost: a pass whose every torrent is
/// refused stops after `MAX_GRADUATION_ATTEMPTS_PER_PASS` tries and says it
/// was capped.
#[test]
fn a_pass_of_refusals_stops_after_its_attempts() {
    let s = st("grad-cap-attempts");
    let n = rules::MAX_GRADUATION_ATTEMPTS_PER_PASS + 100;
    let (report, queued) = pass(&s, n, n);
    assert!(queued.is_empty());
    assert_eq!(report.failed, rules::MAX_GRADUATION_ATTEMPTS_PER_PASS);
    assert!(report.capped);

    // A torrent that passes within the attempts is still reached.
    let (report, queued) = pass(
        &s,
        rules::MAX_GRADUATION_ATTEMPTS_PER_PASS,
        rules::MAX_GRADUATION_ATTEMPTS_PER_PASS - 1,
    );
    assert_eq!(queued.len(), 1);
    assert!(!report.capped);
}
