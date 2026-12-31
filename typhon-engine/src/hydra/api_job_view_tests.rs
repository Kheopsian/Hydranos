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
    assert_eq!(names(store.list_active_jobs(1).unwrap()), [running.clone()]);
    let active = names(store.list_active_jobs(10).unwrap());
    assert_eq!((active.len(), &active[0]), (3, &running));
    assert!(!active.contains(ended));
    assert_eq!(names(store.list_ended_jobs(10).unwrap()), [ended.clone()]);
    assert_eq!(store.list_jobs(10).unwrap().len(), 4);
}
