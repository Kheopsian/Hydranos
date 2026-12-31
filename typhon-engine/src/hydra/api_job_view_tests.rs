use super::job_view;

/// A graduation carries its torrent's resume record in its params, tracker
/// URLs included. The job listing shows what the job does, not that.
#[test]
fn the_job_listing_leaves_out_the_record_a_graduation_carries() {
    let job = crate::store::Job {
        id: "j1".into(),
        kind: "graduate".into(),
        state: "running".into(),
        info_hash: "ab".repeat(20),
        params: serde_json::json!({
            "to_engine": "hoard",
            "record": {"trackers": [["https://tracker.example/announce?k=secret"]]},
        })
        .to_string(),
        progress_bytes: 0,
        total_bytes: 1,
        error: String::new(),
        created_at: 0,
        updated_at: 0,
    };
    let view = job_view(&job);
    assert!(view["params"].get("record").is_none());
    assert_eq!(
        view["params"]["to_engine"], "hoard",
        "the rest is still shown"
    );
}

/// The job under way was taken before all those that wait: the latest first
/// leaves it out of the listing as soon as the queue is longer than the limit.
#[test]
fn the_job_under_way_leads_the_active_ones_and_the_ended_ones_are_apart() {
    let store = crate::store::Store::open_in_memory().unwrap();
    store.ensure_schema().unwrap();
    let ids: Vec<String> = (0..4)
        .map(|n| {
            store
                .create_job("graduate", &format!("{n:040}"), "{}", 1)
                .unwrap()
        })
        .collect();
    let running = store.claim_next_job().unwrap().id;
    let ended = ids.iter().find(|id| **id != running).unwrap();
    store.cancel_job(ended).unwrap();

    let names = |jobs: Vec<crate::store::Job>| jobs.into_iter().map(|j| j.id).collect::<Vec<_>>();
    assert_eq!(
        names(store.list_active_jobs(1).unwrap()),
        std::slice::from_ref(&running)
    );
    let active = names(store.list_active_jobs(10).unwrap());
    assert_eq!((active.len(), &active[0]), (3, &running));
    assert!(!active.contains(ended));
    assert_eq!(names(store.list_ended_jobs(10).unwrap()), [ended.as_str()]);
    assert_eq!(store.list_jobs(10).unwrap().len(), 4);
}

fn job_ids(jobs: Vec<crate::store::Job>) -> Vec<String> {
    jobs.into_iter().map(|j| j.id).collect()
}

/// Moves to a node wait for hours, and can be many: the one job under way
/// stands before them.
#[test]
fn the_job_under_way_leads_those_that_wait_for_a_node() {
    let store = crate::store::Store::open_in_memory().unwrap();
    store.ensure_schema().unwrap();
    for n in 0..3 {
        let id = store
            .create_job("handoff", &format!("{n:040}"), "{}", 1)
            .unwrap();
        store.set_job_for_test(&id, "waiting", crate::store::now_secs() - 60);
    }
    let queued = store
        .create_job("graduate", &"a".repeat(40), "{}", 1)
        .unwrap();
    let running = store.claim_next_job().unwrap().id;
    assert_eq!(running, queued);
    let later = store
        .create_job("graduate", &"b".repeat(40), "{}", 1)
        .unwrap();
    assert_eq!(
        job_ids(store.list_active_jobs(1).unwrap()),
        std::slice::from_ref(&running)
    );
    let all = job_ids(store.list_active_jobs(10).unwrap());
    assert_eq!((all.len(), &all[0], &all[4]), (5, &running, &later));
}

/// A failure stays until something newer about the same files, however many
/// jobs ended since.
#[test]
fn a_failure_is_listed_until_something_newer_settles_it() {
    let store = crate::store::Store::open_in_memory().unwrap();
    store.ensure_schema().unwrap();
    let hash = "a".repeat(40);
    let add = |kind: &str, hash: &str, name: &str, state: &str, at: i64| {
        let id = store
            .create_job(
                kind,
                hash,
                &serde_json::json!({ "name": name }).to_string(),
                1,
            )
            .unwrap();
        store.set_job_for_test(&id, state, at);
        id
    };
    let now = crate::store::now_secs();
    let moved = add("graduate", &hash, "film", "failed", now - 500);
    let host = add("tracker_rehost", "", "a -> b", "failed", now - 400);
    add(
        "graduate",
        &"c".repeat(40),
        "old",
        "failed",
        now - 8 * 86_400,
    );
    for n in 0..5 {
        add("graduate", &format!("{n:040}"), "x", "done", now - 100);
    }
    // Sent to a node, or another tracker: they say nothing of these two.
    add("handoff", &hash, "film", "done", now - 300);
    add("tracker_rehost", "", "c -> d", "done", now - 300);
    // Given up before anything moved.
    add("graduate", &hash, "film", "cancelled", now - 200);
    assert_eq!(
        job_ids(store.list_unsettled_jobs(10).unwrap()),
        [host.clone(), moved]
    );
    add("move_data", &hash, "film", "queued", now - 50);
    assert_eq!(job_ids(store.list_unsettled_jobs(10).unwrap()), [host]);
    add("tracker_rehost", "", "a -> b", "done", now - 50);
    assert!(store.list_unsettled_jobs(10).unwrap().is_empty());
}
