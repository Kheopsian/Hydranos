//! The workflow routes, and the task that runs them.
//!
//! Kept out of api.rs, which is already nine thousand lines. Everything here
//! goes through the same `authorised` gate as the rest of `/api`.

use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use std::sync::Arc;

use crate::api::AppState;
use crate::rules::{self, Workflow};
use crate::rulesrun;

fn refuse() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({"error": "Invalid or missing API key"})),
    )
        .into_response()
}

fn bad(msg: impl std::fmt::Display) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({"error": msg.to_string()})),
    )
        .into_response()
}

/// Serialise a stored workflow back out, body included.
fn to_json(s: &crate::store::StoredWorkflow) -> serde_json::Value {
    let body: serde_json::Value = serde_json::from_str(&s.body).unwrap_or(serde_json::Value::Null);
    serde_json::json!({
        "id": s.id,
        "name": s.name,
        "enabled": s.enabled,
        "position": s.position,
        // Absent from a body saved before events existed: those all ran on
        // a timer, and say so.
        "trigger": body.get("trigger").cloned().unwrap_or_else(|| serde_json::json!("schedule")),
        "interval_secs": s.interval_secs,
        "last_run": s.last_run,
        "when": body.get("when").cloned().unwrap_or(serde_json::Value::Null),
        "then": body.get("then").cloned().unwrap_or(serde_json::Value::Null),
        "cap": body.get("cap").cloned().unwrap_or(serde_json::Value::Null),
    })
}

/// Why a workflow that is limited to one engine cannot do what it says, when
/// a label it sets puts a torrent in a category of the other mode: needs this
/// node's categories and engines, which the compiler does not see.
///
/// A workflow that may reach torrents of both engines is not judged here --
/// it is judged torrent by torrent when it runs (see `rulesrun::apply`).
fn category_problem(state: &AppState, w: &Workflow) -> Option<String> {
    let engine = rules::engine_scope(&w.when)?;
    w.then.iter().find_map(|a| match a {
        rules::Action::SetCategory { to } => {
            crate::api::check_category_label(state, engine, to).err()
        }
        _ => None,
    })
}

/// What is wrong with a stored workflow, for the list: it no longer
/// compiles (or never did, saved by an older version), or sets a label it may
/// not. `None` for a sound one. A body that does not parse says so.
fn problem_of(state: &AppState, s: &crate::store::StoredWorkflow) -> Option<String> {
    let w: Workflow = match serde_json::from_str(&s.body) {
        Ok(w) => w,
        Err(e) => return Some(format!("the stored workflow cannot be read: {e}")),
    };
    if let Err(e) = rules::compile_workflow(&w) {
        return Some(e.to_string());
    }
    category_problem(state, &w)
}

pub async fn list(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    if !crate::api::authorised(&state, &headers, &query) {
        return refuse();
    }
    let rows = {
        let store = state.store.lock().unwrap();
        store.workflows().unwrap_or_default()
    };
    // Compiled off the async runtime, like a save: a pattern may be costly.
    let st = state.clone();
    let listed = tokio::task::spawn_blocking(move || {
        rows.iter()
            .map(|s| {
                let mut v = to_json(s);
                v["problem"] = match problem_of(&st, s) {
                    Some(p) => serde_json::json!(p),
                    None => serde_json::Value::Null,
                };
                v
            })
            .collect::<Vec<_>>()
    })
    .await;
    match listed {
        Ok(v) => Json(v).into_response(),
        Err(e) => bad(e),
    }
}

/// The field catalogue the editor builds its dropdowns from.
///
/// Served from `rules::FIELDS`, the same constant the compiler validates
/// against. A field cannot appear in the editor and be rejected on save, or
/// exist in the engine and be missing from the editor.
pub async fn fields(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    if !crate::api::authorised(&state, &headers, &query) {
        return refuse();
    }
    let out: Vec<serde_json::Value> = rules::FIELDS
        .iter()
        .map(|(name, kind)| {
            let (kind_name, ops): (&str, &[&str]) = match kind {
                rules::Kind::Text => (
                    "text",
                    &["eq", "ne", "contains", "not_contains", "starts_with", "ends_with", "matches"],
                ),
                rules::Kind::Number => ("number", &["eq", "ne", "gt", "ge", "lt", "le"]),
                rules::Kind::Duration => ("duration", &["gt", "ge", "lt", "le", "eq", "ne"]),
                rules::Kind::Size => ("size", &["gt", "ge", "lt", "le", "eq", "ne"]),
                rules::Kind::Percent => ("percent", &["eq", "ne", "gt", "ge", "lt", "le"]),
                rules::Kind::Bool => ("bool", &["eq", "ne"]),
                rules::Kind::Tags => ("tags", &["has_tag", "not_has_tag"]),
            };
            // The editor shows these; the engine is sent `name`. "not_contains"
            // and "ne" are how the matcher spells it, not how anyone reads it.
            let ops_labelled: Vec<serde_json::Value> = ops
                .iter()
                .map(|o| serde_json::json!({"op": o, "label": op_label(o, *kind)}))
                .collect();
            serde_json::json!({
                "name": name,
                "label": field_label(name),
                "group": field_group(name),
                "kind": kind_name,
                "operators": ops,
                "operators_labelled": ops_labelled,
                // Where the editor should get the list of possible values, when
                // there is one. Typing a category by hand is how a rule ends up
                // pointing at a category that does not exist, matching nothing,
                // and looking perfectly correct while it does it.
                // The one field with an argument: which tag. Sent as `tag` in
                // the condition; the editor draws a list of the existing tags.
                "arg": if *name == "tag_age" {
                    serde_json::json!({"key": "tag", "label": "tag", "choices_from": "tags"})
                } else {
                    serde_json::Value::Null
                },
                "choices_from": match *name {
                    "category" => "categories",
                    "tags" => "tags",
                    "tracker_host" => "trackers",
                    "engine" => "engines",
                    _ => "",
                },
                "choices": match (*name, kind) {
                    ("state", _) => serde_json::json!(rules::STATES),
                    ("tracker_error_class", _) => serde_json::json!(rules::TRACKER_ERROR_CLASSES),
                    (_, rules::Kind::Bool) => serde_json::json!(["true", "false"]),
                    _ => serde_json::Value::Null,
                },
                // What the editor should show under the value box. A duration
                // typed as "2 days" is the commonest way to get a rule that
                // silently never fires.
                // Per FIELD first: the confusing part of these is what the
                // number means, not how to type it.
                "hint": match *name {
                    "link_count" => "counts every hardlink, ours included: two cross-seeds of each other both say 2",
                    "external_links" => "0 means only Hydranos points at these files, so deleting them loses nothing",
                    "freeable_bytes" => "only files nothing else points at; deleting a shared one frees nothing",
                    "data_missing" => "the torrent is seeding data it cannot read",
                    "shared_blocks" => "true when one of its files shares disk blocks with another file (a clone made by cp --reflink or a copy-on-write copy) on btrfs or XFS. Hydranos cannot tell whose clone it is: clones made by Hydranos itself or between cross-seeds count as shared, and on btrfs with snapshots almost every file reads as shared. It is measured only while an enabled workflow uses this condition: until the link scan next comes by a torrent after one is added (within a day) it is unknown. This condition is never true where blocks cannot be measured (ZFS, tmpfs, ...) nor while the value is unknown, whatever the comparison (= true, = false, != true, or inside a not)",
                    "tracker_error_class" => "dead only when every tracker it announces to answered that the torrent is unregistered or deleted; a tracker not heard from yet or still retrying counts as alive, and one that cannot be reached is never dead",
                    "tag_age" => "how long ago the chosen tag was set on the torrent; a torrent without that tag never matches. A tag set before dates were kept counts from the day they began",
                    "seeding_time" => "time actually spent seeding since the torrent completed; stopped time is not counted",
                    "ratio" => "uploaded divided by downloaded, or by the data held when under 1% of it was downloaded (a cross-seed); 0 when nothing is held or downloaded",
                    _ => match kind {
                        rules::Kind::Duration => "2d, 36h, 90m, or seconds",
                        rules::Kind::Size => "500GB or 500GiB (they differ)",
                        rules::Kind::Percent => "0 to 100",
                        rules::Kind::Bool => "true or false",
                        rules::Kind::Tags => "one tag name",
                        _ => "",
                    },
                },
            })
        })
        .collect();
    Json(serde_json::json!({"fields": out, "groups": FIELD_GROUPS})).into_response()
}

/// The groups of the editor's field list, in the order they are shown.
/// "Other" is last: it is where a field lands when nobody has said what it
/// describes, so it stays visible instead of vanishing from the list.
const FIELD_GROUPS: &[&str] = &[
    "Torrent",
    "State",
    "Tracker",
    "Transfer",
    "Time",
    "Disk & hardlinks",
    "Other",
];

/// What a field describes, for the editor's `<optgroup>`s. A field missing
/// here is "Other", not hidden; a test fails until every field has a group.
fn field_group(name: &str) -> &'static str {
    match name {
        "name" | "info_hash" | "category" | "tags" | "engine" | "save_path" | "private"
        | "multi_file" => "Torrent",
        "state" | "user_paused" | "progress" | "torrent_error" | "data_missing" => "State",
        "tracker_host"
        | "tracker_error"
        | "tracker_error_msg"
        | "tracker_error_class"
        | "num_seeds" => "Tracker",
        "ratio" | "total_uploaded" | "total_downloaded" | "upload_rate" | "download_rate"
        | "num_peers" | "swarm_seeds" | "swarm_leechers" => "Transfer",
        "added_age" | "completed_age" | "seeding_time" | "tag_age" => "Time",
        "total_size" | "free_space" | "link_count" | "external_links" | "freeable_bytes"
        | "shared_blocks" => "Disk & hardlinks",
        _ => "Other",
    }
}

/// A field name as a person reads it.
///
/// The engine's name is the wire format and stays untouched: renaming
/// `completed_age` would break every stored rule. This is the other end.
fn field_label(name: &str) -> String {
    match name {
        "name" => "torrent name",
        "info_hash" => "info hash",
        "category" => "category",
        "tags" => "tags",
        "state" => "state",
        "engine" => "engine",
        "save_path" => "save path",
        "tracker_host" => "tracker",
        "tracker_error" => "has a tracker error",
        "tracker_error_msg" => "tracker error message",
        "tracker_error_class" => "kind of tracker error, on every tracker",
        "torrent_error" => "has a torrent error",
        "user_paused" => "stopped by hand",
        "multi_file" => "has several files",
        "progress" => "progress",
        "ratio" => "ratio",
        "total_size" => "size",
        "total_uploaded" => "uploaded",
        "total_downloaded" => "downloaded",
        "upload_rate" => "upload rate",
        "download_rate" => "download rate",
        "num_peers" => "connected peers",
        "num_seeds" => "seeds the tracker reports",
        "swarm_seeds" => "seeds in swarm",
        "swarm_leechers" => "leechers in swarm",
        "added_age" => "time since added",
        "completed_age" => "time since completed",
        "seeding_time" => "time spent seeding",
        "free_space" => "free space where it is stored",
        // ⚠️ "name" is how POSIX counts this, and it is the wrong word here:
        // in a torrent client it reads as the torrent's name, so the label
        // suggested a string comparison when the question is about the bytes.
        // "hardlink" is the word for what these actually are.
        "link_count" => "hardlinks to its files",
        "external_links" => "hardlinks from outside Hydranos",
        "freeable_bytes" => "space deleting would really free",
        "data_missing" => "its files are missing from disk",
        "shared_blocks" => "blocks shared with another file (reflink)",
        "tag_age" => "time since a tag was set",
        // A field added to FIELDS without a label still works; it
        // just reads as the engine spells it.
        other => return other.to_string(),
    }
    .to_string()
}

/// An operator as a person reads it, which depends on what it compares.
///
/// "greater than" is right for a ratio and wrong for an age: `added_age > 2d`
/// means added MORE than two days ago, and reading it as "greater" is how a
/// rule gets written backwards.
fn op_label(op: &str, kind: rules::Kind) -> String {
    match (op, kind) {
        ("eq", rules::Kind::Bool) => "is",
        ("ne", rules::Kind::Bool) => "is not",
        ("eq", _) => "is",
        ("ne", _) => "is not",
        ("contains", _) => "contains",
        ("not_contains", _) => "does not contain",
        ("starts_with", _) => "starts with",
        ("ends_with", _) => "ends with",
        ("matches", _) => "matches regex",
        ("has_tag", _) => "has tag",
        ("not_has_tag", _) => "does not have tag",
        ("gt", rules::Kind::Duration) => "is older than",
        ("ge", rules::Kind::Duration) => "is at least",
        ("lt", rules::Kind::Duration) => "is newer than",
        ("le", rules::Kind::Duration) => "is at most",
        ("gt", _) => "is more than",
        ("ge", _) => "is at least",
        ("lt", _) => "is less than",
        ("le", _) => "is at most",
        other => return other.0.to_string(),
    }
    .to_string()
}

/// A fresh workflow id.
///
/// ⚠️ It used to be `wf<seconds>`, and the store's primary key does not
/// "enforce" anything on an upsert: two workflows created in the same second
/// got the same id, and the second silently REPLACED the first. A script
/// creating a few rules in a row kept only the last. Nanoseconds plus a
/// process counter cannot meet twice.
fn new_workflow_id() -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("wf{nanos:x}{n:x}")
}

/// Parse and validate a workflow from a request body.
fn parse(body: &str) -> Result<Workflow, String> {
    let mut w: Workflow = serde_json::from_str(body).map_err(|e| e.to_string())?;
    if w.name.trim().is_empty() {
        return Err("a workflow needs a name".into());
    }
    if w.id.trim().is_empty() {
        w.id = new_workflow_id();
    }
    w.interval_secs = w.interval_secs.max(rules::MIN_INTERVAL_SECS);
    if w.cap == 0 {
        w.cap = rules::DEFAULT_CAP;
    }
    w.cap = w.cap.min(rules::MAX_CAP);
    // Compiled before it is stored. A rule that cannot compile is a rule that
    // would fail silently every interval forever, and the operator would find
    // out by noticing nothing happened.
    let _ = rules::compile_workflow(&w).map_err(|e| e.to_string())?;
    Ok(w)
}

/// `parse`, off the async runtime: it compiles the whole condition tree, and a
/// pattern that is expensive to build must not stall the other requests.
async fn parse_off_runtime(body: String) -> Result<Workflow, String> {
    tokio::task::spawn_blocking(move || parse(&body))
        .await
        .map_err(|e| e.to_string())?
}

pub async fn save(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    if !crate::api::authorised(&state, &headers, &query) {
        return refuse();
    }
    let w = match parse_off_runtime(body).await {
        Ok(w) => w,
        Err(e) => return bad(e),
    };
    // Only for one that will run: the list's on/off box posts the whole
    // workflow back, and one stored before this refusal must go off.
    if w.enabled {
        if let Some(why) = category_problem(&state, &w) {
            return bad(why);
        }
    }
    let stored = crate::store::StoredWorkflow {
        id: w.id.clone(),
        name: w.name.clone(),
        body: serde_json::to_string(&w).unwrap_or_default(),
        enabled: w.enabled,
        position: w.position,
        interval_secs: w.interval_secs,
        last_run: 0,
    };
    {
        let store = state.store.lock().unwrap();
        if let Err(e) = store.put_workflow(&stored) {
            return bad(e);
        }
    }
    // A workflow switched off is not watched: what it knew about how long
    // things have held goes stale, and switching it on again must not act on
    // dates from before. It starts from zero.
    if !w.enabled {
        let (st, id) = (state.clone(), w.id.clone());
        let _ = tokio::task::spawn_blocking(move || purge_since(&st, Some(&id))).await;
    }
    Json(to_json(&stored)).into_response()
}

pub async fn remove(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    if !crate::api::authorised(&state, &headers, &query) {
        return refuse();
    }
    let gone = {
        let store = state.store.lock().unwrap();
        store.delete_workflow(&id).unwrap_or(false)
    };
    if !gone {
        // An honest 404, not an ok that deleted nothing.
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no such workflow"})),
        )
            .into_response();
    }
    // Its record of `for` conditions goes with it, a batch at a time: it may
    // hold a row per torrent, and one DELETE of a million would hold the
    // writer for the whole of it.
    let st = state.clone();
    let _ = tokio::task::spawn_blocking(move || purge_since(&st, None)).await;
    Json(serde_json::json!({"status": "ok"})).into_response()
}

/// Clear the rows of one workflow, or of workflows that no longer exist
/// (`None`), in batches.
fn purge_since(state: &AppState, workflow: Option<&str>) {
    let limit = rulesrun::SINCE_BATCH as i64;
    loop {
        let n = match state.store.lock() {
            Ok(store) => match workflow {
                Some(id) => store.rule_since_purge_workflow(id, limit),
                None => store.rule_since_purge_orphans(limit),
            },
            Err(_) => return,
        };
        if !matches!(n, Ok(n) if n > 0) {
            return;
        }
    }
}

/// What this workflow WOULD do, right now, changing nothing.
///
/// Takes a whole workflow in the body rather than an id, so an unsaved draft
/// can be previewed. Runs `rulesrun::evaluate` -- the same function the pass
/// runs -- because a preview computed differently is a preview of something
/// else.
pub async fn preview(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    if !crate::api::authorised(&state, &headers, &query) {
        return refuse();
    }
    let w = match parse_off_runtime(body).await {
        Ok(w) => w,
        Err(e) => return bad(e),
    };
    if let Some(why) = category_problem(&state, &w) {
        return bad(why);
    }

    if w.trigger.is_event() {
        let run = move || match w.trigger {
            rules::Trigger::Added => preview_added(&state, &w),
            _ => preview_completion(&state, &w),
        };
        return match tokio::task::spawn_blocking(run).await {
            Ok(Ok(v)) => Json(v).into_response(),
            Ok(Err(e)) => bad(e),
            Err(e) => bad(e),
        };
    }

    // A preview never writes the record of `for` conditions.
    let decided = tokio::task::spawn_blocking(move || decide(&state, &w, false)).await;
    let Decision {
        matches,
        report,
        rechecked,
        no_longer,
        timed,
        pending,
        ..
    } = match decided {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => return bad(e),
        Err(e) => return bad(e),
    };
    let sample: Vec<serde_json::Value> = matches
        .iter()
        .take(200)
        .map(|m| {
            let mut v = serde_json::json!({
                "info_hash": m.info_hash,
                "name": m.name,
                "engine": m.engine,
                "total_size": m.total_size,
            });
            if let Some(tp) = &timed {
                v["held"] = serde_json::json!(tp.held_for(&m.info_hash));
            }
            v
        })
        .collect();
    let mut out = serde_json::json!({
        "matched": report.matched,
        "would_apply": matches.len(),
        "skipped": report.skipped,
        "capped": report.capped,
        "breaker": report.breaker,
        "freed_bytes": report.freed_bytes,
        "rechecked": rechecked,
        "no_longer_true": no_longer,
        "sample": sample,
    });
    // A rule with a `for`: the torrents that satisfy it but have not held
    // long enough, with since when (null: from this very moment) and when the
    // rule will fire on them.
    if timed.is_some() {
        out["waiting"] = pending.0.into();
        out["waiting_sample"] = serde_json::json!(pending.1);
    }
    Json(out).into_response()
}

/// What a completion workflow would do to the downloads under way now.
///
/// The catalogue as it stands is the wrong sample: a torrent that finished
/// last month never fires the event again. The torrents that WILL fire it are
/// the ones still downloading, so the preview is run on those -- the filter
/// and the convergence check exactly as the event will run them, minus the
/// cap, which an event of one torrent never reaches.
fn preview_completion(state: &AppState, w: &Workflow) -> Result<serde_json::Value, String> {
    let mut facts = gather_all(state, rulesrun::Want::of(w))?;
    facts.retain(|f| f.progress < 100.0);
    let unbounded = Workflow {
        cap: usize::MAX,
        ..w.clone()
    };
    let (matches, report) = rulesrun::evaluate_each(&unbounded, &facts)?;
    let sample: Vec<serde_json::Value> = matches
        .iter()
        .take(200)
        .map(|m| serde_json::json!({"info_hash": m.info_hash, "name": m.name, "engine": m.engine, "total_size": m.total_size}))
        .collect();
    Ok(serde_json::json!({
        "trigger": "completed",
        "downloading": facts.len(),
        "matched": report.matched,
        "would_apply": matches.len(),
        "skipped": report.skipped,
        "capped": false,
        "freed_bytes": report.freed_bytes,
        "rechecked": 0,
        "no_longer_true": 0,
        "sample": sample,
    }))
}

/// Preview an "on add" workflow on the torrents added in the last day.
///
/// The torrents that will fire it do not exist yet; the latest arrivals are
/// the closest stand-in for what keeps arriving, judged by the filter and the
/// convergence check exactly as the event will judge each new one.
fn preview_added(state: &AppState, w: &Workflow) -> Result<serde_json::Value, String> {
    let mut facts = gather_all(state, rulesrun::Want::of(w))?;
    facts.retain(|f| f.added_age < RECENT_ADD_SECS);
    let unbounded = Workflow {
        cap: usize::MAX,
        ..w.clone()
    };
    let (matches, report) = rulesrun::evaluate_each(&unbounded, &facts)?;
    let sample: Vec<serde_json::Value> = matches
        .iter()
        .take(200)
        .map(|m| serde_json::json!({"info_hash": m.info_hash, "name": m.name, "engine": m.engine, "total_size": m.total_size}))
        .collect();
    Ok(serde_json::json!({
        "trigger": "added",
        "recent": facts.len(),
        "matched": report.matched,
        "would_apply": matches.len(),
        "skipped": report.skipped,
        "capped": false,
        "freed_bytes": report.freed_bytes,
        "rechecked": 0,
        "no_longer_true": 0,
        "sample": sample,
    }))
}

/// The window `preview_added` samples: a day of arrivals.
const RECENT_ADD_SECS: f64 = 86400.0;

/// Facts for every engine this node runs, or why they cannot be read.
fn gather_all(state: &AppState, want: rulesrun::Want) -> Result<Vec<rules::Facts>, String> {
    gather_all_with(state, &std::collections::HashMap::new(), want)
}

/// What one pass decided, and the link facts it decided on.
struct Decision {
    matches: Vec<rulesrun::Match>,
    report: rulesrun::PassReport,
    /// Returned rather than kept private: the delete guard has to check
    /// against the very measurement the pass decided on.
    links: std::collections::HashMap<String, crate::linkindex::LinkFacts>,
    /// Candidates measured again before acting, and those of them the fresh
    /// measurement no longer justified.
    rechecked: usize,
    no_longer: usize,
    /// The `for` conditions of the workflow, when it has any.
    timed: Option<rulesrun::TimedPass>,
    /// Torrents waiting on time alone: (how many, the first few). Only a dry
    /// decision looks for them.
    pending: (usize, Vec<rulesrun::Pending>),
}

/// How many waiting torrents a preview describes.
const PENDING_SAMPLE: usize = 200;

/// Decide what a workflow would do. The single path the timer, the run
/// button and the preview all take.
///
/// ⭐ A rule on hardlinks reads the LINK INDEX, which the background scanner
/// keeps (`linkscan`), and never stats the catalogue itself: at a million
/// torrents that was millions of `statx` on the request that asked, and a
/// dry-run that answered after the person had given up. Then the torrents it
/// would act on -- a few hundred at most, `cap` bounds them -- are measured
/// again NOW, written back, and the rule is evaluated once more on that. A
/// candidate whose files changed since the index saw them drops out here,
/// before anything is done to it.
///
/// `persist` is a real pass: it writes the transitions of the workflow's `for`
/// conditions (batched, see `rulesrun::track_since`). A preview or a dry run
/// reads the record and writes nothing.
fn decide(state: &AppState, w: &Workflow, persist: bool) -> Result<Decision, String> {
    let now = crate::store::now_secs();
    if !rules::needs_link_scan(&w.when) {
        let mut facts = gather_all(state, rulesrun::Want::of(w))?;
        rulesrun::fill_tag_ages(&state.store, &w.when, &mut facts, now)?;
        let timed = rulesrun::track_since(&state.store, w, &facts, now, persist)?;
        let (matches, report) = rulesrun::evaluate_with(w, &facts, timed.as_ref())?;
        let pending = pending_of(w, &facts, timed.as_ref(), persist)?;
        return Ok(Decision {
            matches,
            report,
            links: Default::default(),
            rechecked: 0,
            no_longer: 0,
            timed,
            pending,
        });
    }

    // On the read connection: a pass must not hold the writer while it reads
    // a million rows.
    let known = rulesrun::stored_copies(&state.engines, &state.store);
    let cat = rulesrun::catalogue_from(&state.engines, &known);
    drop(known);
    let measured = rulesrun::read_measured(&cat, &state.store).map_err(|e| e.to_string())?;
    // The same computation the list's "Hardlinks" column is built from, cf
    // `rulesrun::links_from_measured`.
    let rulesrun::StoredLinks {
        mut entries,
        origin,
        mut measured_at,
        links,
    } = rulesrun::links_from_measured(&cat, measured);
    let mut facts = gather_all_with(state, &links, rulesrun::Want::of(w))?;
    rulesrun::fill_tag_ages(&state.store, &w.when, &mut facts, now)?;
    let timed = rulesrun::track_since(&state.store, w, &facts, now, persist)?;
    let (first, _) = rulesrun::evaluate_with(w, &facts, timed.as_ref())?;

    let want: std::collections::HashSet<String> =
        first.iter().map(|m| m.info_hash.clone()).collect();
    // The candidates' paths, resolved now: the catalogue does not hold them.
    let (picked, plan): (Vec<usize>, Vec<_>) = (0..entries.len())
        .filter(|&i| want.contains(&entries[i].0))
        .filter_map(|i| Some((i, (entries[i].0.clone(), cat[origin[i]].paths()?))))
        .unzip();
    let fresh = rulesrun::stat_plan_with(
        plan,
        rulesrun::scan_threads(),
        rules::uses_field(&w.when, "shared_blocks"),
    );
    let mut rows = Vec::with_capacity(picked.len());
    for (&i, e) in picked.iter().zip(fresh) {
        let stats: Vec<_> = e.1.iter().map(|(_, st)| *st).collect();
        rows.push(rulesrun::link_row(&cat[origin[i]], &stats, now));
        entries[i] = crate::linkindex::keyed(e);
        measured_at[i] = now;
    }
    if !rows.is_empty() {
        let store = state.store.lock().map_err(|_| "store lock")?;
        store.put_link_rows(&rows).map_err(|e| e.to_string())?;
    }

    // Only the candidates' facts change: the others were not re-measured, and
    // letting them in now would act on what nobody just looked at.
    let links = crate::linkindex::compute(&entries);
    // What this pass decided on is the freshest whole-catalogue answer there
    // is: the list shows it from now on, so a torrent the pass just tagged
    // "noHL" does not sit beside a column still reading the old count.
    state
        .engines
        .publish_link_summary(rulesrun::link_summary(&cat, &origin, &measured_at, &links));
    rulesrun::patch_link_facts(&mut facts, &links, &want);
    let (second, report) = rulesrun::evaluate_with(w, &facts, timed.as_ref())?;
    let matches: Vec<_> = second
        .into_iter()
        .filter(|m| want.contains(&m.info_hash))
        .collect();
    let pending = pending_of(w, &facts, timed.as_ref(), persist)?;
    Ok(Decision {
        no_longer: first.len().saturating_sub(matches.len()),
        rechecked: picked.len(),
        matches,
        report,
        links,
        timed,
        pending,
    })
}

/// The torrents a dry decision finds waiting on time alone. A real pass has
/// no use for them and does not look.
fn pending_of(
    w: &Workflow,
    facts: &[rules::Facts],
    timed: Option<&rulesrun::TimedPass>,
    persist: bool,
) -> Result<(usize, Vec<rulesrun::Pending>), String> {
    match timed {
        Some(tp) if !persist => rulesrun::pending(w, facts, tp, PENDING_SAMPLE),
        _ => Ok((0, Vec::new())),
    }
}

/// `gather_all`, with the link facts of a pass that has them.
///
/// ⭐ What the store could not say is not "no tag, no category, not paused",
/// which a condition such as "does not have the tag keep" would take: a read
/// that fails is an error, and a torrent the store has no readable row for is
/// left out. It is judged again at the next pass.
fn gather_all_with(
    state: &AppState,
    links: &std::collections::HashMap<String, crate::linkindex::LinkFacts>,
    want: rulesrun::Want,
) -> Result<Vec<rules::Facts>, String> {
    let ids: Vec<String> = state
        .engines
        .engines()
        .iter()
        .map(|e| e.id.clone())
        .collect();
    // ⚠️ The READ connection, a page at a time (`StoreLock::workflow_facts`):
    // on the writer this held every add, tag and pause for twenty seconds and
    // more at a million torrents, and holding the read connection through the
    // map and the walk of the engine's torrents kept every list waiting too.
    // `gather` takes no connection: nothing after the rows needs one.
    let mut out = Vec::new();
    for id in ids {
        let stored = state
            .store
            .workflow_facts(&id)
            .map_err(|e| format!("the torrents of {id} cannot be read: {e}"))?;
        out.extend(
            rulesrun::gather(&state.engines, &stored, &id, links, want)
                .into_iter()
                .filter(|f| stored.contains_key(&f.info_hash)),
        );
    }
    Ok(out)
}

/// Whether the query asks for a dry run.
///
/// A real run is still what a bare `POST .../run` does (the button, and every
/// client written against it). But the decision is no longer a substring test:
/// the `dry` parameter (also spelt `dry_run` or `dryrun`, any case) is decoded,
/// and anything but an explicit "no" (`0`, `false`, `no`, `off`) is a dry run,
/// so `dry=true`, `dry=on` or a stray `DRY=` can never execute for real.
fn is_dry_run(query: &str) -> bool {
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if !matches!(
            k.to_ascii_lowercase().as_str(),
            "dry" | "dry_run" | "dryrun"
        ) {
            continue;
        }
        let v = v.trim().to_ascii_lowercase();
        if !matches!(v.as_str(), "0" | "false" | "no" | "off") {
            return true;
        }
    }
    false
}

/// Run one workflow now. `?dry=1` previews; without `dry` it runs for real.
pub async fn run_now(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    if !crate::api::authorised(&state, &headers, &query) {
        return refuse();
    }
    let dry = is_dry_run(&query);
    let stored = {
        let store = state.store.lock().unwrap();
        store.workflow(&id).ok().flatten()
    };
    let Some(stored) = stored else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no such workflow"})),
        )
            .into_response();
    };
    let w: Workflow = match serde_json::from_str(&stored.body) {
        Ok(w) => w,
        Err(e) => return bad(e),
    };
    if w.trigger != rules::Trigger::Schedule {
        // Running it "now" would mean inventing the event, and the only
        // honest candidates -- torrents that finished at some point -- are
        // exactly what an event workflow exists NOT to act on.
        return bad(match w.trigger {
            rules::Trigger::Added => "this workflow runs when a torrent is added; use Preview to see what it would do to the last day's arrivals",
            _ => "this workflow runs when a download completes; use Preview to see which downloads it would act on",
        });
    }
    // Off the async runtime: a pass reads the link index and stats its
    // candidates, which is disk wait a request thread must not sit in.
    match tokio::task::spawn_blocking(move || run_one(&state, &w, dry)).await {
        Ok(report) => Json(report).into_response(),
        Err(e) => bad(e),
    }
}

/// One pass of one workflow. The single path both the timer and the button use.
pub fn run_one(state: &AppState, w: &Workflow, dry: bool) -> serde_json::Value {
    let Decision {
        matches,
        mut report,
        links,
        rechecked,
        no_longer,
        timed,
        pending,
    } = match decide(state, w, !dry) {
        Ok(d) => d,
        Err(e) => {
            // A pass that cannot even compile -- a workflow stored by an
            // older version, say -- is in the activity too, not only in the
            // answer nobody reads on a timer: the page lists it.
            if !dry {
                let store = state.store.lock().unwrap();
                let _ = store.log_workflow_activity(&crate::store::ActivityEntry {
                    at: crate::store::now_secs(),
                    workflow_id: w.id.clone(),
                    workflow_name: w.name.clone(),
                    action: "pass".into(),
                    outcome: "failed".into(),
                    detail: e.clone(),
                    ..Default::default()
                });
            }
            return serde_json::json!({"error": e});
        }
    };

    if dry {
        if matches.is_empty() {
            let store = state.store.lock().unwrap();
            let _ = store.log_workflow_activity(&crate::store::ActivityEntry {
                at: crate::store::now_secs(),
                workflow_id: w.id.clone(),
                workflow_name: w.name.clone(),
                action: "dry_run".into(),
                outcome: "dry_run_no_match".into(),
                ..Default::default()
            });
        }
        let mut out = serde_json::json!({
            "dry_run": true,
            "matched": report.matched,
            "would_apply": matches.len(),
            "skipped": report.skipped,
            "capped": report.capped,
            "breaker": report.breaker,
            "rechecked": rechecked,
            "no_longer_true": no_longer,
        });
        if timed.is_some() {
            out["waiting"] = pending.0.into();
        }
        return out;
    }

    apply_matches(state, w, &matches, &links, &mut report, timed.as_ref());

    {
        let store = state.store.lock().unwrap();
        let _ = store.mark_workflow_run(&w.id, crate::store::now_secs());
    }
    let mut out = serde_json::json!({
        "matched": report.matched,
        "applied": report.applied,
        "skipped": report.skipped,
        "failed": report.failed,
        "capped": report.capped,
        "breaker": report.breaker,
        "rechecked": rechecked,
        "no_longer_true": no_longer,
    });
    if report.stale > 0 {
        out["stale_skipped"] = report.stale.into();
    }
    if let Some(tp) = &timed {
        out["since_rows_written"] = tp.written.into();
    }
    out
}

/// Phase two for a set of matches: carry each out, log each outcome.
///
/// The one place actions are done, whether a timer, a button or an event
/// decided on them.
fn apply_matches(
    state: &AppState,
    w: &Workflow,
    matches: &[rulesrun::Match],
    links: &std::collections::HashMap<String, crate::linkindex::LinkFacts>,
    report: &mut rulesrun::PassReport,
    timed: Option<&rulesrun::TimedPass>,
) {
    apply_matches_inner(
        state,
        w,
        matches,
        links,
        report,
        &|engine: &str, hash: &str, category: &str, to: &str, allow: bool| {
            crate::api::queue_category_graduation(state, engine, hash, category, to, allow)
        },
        timed,
    );
}

/// Is this torrent still one the rule deletes, judged on its facts as they are
/// NOW and on the pass's own record of its `for` conditions? The decision may
/// be minutes old when the action comes; a torrent that no longer matches is
/// left alone. `None` when its facts cannot be read (the store does not
/// answer, or the torrent is gone from its engine): nothing says it still
/// matches, so it is left alone too.
fn still_deletes(
    state: &AppState,
    w: &Workflow,
    m: &rulesrun::Match,
    timed: Option<&rulesrun::TimedPass>,
) -> Option<bool> {
    let mut f = {
        let store = state.store.read().ok()?;
        let mut f = rulesrun::gather_one_with(
            &state.engines,
            &store,
            &m.engine,
            &m.info_hash,
            rulesrun::Want::of(w),
        )?;
        if rules::needs_link_scan(&w.when) {
            rulesrun::link_facts_one(&state.engines, &store, &m.engine, &mut f);
        }
        f
    };
    rulesrun::fill_tag_ages(
        &state.store,
        &w.when,
        std::slice::from_mut(&mut f),
        crate::store::now_secs(),
    )
    .ok()?;
    let (again, _) = rulesrun::evaluate_with(w, &[f], timed).ok()?;
    Some(
        again
            .iter()
            .any(|a| a.info_hash == m.info_hash && a.actions.iter().any(rules::Action::is_delete)),
    )
}

/// How a graduation is queued (engine, hash, category, target engine or empty,
/// allow breaking hardlinks): `api::queue_category_graduation`, or a stand-in
/// in a test.
type QueueGraduation<'a> = dyn Fn(&str, &str, &str, &str, bool) -> Result<(), String> + 'a;

/// `apply_matches`, with the way a graduation is queued given.
///
/// ⭐ A workflow that graduates is bounded here, by what its graduations do
/// (`rulesrun::GraduationBudget`): at most `MAX_GRADUATIONS_PER_PASS` queued,
/// at most `MAX_GRADUATION_ATTEMPTS_PER_PASS` tried. A refusal is not a place
/// taken. When either limit is reached the rest of the matches wait for the
/// next pass and the report says `capped`.
#[cfg(test)]
fn apply_matches_with(
    state: &AppState,
    w: &Workflow,
    matches: &[rulesrun::Match],
    links: &std::collections::HashMap<String, crate::linkindex::LinkFacts>,
    report: &mut rulesrun::PassReport,
    queue_graduation: &QueueGraduation<'_>,
) {
    apply_matches_inner(state, w, matches, links, report, queue_graduation, None);
}

/// `apply_matches_with`, and the pass's record of its `for` conditions, which
/// the last look before a delete judges on.
fn apply_matches_inner(
    state: &AppState,
    w: &Workflow,
    matches: &[rulesrun::Match],
    links: &std::collections::HashMap<String, crate::linkindex::LinkFacts>,
    report: &mut rulesrun::PassReport,
    queue_graduation: &QueueGraduation<'_>,
    timed: Option<&rulesrun::TimedPass>,
) {
    let budget = rulesrun::GraduationBudget::default();
    let graduates = w.then.iter().any(rules::Action::is_graduate);
    // The pause hook takes the same route a human click does, so a workflow
    // cannot pause more or less thoroughly than a person can -- except that
    // it leaves a check running: the user asked for that one, the rule did
    // not ask to call it off.
    let hook = |engine: &str, hash: &str, paused: bool| {
        crate::api::apply_automatic_pause_to_engine(state, engine, hash, paused);
    };
    // What the delete kept on disk, said in the activity of the torrent.
    let note = std::cell::RefCell::new(String::new());
    // Same reasoning for delete, and it matters more: this is the path that
    // folds a removed torrent's lifetime bytes into the durable counters.
    let delete_hook = |engine: &str, hash: &str, with_files: bool| {
        let o = crate::api::remove_one_torrent_outcome(
            state,
            hash,
            &[engine.to_string()],
            engine,
            with_files,
        )?;
        if o.kept_outside > 0 {
            *note.borrow_mut() = format!("{} ({})", crate::api::KEPT_OUTSIDE_ROOTS, o.kept_outside);
        }
        Ok(())
    };
    // Moves and tracker edits too: the job "Set location..." queues, the edit
    // the tracker editor makes.
    let move_hook = |engine: &str, hash: &str, to: &str, allow: bool| {
        crate::api::queue_location_move(state, engine, hash, to, allow)
    };
    // A label is only what it says when the engine holds torrents of that mode.
    let category_hook =
        |engine: &str, category: &str| crate::api::check_category_label(state, engine, category);
    let graduate_hook = |engine: &str, hash: &str, category: &str, to: &str, allow: bool| {
        let queued = queue_graduation(engine, hash, category, to, allow);
        budget.record(queued.is_ok());
        queued
    };
    let trackers_hook =
        |_engine: &str, hash: &str, urls: &[String]| crate::api::add_trackers_to(state, hash, urls);

    for m in matches {
        if graduates && budget.exhausted() {
            report.capped = true;
            break;
        }
        let action_name = m
            .actions
            .iter()
            .map(|a| match a {
                rules::Action::Pause => "pause",
                rules::Action::Resume => "resume",
                rules::Action::SetCategory { .. } => "category",
                rules::Action::AddTags { .. } => "add_tags",
                rules::Action::RemoveTags { .. } => "remove_tags",
                rules::Action::Delete { .. } => "delete",
                rules::Action::Webhook { .. } => "webhook",
                rules::Action::SetLocation { .. } => "set_location",
                rules::Action::Graduate { .. } => "graduate",
                rules::Action::AddTrackers { .. } => "add_trackers",
            })
            .collect::<Vec<_>>()
            .join("+");

        // The last look: a delete is acted on only if the torrent still
        // matches on facts read now, not on those of the scan.
        if m.actions.iter().any(rules::Action::is_delete) {
            let why = match still_deletes(state, w, m, timed) {
                Some(true) => None,
                Some(false) => {
                    report.stale += 1;
                    Some("no longer matches the rule: its facts changed since the decision")
                }
                None => Some("not deleted: its facts cannot be read now"),
            };
            if let Some(why) = why {
                report.skipped += 1;
                let store = state.store.lock().unwrap();
                rulesrun::log(&store, w, m, &action_name, "skipped", why);
                continue;
            }
        }

        match rulesrun::apply(
            &state.engines,
            &state.store,
            w,
            m,
            &hook,
            &delete_hook,
            &move_hook,
            &graduate_hook,
            &category_hook,
            &trackers_hook,
            links.get(&m.info_hash),
        ) {
            Ok(()) => {
                report.applied += 1;
                let detail = note.take();
                let store = state.store.lock().unwrap();
                rulesrun::log(&store, w, m, &action_name, "applied", &detail);
            }
            Err(e) => {
                report.failed += 1;
                note.take();
                let store = state.store.lock().unwrap();
                rulesrun::log(&store, w, m, &action_name, "failed", &e);
            }
        }
    }
}

/// Where the link index stands: how much of the catalogue it has measured,
/// how old the oldest measurement is, and how many torrents it found with
/// their files gone.
///
/// ⭐ From the scanner's own counters (`linkscan::PROGRESS`), not from a count
/// of the table: they are kept by deltas as rows are written and dropped, and
/// set to a recount at the end of each walk cycle. This route used to run one
/// SQL aggregate over every row of the index per request, under the read
/// connection, from a page the browser polls.
pub async fn links_status(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    if !crate::api::authorised(&state, &headers, &query) {
        return refuse();
    }
    use std::sync::atomic::Ordering::Relaxed;
    let p = &crate::linkscan::PROGRESS;
    let counts = p.counts.get();
    Json(serde_json::json!({
        "catalogue": p.catalogue.load(Relaxed),
        "measured": counts.measured,
        "files": counts.files,
        "data_missing": counts.data_missing,
        "partly_missing": counts.partly_missing,
        "oldest_measurement": counts.oldest,
        "counted_at": p.counted_at.load(Relaxed),
        "refresh_secs": crate::linkscan::REFRESH_SECS,
        // The walk's current cycle: `done` torrents of `total` are behind the
        // cursor. It never stops, it starts over.
        "sweep": {
            "total": p.walk_total.load(Relaxed),
            "done": p.walk_done.load(Relaxed),
            "started": p.walk_started.load(Relaxed),
            "last_batch_at": p.last_batch_at.load(Relaxed),
            "files_per_sec": p.files_per_sec.load(Relaxed),
            "cycles": p.cycles.load(Relaxed),
            "last_cycle_secs": p.last_cycle_secs.load(Relaxed),
        },
        "queued": p.queued.load(Relaxed),
        "orphans": {
            "cycles": p.orphan_cycles.load(Relaxed),
            "dropped": p.orphans_dropped.load(Relaxed),
        },
    }))
    .into_response()
}

pub async fn activity(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    if !crate::api::authorised(&state, &headers, &query) {
        return refuse();
    }
    let rows = {
        let store = state.store.lock().unwrap();
        store.workflow_activity(500).unwrap_or_default()
    };
    let out: Vec<serde_json::Value> = rows
        .iter()
        .map(|e| {
            serde_json::json!({
                "at": e.at,
                "workflow_name": e.workflow_name,
                "info_hash": e.info_hash,
                "torrent_name": e.torrent_name,
                "action": e.action,
                "outcome": e.outcome,
                "detail": e.detail,
            })
        })
        .collect();
    Json(serde_json::json!({"activity": out})).into_response()
}

/// The timer. One tick a minute; each workflow fires on its own interval.
///
/// A minute rather than qui's twenty seconds: the floor for a rule is sixty
/// seconds anyway, so a faster tick would only wake up to decide it has
/// nothing to do -- on a catalogue where deciding means a store scan.
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        // Long enough for the catalogue to be loaded. Firing a workflow against
        // a half-loaded engine would let a "no seeders" rule match everything.
        if !crate::shutdown::sleep(std::time::Duration::from_secs(120)).await {
            return;
        }
        loop {
            if !crate::shutdown::sleep(std::time::Duration::from_secs(60)).await {
                return;
            }
            tick(&state, crate::store::now_secs()).await;
        }
    });
}

/// One tick of the timer: the waiting events, then the scheduled workflows
/// that are due. Apart from the loop so a test can run exactly what a tick
/// runs, at the time it chooses.
async fn tick(state: &AppState, now: i64) {
    let due: Vec<crate::store::StoredWorkflow> = {
        let store = state.store.lock().unwrap();
        let _ = store.prune_workflow_activity(now - 7 * 86400);
        store
            .workflows()
            .unwrap_or_default()
            .into_iter()
            .filter(|w| rulesrun::is_due(w, now))
            .collect()
    };
    // Whatever the completion listener could not finish: events
    // written before a restart, or left waiting for their engine.
    {
        let st = state.clone();
        let _ = tokio::task::spawn_blocking(move || run_events_at(&st, now)).await;
    }
    for stored in due {
        let Ok(w) = serde_json::from_str::<Workflow>(&stored.body) else {
            tracing::warn!(workflow = %stored.name, "workflow body will not parse, skipped");
            continue;
        };
        // An event workflow is due whenever its event happens, never
        // on the clock.
        if w.trigger != rules::Trigger::Schedule {
            continue;
        }
        // Claimed BEFORE it runs. Marked only at the end, a pass that
        // takes longer than the tick -- or never reaches the end --
        // stays due, and the timer starts it again every minute on top
        // of the one still running.
        if let Ok(store) = state.store.lock() {
            let _ = store.mark_workflow_run(&w.id, now);
        }
        let st = state.clone();
        let name = w.name.clone();
        let Ok(report) = tokio::task::spawn_blocking(move || run_one(&st, &w, false)).await else {
            tracing::warn!(workflow = %name, "workflow pass panicked");
            continue;
        };
        // Silence when nothing happened: a scheduled rule that matches
        // nothing is the normal case and must not fill the log.
        if report.get("applied").and_then(|v| v.as_u64()).unwrap_or(0) > 0
            || report.get("failed").and_then(|v| v.as_u64()).unwrap_or(0) > 0
        {
            tracing::info!(workflow = %name, report = %report, "workflow ran");
        }
    }
}

/// How long an event waits for its torrent to show up in its engine.
///
/// It is normally there already -- the engine is what raised the event. The
/// wait is for a restart, where the rows are read back before the catalogue
/// is loaded. An hour is far past any load, and short enough that a torrent
/// removed in the meantime does not keep a row alive.
const EVENT_PATIENCE_SECS: i64 = 3600;

/// How long an event waits for a webhook receiver or a tracker list that has
/// just failed (`rulesrun::must_wait`). An event is run once: without the wait,
/// every torrent of that minute would lose its notification, and the actions
/// after it, to a receiver that was only restarting. Bounded, because the
/// event's other workflows wait with it.
const EVENT_RECEIVER_PATIENCE_SECS: i64 = 600;

/// One at a time. The listener and the timer both drain the queue, and two
/// drains reading the same rows would run the same completion twice.
static EVENT_DRAIN: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Listen for finished downloads, write each down, then run the event
/// workflows on it.
///
/// Written to the store FIRST: once the row exists, a crash, a restart or a
/// failed pass loses nothing -- the timer picks it back up within a minute.
pub fn spawn_events(
    state: AppState,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<(String, [u8; 20])>,
) {
    // Adds are written to the store by the add itself (`record_added`); this
    // only has to be told there is something to drain. A `Notify` keeps one
    // permit, so a thousand adds in a burst wake it once or twice, not a
    // thousand times.
    let woken = state.clone();
    tokio::spawn(async move {
        loop {
            // The events are rows in the store: one not run now is run at the
            // next start.
            tokio::select! {
                _ = EVENT_WAKE.notified() => {}
                _ = typhon_engine::stop::global().wait() => return,
            }
            let st = woken.clone();
            let _ = tokio::task::spawn_blocking(move || run_events(&st)).await;
        }
    });
    tokio::spawn(async move {
        while let Some(first) = rx.recv().await {
            // A race finishing a burst of torrents is one store write, not
            // one per torrent.
            let mut batch = vec![first];
            while let Ok(more) = rx.try_recv() {
                batch.push(more);
            }
            let st = state.clone();
            let _ = tokio::task::spawn_blocking(move || record_completions(&st, &batch)).await;
        }
    });
}

static EVENT_WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Note a torrent just added, for the "on add" workflows. Returns whether
/// there is anything to run; nothing is written when no enabled workflow
/// listens, so a node without one pays a single small query per add.
///
/// Written to the store first, like a completion, and for the same reason: a
/// restart between the add and the run loses nothing.
pub fn record_added(state: &AppState, session: &str, info_hash: &str) {
    let Ok(store) = state.store.lock() else {
        return;
    };
    let listening = store.workflows().unwrap_or_default().iter().any(|s| {
        s.enabled
            && serde_json::from_str::<Workflow>(&s.body)
                .is_ok_and(|w| w.trigger == rules::Trigger::Added)
    });
    if !listening {
        return;
    }
    if let Err(e) = store.push_workflow_event("added", session, info_hash) {
        tracing::warn!(error = %e, info_hash = %info_hash, "add could not be recorded for workflows");
        return;
    }
    drop(store);
    EVENT_WAKE.notify_one();
}

/// Write finished downloads down, then run the event workflows on them.
pub fn record_completions(state: &AppState, batch: &[(String, [u8; 20])]) {
    {
        let Ok(store) = state.store.lock() else {
            return;
        };
        for (session, ih) in batch {
            let hash: String = typhon_engine::torrent::hex_encode_bytes(&ih[..]);
            if let Err(e) = store.push_workflow_event("completed", session, &hash) {
                tracing::warn!(error = %e, info_hash = %hash, "completion could not be recorded for workflows");
            }
        }
    }
    run_events(state);
}

/// Run the event workflows on every waiting event. Returns how many events
/// were dealt with (and removed).
pub fn run_events(state: &AppState) -> usize {
    run_events_at(state, crate::store::now_secs())
}

/// `run_events` as of `now`, which decides how long an event has waited.
fn run_events_at(state: &AppState, now: i64) -> usize {
    let _one = EVENT_DRAIN.lock().unwrap_or_else(|p| p.into_inner());
    let (events, workflows) = {
        let Ok(store) = state.store.lock() else {
            return 0;
        };
        let events = store.workflow_events(1000).unwrap_or_default();
        if events.is_empty() {
            return 0;
        }
        let workflows: Vec<Workflow> = store
            .workflows()
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.enabled)
            .filter_map(|s| serde_json::from_str::<Workflow>(&s.body).ok())
            .filter(|w| w.trigger.is_event())
            .collect();
        (events, workflows)
    };
    let mut done = 0;
    for ev in events {
        // No workflow to hand it to, or an event nothing here handles: the
        // row is cleared all the same, or it would wait forever.
        let listening: Vec<&Workflow> = workflows
            .iter()
            .filter(|w| w.trigger.event_name() == ev.event)
            .collect();
        let facts = if !listening.is_empty() {
            let Ok(store) = state.store.read() else { break };
            let f = rulesrun::gather_one(&state.engines, &store, &ev.session, &ev.info_hash);
            if f.is_none() && now - ev.at < EVENT_PATIENCE_SECS {
                continue;
            }
            f
        } else {
            None
        };
        if let Some(f) = facts {
            // Everything is decided before anything is done: an event that
            // waits is run again whole.
            let mut decided = Vec::new();
            for w in listening {
                match rulesrun::evaluate(w, std::slice::from_ref(&f)) {
                    Ok((matches, report)) => decided.push((w, matches, report)),
                    Err(e) => {
                        tracing::warn!(workflow = %w.name, error = %e, "event workflow will not compile, skipped")
                    }
                }
            }
            let waits = decided
                .iter()
                .flat_map(|(_, matches, _)| matches)
                .flat_map(|m| &m.actions)
                .any(rulesrun::must_wait);
            if waits && now - ev.at < EVENT_RECEIVER_PATIENCE_SECS {
                continue;
            }
            for (w, matches, mut report) in decided {
                apply_matches(state, w, &matches, &Default::default(), &mut report, None);
            }
        }
        if let Ok(store) = state.store.lock() {
            let _ = store.drop_workflow_event(ev.id);
        }
        done += 1;
    }
    done
}

/// Which delay rules aim at ONE torrent, since when, and when they will act.
///
/// For the "Workflows" tab of a torrent's detail. Every active scheduled
/// workflow that carries a `for` or a `tag_age` is judged against this
/// torrent alone (`rulesrun::timeline_of`, which shares its date arithmetic
/// with the preview); the ones that do not concern it are left out.
///
/// ⚠️ One torrent, never the catalogue: the facts come from the engine's entry
/// and the store's row of this torrent, the record is read through its hash
/// index, the hardlink facts are the ones the scanner already published. Reads
/// only: the record of `for` conditions is not written.
///
/// `?engine=` names the copy to judge when several engines hold the torrent;
/// without it, the first engine that has it.
pub async fn for_torrent(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    if !crate::api::authorised(&state, &headers, &query) {
        return refuse();
    }
    let hash = info_hash.to_ascii_lowercase();
    let engine = crate::api::query_param(&query, "engine").filter(|e| !e.is_empty());
    let answer =
        tokio::task::spawn_blocking(move || timeline_for(&state, &hash, engine.as_deref())).await;
    match answer {
        Ok(Ok(Some(v))) => Json(v).into_response(),
        Ok(Ok(None)) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "unknown torrent"})),
        )
            .into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

/// `for_torrent`, blocking. None: no engine holds this torrent, or not `engine`.
fn timeline_for(
    state: &AppState,
    hash: &str,
    engine: Option<&str>,
) -> Result<Option<serde_json::Value>, String> {
    if crate::store::hex20(hash).is_none() {
        return Ok(None);
    }
    let now = crate::store::now_secs();
    let stored = {
        let store = state.store.read().map_err(|_| "store lock")?;
        store.workflows().unwrap_or_default()
    };
    let candidates: Vec<Workflow> = stored
        .into_iter()
        .filter(|s| s.enabled)
        .filter_map(|s| serde_json::from_str::<Workflow>(&s.body).ok())
        .filter(|w| w.trigger == rules::Trigger::Schedule && rulesrun::has_delay(w))
        .collect();

    let want = candidates
        .iter()
        .map(rulesrun::Want::of)
        .fold(rulesrun::Want::default(), |a, b| rulesrun::Want {
            free_space: a.free_space || b.free_space,
            trackers: a.trackers || b.trackers,
        });
    let found = {
        let store = state.store.read().map_err(|_| "store lock")?;
        let asked = |id: &str| engine.is_none_or(|wanted| wanted == id);
        let engines = state.engines.engines();
        engines.iter().filter(|e| asked(&e.id)).find_map(|e| {
            let f = rulesrun::gather_one_with(&state.engines, &store, &e.id, hash, want)?;
            Some((e.id.clone(), f))
        })
    };
    let Some((engine_id, mut facts)) = found else {
        return Ok(None);
    };
    if candidates.iter().any(|w| rules::needs_link_scan(&w.when)) {
        let store = state.store.read().map_err(|_| "store lock")?;
        rulesrun::link_facts_one(&state.engines, &store, &engine_id, &mut facts);
    }
    let mut record: std::collections::HashMap<String, rules::SinceRows> = Default::default();
    for (wf, key, since) in {
        let store = state.store.read().map_err(|_| "store lock")?;
        store.rule_since_of(hash).unwrap_or_default()
    } {
        record
            .entry(wf)
            .or_default()
            .entry(key)
            .or_default()
            .insert(hash.to_string(), since);
    }

    let mut out = Vec::new();
    for w in &candidates {
        // The ages of the tags this rule names, for this torrent only.
        let mut f = facts.clone();
        rulesrun::fill_tag_ages(&state.store, &w.when, std::slice::from_mut(&mut f), now)?;
        let rows = record.remove(&w.id).unwrap_or_default();
        if let Some(t) = rulesrun::timeline_of(w, &f, rows, now)? {
            out.push(t);
        }
    }
    Ok(Some(serde_json::json!({
        "computed_at": now,
        "workflows": out,
    })))
}

/// Mount the workflow routes.
pub fn routes() -> axum::Router<AppState> {
    use axum::routing::{delete, get, post};
    axum::Router::new()
        .route("/api/workflows", get(list).post(save))
        .route("/api/workflows/fields", get(fields))
        .route("/api/workflows/preview", post(preview))
        .route("/api/workflows/activity", get(activity))
        .route("/api/workflows/links", get(links_status))
        .route("/api/workflows/for/:info_hash", get(for_torrent))
        .route("/api/workflows/:id/run", post(run_now))
        .route("/api/workflows/:id", delete(remove))
}

/// Kept so the module owns its Arc import even when the runner changes shape.
// No caller today. Kept, not deleted: clearing lints is not the moment to drop code.
#[allow(dead_code)]
pub type Shared = Arc<crate::store::StoreLock>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::testing::{body_json, keyed, state_from, TestState};

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn st(tag: &str) -> TestState {
        state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"))
    }

    fn wf_json(name: &str) -> String {
        serde_json::json!({
            "id": "",
            "name": name,
            "enabled": true,
            "interval_secs": 3600,
            "cap": 10,
            "when": {"kind": "all", "of": [
                {"kind": "cond", "field": "ratio", "op": "gt", "value": "2"}
            ]},
            "then": [{"type": "pause"}]
        })
        .to_string()
    }

    /// Every route here rides the same gate as the rest of `/api`. A workflow
    /// can stop and delete torrents, so an unauthenticated caller reaching it
    /// is worse than a read leak.
    #[tokio::test]
    async fn the_routes_refuse_a_caller_with_no_key() {
        let s = st("rules-refuse");
        for resp in [
            list(State(s.state.clone()), RawQuery(None), HeaderMap::new()).await,
            fields(State(s.state.clone()), RawQuery(None), HeaderMap::new()).await,
        ] {
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        }
    }

    #[tokio::test]
    async fn a_fresh_install_lists_no_workflows() {
        let s = st("rules-empty");
        let resp = list(State(s.state.clone()), RawQuery(None), keyed(KEY)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(body.as_array().map(|a| a.len()), Some(0));
    }

    /// The editor's dropdowns are built from `rules::FIELDS`, the same
    /// constant the compiler validates against: a field cannot be offered in
    /// the editor and rejected on save.
    #[tokio::test]
    async fn every_offered_field_is_a_field_the_engine_knows() {
        let s = st("rules-fields");
        let resp = fields(State(s.state.clone()), RawQuery(None), keyed(KEY)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        let offered = body["fields"].as_array().expect("a fields array");
        assert_eq!(
            offered.len(),
            rules::FIELDS.len(),
            "the catalogue is served whole"
        );

        let known: Vec<&str> = rules::FIELDS.iter().map(|(n, _)| *n).collect();
        for f in offered {
            let name = f["name"].as_str().expect("a field has a name");
            assert!(
                known.contains(&name),
                "{name} is offered but unknown to the engine"
            );
            assert!(
                !f["label"].as_str().unwrap_or_default().is_empty(),
                "{name} has a label"
            );
            assert!(
                !f["operators"].as_array().expect("operators").is_empty(),
                "{name} offers at least one operator"
            );
            assert_eq!(
                f["operators"].as_array().unwrap().len(),
                f["operators_labelled"]
                    .as_array()
                    .expect("labelled operators")
                    .len(),
                "{name}: every operator has a label"
            );
        }
    }

    /// The editor groups its field list: every field says what group it is in,
    /// and none falls into "Other" (where a field lands when it was added
    /// without one). Dropping a name from `field_group` turns this red.
    #[tokio::test]
    async fn every_field_belongs_to_a_named_group() {
        for (name, _) in rules::FIELDS {
            assert_ne!(field_group(name), "Other", "{name} has no group");
            assert!(
                FIELD_GROUPS.contains(&field_group(name)),
                "{name}: group not in the ordered list"
            );
        }
        assert_eq!(field_group("no_such_field_yet"), "Other");

        let s = st("rules-field-groups");
        let resp = fields(State(s.state.clone()), RawQuery(None), keyed(KEY)).await;
        let body = body_json(resp).await;
        let groups: Vec<&str> = body["groups"]
            .as_array()
            .expect("a groups array")
            .iter()
            .map(|g| g.as_str().unwrap())
            .collect();
        assert_eq!(groups.first(), Some(&"Torrent"));
        assert_eq!(groups.last(), Some(&"Other"));
        for f in body["fields"].as_array().unwrap() {
            let g = f["group"].as_str().expect("a field carries its group");
            assert!(groups.contains(&g), "{g} is not in the served groups");
        }
    }

    /// `tracker_error_class` is picked from its classes, not typed: a rule
    /// that says `eq Dead` or `eq unregistered` matches nothing and looks
    /// right while it does. It reads as words, in the Tracker group.
    #[tokio::test]
    async fn tracker_error_class_offers_its_classes() {
        let s = st("rules-tracker-error-class");
        let resp = fields(State(s.state.clone()), RawQuery(None), keyed(KEY)).await;
        let body = body_json(resp).await;
        let f = body["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == "tracker_error_class")
            .expect("the field is served");
        assert_eq!(
            f["choices"],
            serde_json::json!(rules::TRACKER_ERROR_CLASSES)
        );
        assert_eq!(f["group"], "Tracker");
        assert_ne!(f["label"], "tracker_error_class", "a label of its own");
        assert!(
            f["hint"].as_str().unwrap().contains("every tracker"),
            "the hint says when it is dead: {}",
            f["hint"]
        );
    }

    /// A field with no label of its own still reads as the engine spells it,
    /// rather than coming back blank.
    #[test]
    fn an_unlabelled_field_falls_back_to_its_own_name() {
        assert_eq!(field_label("no_such_field_yet"), "no_such_field_yet");
        assert_eq!(field_label("tracker_host"), "tracker");
        assert_eq!(field_label("completed_age"), "time since completed");
    }

    /// ⭐ "greater than" is right for a ratio and WRONG for an age:
    /// `added_age > 2d` means added MORE than two days ago. Reading it as
    /// "greater" is how a rule gets written backwards.
    #[test]
    fn a_duration_comparison_reads_as_age_not_as_magnitude() {
        assert_eq!(op_label("gt", rules::Kind::Duration), "is older than");
        assert_eq!(op_label("lt", rules::Kind::Duration), "is newer than");
        assert_eq!(op_label("gt", rules::Kind::Number), "is more than");
        assert_eq!(op_label("lt", rules::Kind::Number), "is less than");
    }

    #[test]
    fn an_unknown_operator_reads_as_itself() {
        assert_eq!(op_label("no_such_op", rules::Kind::Text), "no_such_op");
    }

    #[test]
    fn a_workflow_needs_a_name() {
        let body = serde_json::json!({
            "id": "", "name": "   ",
            "when": {"kind": "all", "of": []},
            "then": []
        })
        .to_string();
        let err = parse(&body).expect_err("a nameless workflow is refused");
        assert!(err.contains("name"), "the reason names the problem: {err}");
    }

    #[test]
    fn a_workflow_with_no_id_is_given_one() {
        let w = parse(&wf_json("ratio reached")).expect("a valid workflow");
        assert!(!w.id.trim().is_empty(), "an id was generated");
        assert!(w.id.starts_with("wf"));
    }

    /// Two workflows created back to back are two workflows. With a
    /// seconds-based id the second replaced the first on save.
    #[test]
    fn two_workflows_created_in_the_same_second_get_different_ids() {
        let a = parse(&wf_json("one")).unwrap();
        let b = parse(&wf_json("two")).unwrap();
        assert_ne!(a.id, b.id);
    }

    /// An interval below the floor would have the runner scan the whole
    /// library far more often than the work it does could ever justify.
    #[test]
    fn an_interval_below_the_floor_is_raised_to_it() {
        let mut v: serde_json::Value = serde_json::from_str(&wf_json("too eager")).unwrap();
        v["interval_secs"] = serde_json::json!(1);
        let w = parse(&v.to_string()).expect("a valid workflow");
        assert_eq!(w.interval_secs, rules::MIN_INTERVAL_SECS);
    }

    /// A cap of zero is not "act on nothing"; it is the unset value, and the
    /// default is what bounds a first run from touching the whole library.
    #[test]
    fn a_cap_of_zero_takes_the_default_rather_than_acting_on_nothing() {
        let mut v: serde_json::Value = serde_json::from_str(&wf_json("uncapped")).unwrap();
        v["cap"] = serde_json::json!(0);
        let w = parse(&v.to_string()).expect("a valid workflow");
        assert_eq!(w.cap, rules::DEFAULT_CAP);
        assert!(w.cap > 0);
    }

    /// The cap has a ceiling: a larger one is lowered to it.
    #[test]
    fn a_cap_past_the_ceiling_is_lowered_to_it() {
        let mut v: serde_json::Value = serde_json::from_str(&wf_json("huge")).unwrap();
        v["cap"] = serde_json::json!(1_000_000_000u64);
        let w = parse(&v.to_string()).expect("a valid workflow");
        assert_eq!(w.cap, rules::MAX_CAP);
    }

    /// ⭐ Compiled BEFORE it is stored. A rule that cannot compile would fail
    /// silently every interval forever, and the operator would find out by
    /// noticing that nothing happened.
    #[test]
    fn a_rule_that_cannot_compile_is_refused_at_save_time() {
        let mut v: serde_json::Value = serde_json::from_str(&wf_json("bad field")).unwrap();
        v["when"] = serde_json::json!({"kind": "all", "of": [
            {"kind": "cond", "field": "no_such_field", "op": "eq", "value": "x"}
        ]});
        assert!(
            parse(&v.to_string()).is_err(),
            "an unknown field is refused"
        );

        let mut v2: serde_json::Value = serde_json::from_str(&wf_json("bad regex")).unwrap();
        v2["when"] = serde_json::json!({"kind": "all", "of": [
            {"kind": "cond", "field": "name", "op": "matches", "value": "([unclosed"}
        ]});
        assert!(
            parse(&v2.to_string()).is_err(),
            "an uncompilable regex is refused"
        );
    }

    #[test]
    fn a_body_that_is_not_json_is_refused_without_panicking() {
        assert!(parse("not json").is_err());
        assert!(parse("").is_err());
    }

    /// A workflow that round-trips through the store comes back with the same
    /// clauses: `to_json` re-splits the stored body, and losing `when`/`then`
    /// there would leave the editor showing an empty rule that still runs.
    #[tokio::test]
    async fn a_saved_workflow_comes_back_with_its_clauses() {
        let s = st("rules-roundtrip");
        let resp = save(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            wf_json("ratio reached"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "the save was accepted");

        let listed =
            body_json(list(State(s.state.clone()), RawQuery(None), keyed(KEY)).await).await;
        let rows = listed.as_array().expect("an array");
        assert_eq!(rows.len(), 1, "exactly the workflow that was saved");
        assert_eq!(rows[0]["name"], serde_json::json!("ratio reached"));
        assert!(
            !rows[0]["when"].is_null(),
            "the when clause survived the round trip"
        );
        assert!(
            !rows[0]["then"].is_null(),
            "the then clause survived the round trip"
        );
        assert_eq!(rows[0]["enabled"], serde_json::json!(true));
    }

    #[tokio::test]
    async fn saving_an_invalid_workflow_is_a_bad_request_not_a_panic() {
        let s = st("rules-badsave");
        let resp = save(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            "{".into(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }
}

#[cfg(test)]
mod handler_tests {
    use super::*;
    use crate::api::testing::{body_json, keyed, state_from, TestState};

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn st(tag: &str) -> TestState {
        state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"))
    }

    fn wf(name: &str) -> String {
        serde_json::json!({
            "id": "", "name": name, "enabled": true, "interval_secs": 3600, "cap": 10,
            "when": {"kind": "all", "of": [
                {"kind": "cond", "field": "ratio", "op": "gt", "value": "2"}
            ]},
            "then": [{"type": "pause"}]
        })
        .to_string()
    }

    /// Every route here can stop and delete torrents. None of them may answer
    /// an unauthenticated caller.
    #[tokio::test]
    async fn every_workflow_route_refuses_a_caller_with_no_key() {
        let s = st("rules2-auth");
        let no_key = HeaderMap::new();
        assert_eq!(
            remove(
                State(s.state.clone()),
                Path("wf1".into()),
                RawQuery(None),
                no_key.clone()
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            run_now(
                State(s.state.clone()),
                Path("wf1".into()),
                RawQuery(None),
                no_key.clone()
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            preview(
                State(s.state.clone()),
                RawQuery(None),
                no_key.clone(),
                wf("x")
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            activity(State(s.state.clone()), RawQuery(None), no_key)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    /// ⭐⭐ A preview must not DO anything. It is the one way to find out what
    /// a rule would touch before trusting it, and a preview with side effects
    /// is worse than no preview at all.
    #[tokio::test]
    async fn a_preview_reports_without_storing_the_workflow() {
        let s = st("rules2-preview");
        let resp = preview(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            wf("dry run"),
        )
        .await;
        assert!(resp.status().is_success(), "got {:?}", resp.status());
        let _ = body_json(resp).await;

        let listed =
            body_json(list(State(s.state.clone()), RawQuery(None), keyed(KEY)).await).await;
        assert_eq!(
            listed.as_array().map(|a| a.len()),
            Some(0),
            "a preview stores nothing: {listed}"
        );
    }

    /// A preview of a rule that cannot compile is a 400, not a stored rule
    /// and not a panic.
    #[tokio::test]
    async fn a_preview_of_an_uncompilable_rule_is_refused() {
        let s = st("rules2-badpreview");
        let mut v: serde_json::Value = serde_json::from_str(&wf("bad")).unwrap();
        v["when"] = serde_json::json!({"kind": "all", "of": [
            {"kind": "cond", "field": "no_such_field", "op": "eq", "value": "x"}
        ]});
        let resp = preview(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            v.to_string(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    /// Running a workflow that does not exist is a refusal, never a silent
    /// "ok" for a pass that never happened.
    #[tokio::test]
    async fn running_a_workflow_that_does_not_exist_is_refused() {
        let s = st("rules2-runmissing");
        let resp = run_now(
            State(s.state.clone()),
            Path("no-such-workflow".into()),
            RawQuery(None),
            keyed(KEY),
        )
        .await;
        assert!(
            !resp.status().is_success(),
            "a workflow that is not here cannot have run: {:?}",
            resp.status()
        );
    }

    /// Deleting one that does not exist says so rather than reporting success.
    #[tokio::test]
    async fn deleting_a_workflow_that_does_not_exist_is_reported() {
        let s = st("rules2-delmissing");
        let resp = remove(
            State(s.state.clone()),
            Path("no-such-workflow".into()),
            RawQuery(None),
            keyed(KEY),
        )
        .await;
        assert!(!resp.status().is_success(), "got {:?}", resp.status());
    }

    /// The full life of a rule: saved, listed, run on an empty library, and
    /// removed.
    #[tokio::test]
    async fn a_workflow_can_be_saved_run_and_removed() {
        let s = st("rules2-life");
        let saved = save(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            wf("ratio"),
        )
        .await;
        assert!(saved.status().is_success());
        let body = body_json(saved).await;
        let id = body["id"]
            .as_str()
            .expect("the saved workflow has an id")
            .to_string();

        let ran = run_now(
            State(s.state.clone()),
            Path(id.clone()),
            RawQuery(None),
            keyed(KEY),
        )
        .await;
        assert!(
            ran.status().is_success(),
            "a pass on an empty library still runs: {:?}",
            ran.status()
        );

        let gone = remove(State(s.state.clone()), Path(id), RawQuery(None), keyed(KEY)).await;
        assert!(gone.status().is_success());

        let listed =
            body_json(list(State(s.state.clone()), RawQuery(None), keyed(KEY)).await).await;
        assert_eq!(listed.as_array().map(|a| a.len()), Some(0));
    }

    /// The activity trail answers on a fresh install -- empty, not absent.
    #[tokio::test]
    async fn the_activity_trail_is_empty_on_a_fresh_install() {
        let s = st("rules2-activity");
        let body =
            body_json(activity(State(s.state.clone()), RawQuery(None), keyed(KEY)).await).await;
        let empty = body.as_array().map(|a| a.is_empty()).unwrap_or(false)
            || body
                .get("activity")
                .and_then(|a| a.as_array())
                .map(|a| a.is_empty())
                .unwrap_or(false);
        assert!(empty, "got {body}");
    }

    /// ⭐ A new workflow is OFF. It is the only default that cannot cause
    /// damage while its author is still typing.
    #[test]
    fn a_workflow_with_no_enabled_flag_is_off() {
        let body = serde_json::json!({
            "id": "", "name": "half typed",
            "when": {"kind": "all", "of": [
                {"kind": "cond", "field": "ratio", "op": "gt", "value": "2"}
            ]},
            "then": [{"type": "pause"}]
        })
        .to_string();
        let w = parse(&body).expect("a complete workflow is valid");
        assert!(!w.enabled, "a rule nobody switched on must not run");
    }

    /// ⭐⭐ A workflow with NO condition is refused: an empty `when` matches
    /// every torrent in the library. Paired with a `delete` action that is the
    /// whole seedbox, from a rule its author had not finished typing.
    #[test]
    fn a_workflow_with_no_condition_is_refused() {
        let body = serde_json::json!({
            "id": "", "name": "matches everything",
            "when": {"kind": "all", "of": []},
            "then": [{"type": "pause"}]
        })
        .to_string();
        let err = parse(&body).expect_err("an unconditioned workflow is refused");
        assert!(
            err.contains("condition"),
            "the reason names the problem: {err}"
        );
    }

    /// ⭐ A workflow with no action at all is refused rather than stored: it
    /// would run on its interval forever and do nothing, and the operator
    /// would find out by noticing that nothing happened.
    #[test]
    fn a_workflow_with_no_action_is_refused() {
        let body = serde_json::json!({
            "id": "", "name": "does nothing",
            "when": {"kind": "all", "of": []},
            "then": []
        })
        .to_string();
        let err = parse(&body).expect_err("an actionless workflow is refused");
        assert!(
            err.contains("action"),
            "the reason names the problem: {err}"
        );
    }
}

#[cfg(test)]
mod event_tests {
    use super::*;
    use crate::api::testing::{body_json, keyed, state_from, TestState};

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn st(tag: &str) -> TestState {
        state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"))
    }

    fn torrent_bytes(name: &str) -> Vec<u8> {
        let mut info = Vec::new();
        info.extend_from_slice(format!("d6:lengthi16384e4:name{}:{name}", name.len()).as_bytes());
        info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
        let mut piece = [0xCDu8; 20];
        piece[0] = name.as_bytes()[0];
        piece[1] = name.len() as u8;
        info.extend_from_slice(&piece);
        info.push(b'e');
        let mut out = Vec::new();
        out.extend_from_slice(b"d4:info");
        out.extend_from_slice(&info);
        out.push(b'e');
        out
    }

    /// A download under way: added, not seeded, nothing on disk.
    fn add(s: &TestState, name: &str) -> String {
        crate::api::add_torrent_bytes(
            &s.state,
            &torrent_bytes(name),
            "",
            "/tmp",
            "",
            true,
            false,
            "hoard",
        )
        .unwrap_or_else(|e| panic!("add {name}: {e}"))
        .0
    }

    async fn save_wf(s: &TestState, trigger: &str, tag: &str) -> String {
        // A timer with no condition is refused (the whole catalogue); one that
        // would match anything still has to say so.
        let when = if trigger != "schedule" {
            serde_json::json!({"kind": "all", "of": []})
        } else {
            serde_json::json!({"kind": "all", "of": [{"kind": "cond", "field": "ratio", "op": "ge", "value": "0"}]})
        };
        let body = serde_json::json!({
            "id": "", "name": format!("{trigger} {tag}"), "enabled": true, "trigger": trigger,
            "when": when,
            "then": [{"type": "add_tags", "tags": [tag]}],
        });
        let r = save(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            body.to_string(),
        )
        .await;
        let status = r.status();
        let v = body_json(r).await;
        assert!(status.is_success(), "saved: {v}");
        v["id"].as_str().unwrap().to_string()
    }

    fn tags(s: &TestState, hash: &str) -> Vec<String> {
        s.state.store.lock().unwrap().tags_of(hash)
    }

    fn waiting(s: &TestState) -> usize {
        s.state
            .store
            .lock()
            .unwrap()
            .workflow_events(100)
            .unwrap()
            .len()
    }

    /// ⭐ "On add": the add itself queues the event, the drain runs the add
    /// workflows on that torrent alone, and neither the completion workflow
    /// nor a torrent added before the workflow existed is touched.
    #[tokio::test]
    async fn an_added_torrent_runs_the_add_workflows_once() {
        let s = st("wf-ev-added");
        let before = add(&s, "before");
        assert_eq!(waiting(&s), 0, "no add workflow yet: nothing is written");
        save_wf(&s, "added", "new").await;
        save_wf(&s, "completed", "done").await;

        let hash = add(&s, "arrival");
        assert_eq!(waiting(&s), 1, "the add is queued before anything runs");
        assert_eq!(run_events(&s.state), 1);
        assert_eq!(
            tags(&s, &hash),
            vec!["new".to_string()],
            "only the add workflow ran"
        );
        assert!(
            tags(&s, &before).is_empty(),
            "added before: not an event, untouched"
        );
        assert_eq!(waiting(&s), 0);
        assert_eq!(run_events(&s.state), 0, "nothing to replay");
    }

    /// A workflow's add_tags dates the tag it sets, and leaves the date of a
    /// tag the torrent already wore.
    #[tokio::test]
    async fn a_workflow_tag_is_dated_when_it_is_set() {
        let s = st("wf-tag-since");
        s.state
            .store
            .lock()
            .unwrap()
            .put_meta("tag_since_migrated_at", "1000")
            .unwrap();
        save_wf(&s, "added", "new").await;
        let hash = add(&s, "arrival");
        assert_eq!(run_events(&s.state), 1);
        let got = s.state.store.lock().unwrap().tag_since(&hash).unwrap();
        assert_eq!(got.keys().collect::<Vec<_>>(), ["new"]);
        assert!(got["new"] > 1000, "set by the workflow just now");
    }

    /// Taking a library over is not a stream of arrivals: the import wizard's
    /// adds fire no "on add" workflow.
    #[tokio::test]
    async fn an_imported_torrent_fires_no_add_workflow() {
        let s = st("wf-ev-import");
        save_wf(&s, "added", "new").await;
        crate::api::place_torrent_bytes(
            &s.state,
            &torrent_bytes("imported"),
            "",
            "/tmp",
            "",
            true,
            false,
            "hoard",
            true,
            false,
            Default::default(),
        )
        .expect("added");
        assert_eq!(waiting(&s), 0);
    }

    /// The preview of an add workflow judges the last day's arrivals, and
    /// running one "now" is refused like any event workflow.
    #[tokio::test]
    async fn an_add_workflow_previews_recent_arrivals_and_cannot_be_run_now() {
        let s = st("wf-ev-added-preview");
        add(&s, "recent");
        let body = serde_json::json!({
            "id": "", "name": "p", "trigger": "added",
            "when": {"kind": "all", "of": []},
            "then": [{"type": "add_tags", "tags": ["x"]}],
        });
        let v = body_json(
            preview(
                State(s.state.clone()),
                RawQuery(None),
                keyed(KEY),
                body.to_string(),
            )
            .await,
        )
        .await;
        assert_eq!(v["trigger"], "added", "got {v}");
        assert_eq!(
            (v["recent"].as_u64(), v["would_apply"].as_u64()),
            (Some(1), Some(1)),
            "got {v}"
        );

        let id = save_wf(&s, "added", "x").await;
        let r = run_now(State(s.state.clone()), Path(id), RawQuery(None), keyed(KEY)).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        assert!(body_json(r).await["error"]
            .as_str()
            .unwrap()
            .contains("torrent is added"));
    }

    /// 30 downloads under way, then the preview of a delete rule on `trigger`
    /// that matches every one of them.
    async fn delete_preview_of_thirty(tag: &str, trigger: &str) -> serde_json::Value {
        let s = st(tag);
        for i in 0..30 {
            add(&s, &format!("download-{i:02}"));
        }
        let body = serde_json::json!({
            "id": "", "name": "p", "trigger": trigger,
            "when": {"kind": "all", "of": []},
            "then": [{"type": "delete", "with_files": false}],
        });
        body_json(
            preview(
                State(s.state.clone()),
                RawQuery(None),
                keyed(KEY),
                body.to_string(),
            )
            .await,
        )
        .await
    }

    /// ⭐ The preview of an event judges each torrent alone, as the event will:
    /// the catalogue-wide breaker of a scheduled pass has no place in it. A
    /// delete "when a download finishes" that takes all 30 downloads under way
    /// would take each of them, one at a time, so that is what it announces.
    #[tokio::test]
    async fn a_completion_delete_preview_has_no_batch_breaker() {
        let v = delete_preview_of_thirty("wf-ev-done-breaker", "completed").await;
        assert_eq!(v["downloading"], 30, "got {v}");
        assert_eq!(v["matched"], 30, "got {v}");
        assert_eq!(v["would_apply"], 30, "got {v}");
        assert_eq!(v["sample"].as_array().unwrap().len(), 30, "got {v}");
    }

    /// The same for "when a torrent is added", on the day's arrivals.
    #[tokio::test]
    async fn an_add_delete_preview_has_no_batch_breaker() {
        let v = delete_preview_of_thirty("wf-ev-added-breaker", "added").await;
        assert_eq!(v["recent"], 30, "got {v}");
        assert_eq!(v["matched"], 30, "got {v}");
        assert_eq!(v["would_apply"], 30, "got {v}");
    }

    fn torrent_bytes_private(name: &str) -> Vec<u8> {
        let mut t = torrent_bytes(name);
        // Inside the info dict, after `pieces` (keys stay sorted).
        let at = t.len() - 2;
        t.splice(at..at, b"7:privatei1e".iter().copied());
        t
    }

    async fn save_wf_then(s: &TestState, trigger: &str, then: serde_json::Value) -> String {
        let body = serde_json::json!({
            "id": "", "name": "wf", "enabled": true, "trigger": trigger,
            "when": {"kind": "all", "of": []}, "then": then,
        });
        let r = save(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            body.to_string(),
        )
        .await;
        let status = r.status();
        let v = body_json(r).await;
        assert!(status.is_success(), "saved: {v}");
        v["id"].as_str().unwrap().to_string()
    }

    fn trackers_of(s: &TestState, hash: &str) -> Vec<String> {
        let ih = crate::store::hex20(hash).unwrap();
        let e = s
            .state
            .engines
            .engines()
            .iter()
            .find(|e| e.id == "hoard")
            .unwrap();
        e.manager
            .get(&ih)
            .unwrap()
            .live_trackers
            .read()
            .iter()
            .flatten()
            .cloned()
            .collect()
    }

    /// "Add trackers" on arrival adds to a public torrent, and NEVER to a
    /// private one, whatever the conditions say.
    #[tokio::test]
    async fn trackers_are_added_on_arrival_but_never_to_a_private_torrent() {
        let s = st("wf-addtrk");
        save_wf_then(
            &s,
            "added",
            serde_json::json!([
                {"type": "add_trackers", "urls": ["udp://open.example:1337/announce"]}
            ]),
        )
        .await;
        let public = add(&s, "public");
        let private = crate::api::add_torrent_bytes(
            &s.state,
            &torrent_bytes_private("private"),
            "",
            "/tmp",
            "",
            true,
            false,
            "hoard",
        )
        .expect("added")
        .0;
        run_events(&s.state);
        assert!(trackers_of(&s, &public).contains(&"udp://open.example:1337/announce".to_string()));
        assert!(
            trackers_of(&s, &private).is_empty(),
            "a private torrent keeps its own trackers only"
        );
    }

    /// A refused URL never reaches a torrent: the workflow does not save.
    #[tokio::test]
    async fn add_trackers_refuses_what_is_not_an_announce_url() {
        let s = st("wf-addtrk-bad");
        for then in [
            serde_json::json!([{"type": "add_trackers", "urls": ["ftp://x/announce"]}]),
            serde_json::json!([{"type": "add_trackers"}]),
            serde_json::json!([{"type": "set_location", "to": "relative/dir"}]),
            serde_json::json!([{"type": "set_location", "to": "/data/../etc"}]),
        ] {
            let body = serde_json::json!({"id": "", "name": "x", "enabled": true, "trigger": "added",
                "when": {"kind": "all", "of": []}, "then": then});
            let r = save(
                State(s.state.clone()),
                RawQuery(None),
                keyed(KEY),
                body.to_string(),
            )
            .await;
            assert_eq!(r.status(), StatusCode::BAD_REQUEST, "accepted {body}");
        }
    }

    /// "Move files to a folder" when a download completes queues the same
    /// data move "Set location..." does, and only once: a torrent already
    /// there is left alone.
    #[tokio::test]
    async fn a_completed_download_is_moved_to_its_folder() {
        let s = st("wf-move");
        let root = std::env::temp_dir().join(format!("wf-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (src, dst) = (root.join("temp"), root.join("final"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("moved"), vec![0u8; 16384]).unwrap();
        let hash = crate::api::add_torrent_bytes(
            &s.state,
            &torrent_bytes("moved"),
            "",
            src.to_str().unwrap(),
            "",
            true,
            true,
            "hoard",
        )
        .expect("added")
        .0;
        save_wf_then(
            &s,
            "completed",
            serde_json::json!([
                {"type": "set_location", "to": dst.to_str().unwrap()}
            ]),
        )
        .await;
        s.state
            .store
            .lock()
            .unwrap()
            .push_workflow_event("completed", "hoard", &hash)
            .unwrap();
        run_events(&s.state);
        let jobs = s.state.store.lock().unwrap().list_jobs(10).unwrap();
        let moves: Vec<_> = jobs.iter().filter(|j| j.info_hash == hash).collect();
        assert_eq!(moves.len(), 1, "one move queued: {jobs:?}");
        assert!(
            moves[0].params.contains("final"),
            "towards the folder asked: {:?}",
            moves[0].params
        );
        let act = s.state.store.lock().unwrap().workflow_activity(10).unwrap();
        assert_eq!(
            (act[0].action.as_str(), act[0].outcome.as_str()),
            ("set_location", "applied"),
            "{act:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A race torrent in the workspace `root`: its file on disk, its row in
    /// the race engine. Returns its hash and the folder it sits in.
    fn race_torrent(
        s: &TestState,
        root: &std::path::Path,
        name: &str,
    ) -> (String, std::path::PathBuf) {
        let src = root.join("race");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join(name), vec![0u8; 16384]).unwrap();
        let hash = crate::api::add_torrent_bytes(
            &s.state,
            &torrent_bytes(name),
            "",
            src.to_str().unwrap(),
            "",
            true,
            true,
            "race",
        )
        .expect("added")
        .0;
        (hash, src)
    }

    fn put_categories(s: &TestState, doc: serde_json::Value) {
        s.state
            .store
            .lock()
            .unwrap()
            .put_meta("categories", &doc.to_string())
            .unwrap();
    }

    /// Fire the completion workflows on `hash`, held by `engine`.
    fn complete(s: &TestState, engine: &str, hash: &str) {
        s.state
            .store
            .lock()
            .unwrap()
            .push_workflow_event("completed", engine, hash)
            .unwrap();
        run_events(&s.state);
    }

    /// ⭐ "Graduate" moves a race torrent's data to the hoard engine, into the
    /// category named, by the job the graduate route queues -- not by a label,
    /// and not inline: the file is where it was when the pass ends.
    #[tokio::test]
    async fn a_graduate_action_queues_the_graduation_into_the_hoard_category() {
        let s = st("wf-graduate");
        let root = std::env::temp_dir().join(format!("wf-grad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (hash, src) = race_torrent(&s, &root, "gradwf");
        let pool = root.join("pool");
        put_categories(
            &s,
            serde_json::json!({"films": {"save_path": pool.to_str().unwrap(), "mode": "hoard"}}),
        );
        save_wf_then(
            &s,
            "completed",
            serde_json::json!([{"type": "graduate", "to": "films"}]),
        )
        .await;
        complete(&s, "race", &hash);

        let jobs = s.state.store.lock().unwrap().list_jobs(10).unwrap();
        assert_eq!(jobs.len(), 1, "one graduation queued: {jobs:?}");
        assert_eq!(jobs[0].kind, "graduate");
        assert_eq!(jobs[0].info_hash, hash);
        let p: serde_json::Value = serde_json::from_str(&jobs[0].params).unwrap();
        assert_eq!(p["from_engine"], "race");
        assert_eq!(p["to_engine"], "hoard");
        assert_eq!(p["to_category"], "films");
        assert_eq!(p["allow_breaking_hardlinks"], false);
        assert!(
            p["save_path"]
                .as_str()
                .unwrap()
                .starts_with(pool.to_str().unwrap()),
            "towards the category's folder: {p}"
        );
        assert!(
            src.join("gradwf").exists(),
            "the data moves in the job, not in the pass"
        );
        let act = s.state.store.lock().unwrap().workflow_activity(10).unwrap();
        assert_eq!(
            (act[0].action.as_str(), act[0].outcome.as_str()),
            ("graduate", "applied"),
            "{act:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// With no engine named, a graduation moves a torrent to the engine of the
    /// OTHER mode. A category of the mode the torrent is already in, or one that does not
    /// exist, is refused for that torrent with the reason, and queues nothing.
    #[tokio::test]
    async fn a_graduate_action_into_the_same_mode_or_no_category_queues_nothing() {
        let s = st("wf-graduate-refused");
        let root = std::env::temp_dir().join(format!("wf-gradref-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        put_categories(
            &s,
            serde_json::json!({"more-race": {"save_path": root.join("r2").to_str().unwrap(), "mode": "race"}}),
        );
        // One torrent each: an event is recorded once per torrent.
        for (n, (target, why)) in [("more-race", "same mode"), ("nowhere", "unknown category")]
            .into_iter()
            .enumerate()
        {
            let (hash, _src) = race_torrent(&s, &root, &format!("gradref{n}"));
            save_wf_then(
                &s,
                "completed",
                serde_json::json!([{"type": "graduate", "to": target}]),
            )
            .await;
            complete(&s, "race", &hash);
            let act = s.state.store.lock().unwrap().workflow_activity(10).unwrap();
            // Two entries may carry the same second: pick this torrent's.
            let mine: Vec<_> = act.iter().filter(|a| a.info_hash == hash).collect();
            assert_eq!(mine.len(), 1, "{act:?}");
            assert_eq!(
                (mine[0].action.as_str(), mine[0].outcome.as_str()),
                ("graduate", "failed"),
                "{act:?}"
            );
            assert!(mine[0].detail.contains(why), "{target}: {}", mine[0].detail);
            assert!(
                s.state
                    .store
                    .lock()
                    .unwrap()
                    .list_jobs(10)
                    .unwrap()
                    .is_empty(),
                "{target}: nothing queued"
            );
            // Fresh start for the next target.
            let ids: Vec<String> = s
                .state
                .store
                .lock()
                .unwrap()
                .workflows()
                .unwrap()
                .into_iter()
                .map(|w| w.id)
                .collect();
            for id in ids {
                s.state.store.lock().unwrap().delete_workflow(&id).unwrap();
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// ⭐ The workflow action and the graduate route are one path: a graduation
    /// that does not fit the free space beside what is already queued is
    /// refused for that torrent, with the reason, and the rest are queued.
    #[cfg(target_os = "linux")] // needs /dev/shm as a second filesystem
    #[tokio::test]
    async fn graduations_asked_by_a_workflow_share_the_room_there_is() {
        struct Clean(std::path::PathBuf);
        impl Drop for Clean {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
                crate::jobs::FREE_SPACE.with(|c| c.set(None));
            }
        }
        let s = st("wf-graduate-room");
        let shm = std::path::Path::new("/dev/shm");
        if !shm.exists() || crate::jobs::same_filesystem(shm, &s.dir) {
            crate::jobs::no_second_filesystem();
            return;
        }
        let root = shm.join(format!("wf-gradroom-{}", std::process::id()));
        let _clean = Clean(root.clone());
        let _ = std::fs::remove_dir_all(&root);
        let hashes: Vec<String> = ["gradr1", "gradr2", "gradr3"]
            .iter()
            .map(|n| race_torrent(&s, &root, n).0)
            .collect();
        put_categories(
            &s,
            serde_json::json!({"films": {"save_path": s.dir.join("pool").to_str().unwrap(), "mode": "hoard"}}),
        );
        save_wf_then(
            &s,
            "completed",
            serde_json::json!([{"type": "graduate", "to": "films"}]),
        )
        .await;
        // Room for two of the three (each is 16 KiB).
        crate::jobs::FREE_SPACE.with(|c| c.set(Some(2 * 16384)));
        for h in &hashes {
            complete(&s, "race", h);
        }
        let jobs = s.state.store.lock().unwrap().list_jobs(10).unwrap();
        assert_eq!(jobs.len(), 2, "only the two that fit: {jobs:?}");
        let act = s.state.store.lock().unwrap().workflow_activity(10).unwrap();
        let refused: Vec<_> = act.iter().filter(|a| a.outcome == "failed").collect();
        assert_eq!(refused.len(), 1, "{act:?}");
        assert!(
            refused[0].detail.contains("(space)"),
            "{}",
            refused[0].detail
        );
    }

    /// Save a workflow with these conditions and actions; the answer as is.
    async fn save_with(
        s: &TestState,
        trigger: &str,
        when: serde_json::Value,
        then: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let body = serde_json::json!({
            "id": "", "name": "wf", "enabled": true, "trigger": trigger,
            "when": when, "then": then,
        });
        let r = save(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            body.to_string(),
        )
        .await;
        let status = r.status();
        (status, body_json(r).await)
    }

    fn two_modes(s: &TestState) {
        put_categories(
            s,
            serde_json::json!({
                "films": {"save_path": "/hoard/films", "mode": "hoard"},
                "rapide": {"save_path": "/race/rapide", "mode": "race"},
            }),
        );
    }

    fn only_in(engine: &str) -> serde_json::Value {
        serde_json::json!({"kind": "all", "of": [
            {"kind": "cond", "field": "engine", "op": "eq", "value": engine},
            {"kind": "cond", "field": "ratio", "op": "ge", "value": "0"},
        ]})
    }

    /// ⭐ A label is not a move. A workflow that can only ever reach race
    /// torrents and files them under a hoard category would put the hoard
    /// label on data that stays on the race disk: refused when it is saved,
    /// with the way out. The same label inside the mode, and a workflow that
    /// may reach both engines, are not.
    #[tokio::test]
    async fn a_workflow_limited_to_one_engine_may_not_label_into_the_other_mode() {
        let s = st("wf-label-scope");
        two_modes(&s);
        let relabel = |to: &str| serde_json::json!([{"type": "set_category", "to": to}]);

        let (code, v) = save_with(&s, "schedule", only_in("race"), relabel("films")).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{v}");
        let why = v["error"].as_str().unwrap();
        assert!(
            why.contains("graduate") && why.contains("\"films\""),
            "{why}"
        );
        assert!(s
            .state
            .store
            .lock()
            .unwrap()
            .workflows()
            .unwrap()
            .is_empty());

        // The other way round: a race label for the hoard engine.
        let (code, _) = save_with(&s, "schedule", only_in("hoard"), relabel("rapide")).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);

        // Same mode as the engine: as it always was.
        let (code, v) = save_with(&s, "schedule", only_in("race"), relabel("rapide")).await;
        assert!(code.is_success(), "{v}");
        let (code, v) = save_with(&s, "schedule", only_in("hoard"), relabel("films")).await;
        assert!(code.is_success(), "{v}");

        // Either engine may be reached: judged torrent by torrent, below.
        let any = serde_json::json!({"kind": "any", "of": [
            {"kind": "cond", "field": "engine", "op": "eq", "value": "race"},
            {"kind": "cond", "field": "engine", "op": "eq", "value": "hoard"},
        ]});
        let (code, v) = save_with(&s, "schedule", any, relabel("films")).await;
        assert!(code.is_success(), "{v}");
    }

    /// ⭐ A workflow that may reach both engines labels a hoard category on
    /// the torrents of the hoard engine, and FAILS for the race ones, with the
    /// reason: the label is not written. One torrent's refusal is not the
    /// pass's: the other is done.
    #[tokio::test]
    async fn a_label_of_the_other_mode_fails_for_that_torrent_and_is_not_written() {
        let s = st("wf-label-runtime");
        two_modes(&s);
        let root = std::env::temp_dir().join(format!("wf-label-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (race, _) = race_torrent(&s, &root, "labelrace");
        let hoard = add(&s, "labelhoard");
        let (code, v) = save_with(
            &s,
            "completed",
            serde_json::json!({"kind": "all", "of": []}),
            serde_json::json!([{"type": "set_category", "to": "films"}]),
        )
        .await;
        assert!(code.is_success(), "{v}");
        complete(&s, "race", &race);
        complete(&s, "hoard", &hoard);

        let store = s.state.store.lock().unwrap();
        assert_eq!(store.category_of(&race, "race").unwrap_or_default(), "");
        assert_eq!(
            store.category_of(&hoard, "hoard").unwrap_or_default(),
            "films"
        );
        let act = store.workflow_activity(10).unwrap();
        let of = |h: &str| act.iter().find(|a| a.info_hash == h).unwrap().clone();
        assert_eq!(of(&race).outcome, "failed", "{act:?}");
        assert!(
            of(&race).detail.contains("graduate"),
            "{}",
            of(&race).detail
        );
        assert_eq!(of(&hoard).outcome, "applied", "{act:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// ⭐ A workflow stored before the refusal existed (or put there by hand)
    /// is not silently mislabelling: its pass fails for each torrent with the
    /// reason, the label is not written, and the list says what is wrong with
    /// it, next to the workflow. A stored workflow that no longer compiles is
    /// listed the same way, and its pass leaves a line in the activity.
    #[tokio::test]
    async fn a_stored_workflow_with_a_bad_label_says_so_in_the_list_and_writes_nothing() {
        let s = st("wf-label-stored");
        two_modes(&s);
        let root = std::env::temp_dir().join(format!("wf-labelst-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (race, _) = race_torrent(&s, &root, "storedrace");
        let store_wf = |id: &str, then: serde_json::Value| {
            let body = serde_json::json!({
                "id": id, "name": id, "enabled": true, "interval_secs": 3600, "cap": 10,
                "when": only_in("race"), "then": then,
            });
            s.state
                .store
                .lock()
                .unwrap()
                .put_workflow(&crate::store::StoredWorkflow {
                    id: id.into(),
                    name: id.into(),
                    body: body.to_string(),
                    enabled: true,
                    position: 0,
                    interval_secs: 3600,
                    last_run: 0,
                })
                .unwrap();
            serde_json::from_value::<Workflow>(body).unwrap()
        };
        let mislabel = store_wf(
            "mislabel",
            serde_json::json!([{"type": "set_category", "to": "films"}]),
        );
        let _ = store_wf("empty", serde_json::json!([]));
        let _ = store_wf(
            "fine",
            serde_json::json!([{"type": "set_category", "to": "rapide"}]),
        );

        let r = list(State(s.state.clone()), RawQuery(None), keyed(KEY)).await;
        let rows = body_json(r).await;
        let problem = |id: &str| {
            rows.as_array()
                .unwrap()
                .iter()
                .find(|w| w["id"] == id)
                .unwrap()["problem"]
                .clone()
        };
        assert!(
            problem("mislabel").as_str().unwrap().contains("graduate"),
            "{rows}"
        );
        assert!(
            problem("empty").as_str().unwrap().contains("no action"),
            "{rows}"
        );
        assert!(problem("fine").is_null(), "{rows}");

        let report = run_one(&s.state, &mislabel, false);
        assert_eq!(report["failed"], 1, "{report}");
        assert_eq!(
            s.state
                .store
                .lock()
                .unwrap()
                .category_of(&race, "race")
                .unwrap_or_default(),
            "",
            "the label was not written"
        );

        let w = serde_json::from_value::<Workflow>(serde_json::json!({
            "id": "empty", "name": "empty", "enabled": true,
            "when": only_in("race"), "then": [],
        }))
        .unwrap();
        let report = run_one(&s.state, &w, false);
        assert!(
            report["error"].as_str().unwrap().contains("no action"),
            "{report}"
        );
        let act = s.state.store.lock().unwrap().workflow_activity(10).unwrap();
        assert!(
            act.iter()
                .any(|a| a.workflow_id == "empty" && a.action == "pass" && a.outcome == "failed"),
            "{act:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// ⭐ A workflow stored before the refusal existed can still be switched
    /// off: the switch posts the whole workflow back, and refusing it would
    /// leave it running. Switching it on again is refused.
    #[tokio::test]
    async fn a_stored_workflow_with_a_bad_label_can_be_switched_off() {
        let s = st("wf-label-off");
        two_modes(&s);
        let body = |enabled: bool| {
            serde_json::json!({
                "id": "mislabel", "name": "mislabel", "enabled": enabled,
                "interval_secs": 3600, "cap": 10, "when": only_in("race"),
                "then": [{"type": "set_category", "to": "films"}],
            })
            .to_string()
        };
        s.state
            .store
            .lock()
            .unwrap()
            .put_workflow(&crate::store::StoredWorkflow {
                id: "mislabel".into(),
                name: "mislabel".into(),
                body: body(true),
                enabled: true,
                position: 0,
                interval_secs: 3600,
                last_run: 0,
            })
            .unwrap();
        let enabled = || s.state.store.lock().unwrap().workflows().unwrap()[0].enabled;

        let r = save(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            body(false),
        )
        .await;
        assert!(r.status().is_success(), "{}", r.status());
        assert!(!enabled(), "switched off");

        let r = save(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            body(true),
        )
        .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        assert!(!enabled(), "still off");
    }

    /// A label inside the mode, from a workflow limited to that engine: what
    /// it has always done.
    #[tokio::test]
    async fn a_label_inside_the_mode_is_still_written() {
        let s = st("wf-label-same-mode");
        two_modes(&s);
        let root = std::env::temp_dir().join(format!("wf-labelok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (race, _) = race_torrent(&s, &root, "samemode");
        let (code, v) = save_with(
            &s,
            "completed",
            serde_json::json!({"kind": "cond", "field": "engine", "op": "eq", "value": "race"}),
            serde_json::json!([{"type": "set_category", "to": "rapide"}]),
        )
        .await;
        assert!(code.is_success(), "{v}");
        complete(&s, "race", &race);
        assert_eq!(
            s.state
                .store
                .lock()
                .unwrap()
                .category_of(&race, "race")
                .unwrap_or_default(),
            "rapide"
        );
        let act = s.state.store.lock().unwrap().workflow_activity(10).unwrap();
        assert_eq!(act[0].outcome, "applied", "{act:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// ⭐ The whole road: the engine says a download finished, through the
    /// hook `EngineHost` installs; the completion workflow acts on that
    /// torrent, the scheduled one does not, and the event is gone after.
    #[tokio::test]
    async fn a_finished_download_runs_the_completion_workflows_once() {
        let s = st("wf-ev-road");
        let hash = add(&s, "finished");
        let other = add(&s, "stilldl");
        save_wf(&s, "completed", "done").await;
        save_wf(&s, "schedule", "timer").await;

        let mut rx = s
            .state
            .engines
            .take_completions()
            .expect("the stream is there to take");
        let ih = crate::store::hex20(&hash).unwrap();
        let engine = s
            .state
            .engines
            .engines()
            .iter()
            .find(|e| e.id == "hoard")
            .unwrap();
        engine.manager.on_completed(&ih);
        let got = rx.try_recv().expect("the hook reported the completion");
        assert_eq!(got, ("hoard".to_string(), ih));

        record_completions(&s.state, &[got]);
        assert_eq!(
            tags(&s, &hash),
            vec!["done".to_string()],
            "only the completion workflow ran"
        );
        assert!(
            tags(&s, &other).is_empty(),
            "a torrent that did not finish is untouched"
        );
        assert_eq!(waiting(&s), 0, "the event is dealt with and removed");

        let act = s.state.store.lock().unwrap().workflow_activity(10).unwrap();
        assert_eq!(act.len(), 1);
        assert_eq!(
            (act[0].action.as_str(), act[0].outcome.as_str()),
            ("add_tags", "applied")
        );

        // Nothing is left to replay: another drain does nothing.
        assert_eq!(run_events(&s.state), 0);
        assert_eq!(
            s.state
                .store
                .lock()
                .unwrap()
                .workflow_activity(10)
                .unwrap()
                .len(),
            1
        );
    }

    /// An event is run once, so one that comes while its webhook receiver is
    /// left alone after a failure waits for it, instead of being used up on a
    /// notification nobody tries to send. Not for ever: past the patience it is
    /// run all the same, and the activity says the webhook was not sent.
    #[tokio::test]
    async fn an_event_waits_for_a_receiver_that_has_just_failed() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://127.0.0.1:{}/hook",
            listener.local_addr().unwrap().port()
        );
        std::thread::spawn(move || {
            while let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 16384];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        let s = st("wf-ev-receiver");
        save_wf_then(
            &s,
            "added",
            serde_json::json!([{"type": "webhook", "url": url}]),
        )
        .await;
        // Off the runtime's thread: the webhook client is a blocking one.
        async fn drain(s: &TestState, at: i64) -> usize {
            let state = s.state.clone();
            tokio::task::spawn_blocking(move || run_events_at(&state, at))
                .await
                .unwrap()
        }
        let last = |s: &TestState| {
            let act = s.state.store.lock().unwrap().workflow_activity(10).unwrap();
            act.first().map(|a| a.outcome.clone())
        };
        let now = crate::store::now_secs();

        add(&s, "while-resting");
        rulesrun::rest_webhook(&url);
        assert_eq!(drain(&s, now).await, 0, "it waits");
        assert_eq!((waiting(&s), last(&s)), (1, None));

        rulesrun::wake_webhook(&url);
        assert_eq!(drain(&s, now).await, 1);
        assert_eq!((waiting(&s), last(&s)), (0, Some("applied".into())));

        add(&s, "still-resting");
        rulesrun::rest_webhook(&url);
        let late = crate::store::now_secs() + EVENT_RECEIVER_PATIENCE_SECS + 1;
        assert_eq!(drain(&s, late).await, 1, "past the patience");
        assert_eq!(waiting(&s), 0);
        let act = s.state.store.lock().unwrap().workflow_activity(10).unwrap();
        assert_eq!(act.iter().filter(|a| a.outcome == "failed").count(), 1);
    }

    /// With no completion workflow the queue must not grow: every event is
    /// cleared, not kept for a workflow that may never exist.
    #[tokio::test]
    async fn without_a_completion_workflow_events_are_cleared() {
        let s = st("wf-ev-none");
        let hash = add(&s, "lonely");
        save_wf(&s, "schedule", "timer").await;
        record_completions(
            &s.state,
            &[("hoard".into(), crate::store::hex20(&hash).unwrap())],
        );
        assert_eq!(waiting(&s), 0);
        assert!(tags(&s, &hash).is_empty());
    }

    /// A completion the engine cannot place yet -- read back after a restart,
    /// before the catalogue is loaded -- waits rather than being thrown away.
    #[tokio::test]
    async fn an_event_for_a_torrent_not_loaded_yet_waits() {
        let s = st("wf-ev-wait");
        save_wf(&s, "completed", "done").await;
        record_completions(&s.state, &[("hoard".into(), [0x42; 20])]);
        assert_eq!(waiting(&s), 1, "kept for the next drain");
    }

    /// An event whose torrent never shows up is not kept forever: an hour,
    /// then it goes. Before the hour it waits, however many drains pass.
    #[tokio::test]
    async fn an_event_that_never_finds_its_torrent_is_dropped_after_an_hour() {
        let s = st("wf-ev-expire");
        save_wf(&s, "completed", "done").await;
        record_completions(&s.state, &[("hoard".into(), [0x42; 20])]);
        let now = crate::store::now_secs();
        assert_eq!(
            run_events_at(&s.state, now + EVENT_PATIENCE_SECS - 60),
            0,
            "still inside the hour"
        );
        assert_eq!(waiting(&s), 1);
        assert_eq!(
            run_events_at(&s.state, now + EVENT_PATIENCE_SECS + 1),
            1,
            "past it: dealt with"
        );
        assert_eq!(waiting(&s), 0);
        assert!(
            s.state
                .store
                .lock()
                .unwrap()
                .workflow_activity(10)
                .unwrap()
                .is_empty(),
            "and nothing was done in its name"
        );
    }

    /// ⭐ A restart between the completion and the workflow: the row is in
    /// the store, no listener will ever hear of it again. The timer's tick is
    /// what picks it up.
    #[tokio::test]
    async fn the_timer_picks_up_an_event_left_by_a_restart() {
        let s = st("wf-ev-tick");
        let hash = add(&s, "restarted");
        save_wf(&s, "completed", "done").await;
        // Written by the previous process, which stopped before acting on it.
        s.state
            .store
            .lock()
            .unwrap()
            .push_workflow_event("completed", "hoard", &hash)
            .unwrap();
        tick(&s.state, crate::store::now_secs()).await;
        assert_eq!(tags(&s, &hash), vec!["done".to_string()]);
        assert_eq!(waiting(&s), 0);
    }

    /// A receiver in a test: records each POST body and answers `status`.
    async fn hook_receiver(
        status: u16,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    ) {
        let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = got.clone();
        let app = axum::Router::new().route(
            "/hook/SECRET",
            axum::routing::post(move |body: String| {
                let log = log.clone();
                async move {
                    log.lock()
                        .unwrap()
                        .push(serde_json::from_str(&body).unwrap_or(serde_json::Value::Null));
                    axum::http::StatusCode::from_u16(status).unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}/hook/SECRET"), got)
    }

    async fn save_hook_wf(s: &TestState, url: &str) {
        let body = serde_json::json!({
            "id": "", "name": "tell me", "enabled": true, "trigger": "completed",
            "when": {"kind": "all", "of": []},
            "then": [{"type": "add_tags", "tags": ["done"]}, {"type": "webhook", "url": url}],
        });
        let r = save(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            body.to_string(),
        )
        .await;
        assert!(r.status().is_success());
    }

    /// ⭐ A finished download reaches the webhook: one POST, with the torrent
    /// and the line Discord shows, after the tag.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_finished_download_is_posted_to_the_webhook() {
        let s = st("wf-ev-hook");
        let hash = add(&s, "hooked");
        let (url, got) = hook_receiver(204).await;
        save_hook_wf(&s, &url).await;
        let st2 = s.state.clone();
        let ih = crate::store::hex20(&hash).unwrap();
        tokio::task::spawn_blocking(move || record_completions(&st2, &[("hoard".into(), ih)]))
            .await
            .unwrap();

        let posts = got.lock().unwrap().clone();
        assert_eq!(posts.len(), 1, "one call");
        assert_eq!(posts[0]["event"], "completed");
        assert_eq!(posts[0]["torrent"]["info_hash"], hash);
        assert_eq!(
            posts[0]["torrent"]["tags"],
            serde_json::json!([]),
            "the facts the rule matched on, before its own tag"
        );
        assert!(posts[0]["content"].as_str().unwrap().contains("hooked"));
        let act = s.state.store.lock().unwrap().workflow_activity(10).unwrap();
        assert_eq!(
            (act[0].action.as_str(), act[0].outcome.as_str()),
            ("add_tags+webhook", "applied")
        );
    }

    /// A receiver that refuses is a failed action, said in the activity log
    /// -- and the log never shows the URL, which for Discord is the secret.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refused_webhook_is_a_failure_that_never_shows_its_url() {
        let s = st("wf-ev-hook404");
        let hash = add(&s, "refused");
        let (url, got) = hook_receiver(404).await;
        save_hook_wf(&s, &url).await;
        let st2 = s.state.clone();
        let ih = crate::store::hex20(&hash).unwrap();
        tokio::task::spawn_blocking(move || record_completions(&st2, &[("hoard".into(), ih)]))
            .await
            .unwrap();

        assert_eq!(got.lock().unwrap().len(), 1, "a 4xx is not retried");
        let act = s.state.store.lock().unwrap().workflow_activity(10).unwrap();
        assert_eq!(act[0].outcome, "failed");
        assert!(act[0].detail.contains("404"), "{}", act[0].detail);
        assert!(
            !act[0].detail.contains("SECRET"),
            "the URL stays out of the log: {}",
            act[0].detail
        );
    }

    /// A disabled completion workflow is the same as none.
    #[tokio::test]
    async fn a_disabled_completion_workflow_does_nothing() {
        let s = st("wf-ev-off");
        let hash = add(&s, "offwf");
        let id = save_wf(&s, "completed", "done").await;
        {
            let store = s.state.store.lock().unwrap();
            let mut w = store.workflow(&id).unwrap().unwrap();
            w.enabled = false;
            store.put_workflow(&w).unwrap();
        }
        record_completions(
            &s.state,
            &[("hoard".into(), crate::store::hex20(&hash).unwrap())],
        );
        assert!(tags(&s, &hash).is_empty());
        assert_eq!(waiting(&s), 0);
    }

    /// "Run now" on a completion workflow would have to invent the event.
    #[tokio::test]
    async fn a_completion_workflow_cannot_be_run_by_hand() {
        let s = st("wf-ev-run");
        add(&s, "x");
        let id = save_wf(&s, "completed", "done").await;
        let r = run_now(State(s.state.clone()), Path(id), RawQuery(None), keyed(KEY)).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    /// Its preview is the downloads under way -- the torrents that WILL fire
    /// it -- and says so, rather than the catalogue that already finished.
    #[tokio::test]
    async fn a_completion_preview_looks_at_the_downloads_under_way() {
        let s = st("wf-ev-preview");
        add(&s, "a");
        add(&s, "b");
        let body = serde_json::json!({
            "id": "", "name": "p", "trigger": "completed",
            "when": {"kind": "all", "of": []},
            "then": [{"type": "add_tags", "tags": ["done"]}],
        });
        let r = preview(
            State(s.state.clone()),
            RawQuery(None),
            keyed(KEY),
            body.to_string(),
        )
        .await;
        let v = body_json(r).await;
        assert_eq!(v["trigger"], "completed");
        assert_eq!(v["downloading"], 2);
        assert_eq!(v["would_apply"], 2);
    }

    /// The listing says which trigger a workflow has, and one saved before
    /// triggers existed reads as the timer it always was.
    #[tokio::test]
    async fn the_listing_carries_the_trigger() {
        let s = st("wf-ev-list");
        save_wf(&s, "completed", "done").await;
        let rows = body_json(list(State(s.state.clone()), RawQuery(None), keyed(KEY)).await).await;
        assert_eq!(rows[0]["trigger"], "completed");

        let old = crate::store::StoredWorkflow {
            id: "old".into(),
            name: "old".into(),
            body: r#"{"name":"old","when":{"kind":"cond","field":"ratio","op":"ge","value":"2"},"then":[{"type":"pause"}]}"#.into(),
            enabled: false,
            position: 9,
            interval_secs: 900,
            last_run: 0,
        };
        s.state.store.lock().unwrap().put_workflow(&old).unwrap();
        let rows = body_json(list(State(s.state.clone()), RawQuery(None), keyed(KEY)).await).await;
        let old = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == "old")
            .unwrap();
        assert_eq!(old["trigger"], "schedule");
    }
}

/// One ratio and one hardlink count, whoever asks.
#[cfg(test)]
mod one_number_tests {
    use super::*;
    use crate::api::testing::{state_from, TestState};

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn st(tag: &str) -> TestState {
        state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"))
    }

    /// A single-file torrent named `name`. The info hash varies with the
    /// name's first byte and length, so the names below are chosen distinct.
    fn torrent_bytes(name: &str) -> Vec<u8> {
        let mut info = Vec::new();
        info.extend_from_slice(format!("d6:lengthi16384e4:name{}:{name}", name.len()).as_bytes());
        info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
        let mut piece = [0xEFu8; 20];
        piece[0] = name.as_bytes()[0];
        piece[1] = name.len() as u8;
        info.extend_from_slice(&piece);
        info.push(b'e');
        let mut out = Vec::new();
        out.extend_from_slice(b"d4:info");
        out.extend_from_slice(&info);
        out.push(b'e');
        out
    }

    /// Seeded (the data is trusted whole, as for a cross-seed) and stopped:
    /// no network, and `total_done` is the full size.
    fn add(s: &TestState, name: &str, save_path: &str) -> String {
        crate::api::add_torrent_bytes(
            &s.state,
            &torrent_bytes(name),
            "",
            save_path,
            "",
            true,
            true,
            "hoard",
        )
        .unwrap_or_else(|e| panic!("add {name}: {e}"))
        .0
    }

    fn set_transfer(s: &TestState, hash: &str, up: u64, down: u64) {
        let t = s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&crate::store::hex20(hash).unwrap())
            .expect("the engine holds it");
        t.total_uploaded
            .store(up, std::sync::atomic::Ordering::Relaxed);
        t.total_downloaded
            .store(down, std::sync::atomic::Ordering::Relaxed);
    }

    fn by_hash(
        rows: &serde_json::Value,
        key: &str,
    ) -> std::collections::HashMap<String, serde_json::Value> {
        rows.as_array()
            .expect("rows")
            .iter()
            .map(|r| (r[key].as_str().unwrap().to_string(), r.clone()))
            .collect()
    }

    /// ⭐ 02/10/2026: a cross-seed (downloaded 0, holds N, uploaded 3N) read
    /// 3.2 in the table while the sort, the filters and the workflows saw 0.
    /// Every reader now gets 3 from the same function.
    #[tokio::test]
    async fn a_cross_seed_has_one_ratio_in_the_row_the_sort_and_the_workflows() {
        let s = st("one-ratio");
        let n: u64 = 16384; // the torrents' size, so what each one holds
        let xseed = add(&s, "xseed", "/tmp");
        let two = add(&s, "twofold", "/tmp");
        let one = add(&s, "o", "/tmp");
        set_transfer(&s, &xseed, 3 * n, 0);
        set_transfer(&s, &two, 2 * n, n);
        set_transfer(&s, &one, n, n);

        // The row.
        let page = crate::api::engine_page_value(&s.state, "hoard", "sort=ratio&order=desc").await;
        let rows = by_hash(&page["rows"], "info_hash");
        assert_eq!(rows[&xseed]["ratio"], serde_json::json!(3));
        assert_eq!(
            rows[&two]["ratio"],
            serde_json::json!(2),
            "a normal download is unchanged"
        );
        assert_eq!(rows[&one]["ratio"], serde_json::json!(1));

        // The sort key: 3 puts it first. Under the old key it was 0, last.
        let order: Vec<&str> = page["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["info_hash"].as_str().unwrap())
            .collect();
        assert_eq!(order, vec![xseed.as_str(), two.as_str(), one.as_str()]);

        // The workflow facts.
        let facts = gather_all(&s.state, Default::default()).unwrap();
        let ratio_of = |h: &str| {
            facts
                .iter()
                .find(|f| f.info_hash == h)
                .expect("facts")
                .ratio
        };
        assert_eq!(ratio_of(&xseed), 3.0);
        assert_eq!(ratio_of(&two), 2.0);
        assert_eq!(ratio_of(&one), 1.0);

        // And the qBittorrent API, since 4.4: it answered 0 for every torrent
        // until then (the 3.x key spelling it reproduced, see qbitrow.rs).
        // *arr acts on this number, so it is the same one as everywhere else.
        let qbit = serde_json::json!(crate::api::engine_qbit_rows(
            &s.state, "hoard", 0, None, None,
        ));
        let qbit = by_hash(&qbit, "hash");
        assert_eq!(qbit[&xseed]["ratio"], serde_json::json!(3));
        assert_eq!(qbit[&two]["ratio"], serde_json::json!(2));
    }

    /// ⭐ The "Hardlinks" column and a workflow condition on `external_links`
    /// read ONE number. Real files, a real cross-seed hardlink and a real
    /// outside one, measured and stored as the scanner does; then the column
    /// (from the published summary) is compared torrent by torrent with what
    /// `decide` evaluates the condition on.
    #[tokio::test]
    async fn the_hardlink_column_and_the_workflow_condition_agree() {
        let s = st("links-agree");
        let root = s.dir.join("data");
        std::fs::create_dir_all(&root).unwrap();
        let p = |n: &str| root.join(n);
        std::fs::write(p("ours.bin"), b"x").unwrap();
        std::fs::hard_link(p("ours.bin"), p("cross.bin")).unwrap(); // a cross-seed of ours
        std::fs::write(p("lib.bin"), b"y").unwrap();
        std::fs::hard_link(p("lib.bin"), p("library-copy.mkv")).unwrap(); // the media library
        std::fs::write(p("never.bin"), b"z").unwrap();

        let root_s = root.to_str().unwrap();
        let ours = add(&s, "ours.bin", root_s);
        let cross = add(&s, "cross.bin", root_s);
        let lib = add(&s, "lib.bin", root_s);

        // Measured and stored the way `linkscan::sweep` does it.
        let measured_at = 1_700_000_123;
        {
            let stored = rulesrun::stored_copies(&s.state.engines, &s.state.store);
            let cat = rulesrun::catalogue_from(&s.state.engines, &stored);
            assert_eq!(cat.len(), 3);
            let plan = cat
                .iter()
                .map(|c| (c.info_hash.clone(), c.paths().unwrap()))
                .collect();
            let measured = rulesrun::stat_plan_with(plan, 2, false);
            let rows: Vec<_> = cat
                .iter()
                .zip(&measured)
                .map(|(c, (_, fs))| {
                    let stats: Vec<_> = fs.iter().map(|(_, st)| *st).collect();
                    rulesrun::link_row(c, &stats, measured_at)
                })
                .collect();
            s.state.store.lock().unwrap().put_link_rows(&rows).unwrap();
        }
        // Added after the sweep: no measurement at all.
        let never = add(&s, "never.bin", root_s);

        assert_eq!(
            crate::linkscan::refresh_summary(&s.state.engines, &s.state.store),
            Some(3)
        );

        let page =
            crate::api::engine_page_value(&s.state, "hoard", "sort=external_links&order=asc").await;
        let order: Vec<&str> = page["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["info_hash"].as_str().unwrap())
            .collect();
        assert_eq!(
            order.last(),
            Some(&never.as_str()),
            "unmeasured sorts last ascending"
        );
        assert_eq!(order[2], lib.as_str());
        let desc =
            crate::api::engine_page_value(&s.state, "hoard", "sort=external_links&order=desc")
                .await;
        let order_desc: Vec<&str> = desc["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["info_hash"].as_str().unwrap())
            .collect();
        assert_eq!(order_desc[0], lib.as_str());
        assert_eq!(
            order_desc.last(),
            Some(&never.as_str()),
            "and last descending too"
        );

        let col = by_hash(&page["rows"], "info_hash");
        assert_eq!(
            col[&ours]["external_links"],
            serde_json::json!(0),
            "a cross-seed of ours is not an outsider"
        );
        assert_eq!(col[&cross]["external_links"], serde_json::json!(0));
        assert_eq!(
            col[&lib]["external_links"],
            serde_json::json!(1),
            "the library holds a name"
        );
        assert_eq!(
            col[&never]["external_links"],
            serde_json::Value::Null,
            "never measured is not 0"
        );
        assert_eq!(
            col[&ours]["links_checked_at"],
            serde_json::json!(measured_at)
        );
        assert_eq!(col[&never]["links_checked_at"], serde_json::Value::Null);
        // The "Hardlinks" column counts every name, ours included: the very
        // case where the two columns part -- a cross-seed is shared, not kept.
        assert_eq!(
            col[&ours]["link_count"],
            serde_json::json!(2),
            "our cross-seed is a second name"
        );
        assert_eq!(col[&cross]["link_count"], serde_json::json!(2));
        assert_eq!(col[&lib]["link_count"], serde_json::json!(2));
        assert_eq!(
            col[&never]["link_count"],
            serde_json::Value::Null,
            "never measured is not 1"
        );
        let by_links =
            crate::api::engine_page_value(&s.state, "hoard", "sort=link_count&order=asc").await;
        let last = by_links["rows"].as_array().unwrap().last().unwrap()["info_hash"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(last, never, "unmeasured sorts last on this column too");

        let w = parse(
            &serde_json::json!({
                "id": "", "name": "noHL", "enabled": true, "interval_secs": 3600, "cap": 10,
                "when": {"kind": "cond", "field": "external_links", "op": "eq", "value": "0"},
                "then": [{"type": "add_tags", "tags": ["noHL"]}],
            })
            .to_string(),
        )
        .expect("a valid workflow");
        let d = decide(&s.state, &w, false).expect("decided");

        // Torrent by torrent: the column's value is the workflow's value.
        for (hash, row) in &col {
            let wf = d
                .links
                .get(hash)
                .map(|f| serde_json::json!(f.external_links));
            assert_eq!(
                row["external_links"],
                wf.unwrap_or(serde_json::Value::Null),
                "{hash}: column and workflow disagree"
            );
        }
        // And the condition matches exactly the rows the column shows at 0.
        let mut matched: Vec<&str> = d.matches.iter().map(|m| m.info_hash.as_str()).collect();
        let mut zero: Vec<&str> = col
            .iter()
            .filter(|(_, r)| r["external_links"] == serde_json::json!(0))
            .map(|(h, _)| h.as_str())
            .collect();
        matched.sort();
        zero.sort();
        assert_eq!(matched, zero);

        // The pass re-measured its candidates and published what it decided
        // on: the column still agrees, now dated by the re-measurement.
        let after = crate::api::engine_page_value(&s.state, "hoard", "").await;
        let after = by_hash(&after["rows"], "info_hash");
        for (hash, row) in &after {
            let wf = d
                .links
                .get(hash)
                .map(|f| serde_json::json!(f.external_links));
            assert_eq!(
                row["external_links"],
                wf.unwrap_or(serde_json::Value::Null),
                "{hash} after the pass"
            );
        }
        assert!(after[&ours]["links_checked_at"].as_i64().unwrap() > measured_at);
        assert_eq!(
            after[&lib]["links_checked_at"],
            serde_json::json!(measured_at),
            "not a candidate, not re-measured"
        );
    }

    /// ⭐ Prod workflows delete WITH the files on `external_links == 0` and
    /// `link_count == 1`. A torrent with no measurement -- never reached, added
    /// and waiting in the scanner's queue, or whose row the orphan walk just
    /// dropped -- must read "unknown" and satisfy NO condition on a link fact,
    /// whatever the operator. Through the real pass (`decide`), with a
    /// measured torrent beside them that does match, so the test is not
    /// vacuous.
    #[tokio::test]
    async fn a_torrent_with_no_measurement_satisfies_no_hardlink_condition() {
        let s = st("links-unmeasured");
        let root = s.dir.join("data");
        std::fs::create_dir_all(&root).unwrap();
        for n in ["m.bin", "c.bin", "a.bin", "b.bin"] {
            std::fs::write(root.join(n), b"x").unwrap();
        }
        let root_s = root.to_str().unwrap();

        // m is measured (as the scanner does); c is added and never measured.
        let m = add(&s, "m.bin", root_s);
        let c = add(&s, "c.bin", root_s);
        {
            let stored = rulesrun::stored_copies(&s.state.engines, &s.state.store);
            let cat = rulesrun::catalogue_from(&s.state.engines, &stored);
            let cat: Vec<_> = cat.into_iter().filter(|e| e.info_hash == m).collect();
            assert_eq!(cat.len(), 1);
            let plan = cat
                .iter()
                .map(|e| (e.info_hash.clone(), e.paths().unwrap()))
                .collect();
            let measured = rulesrun::stat_plan_with(plan, 1, false);
            let rows: Vec<_> = cat
                .iter()
                .zip(&measured)
                .map(|(e, (_, fs))| {
                    let stats: Vec<_> = fs.iter().map(|(_, st)| *st).collect();
                    rulesrun::link_row(e, &stats, 1_700_000_123)
                })
                .collect();
            s.state.store.lock().unwrap().put_link_rows(&rows).unwrap();
        }
        // From here on additions are queued: a and b wait for the scanner.
        for e in s.state.engines.engines() {
            e.manager.arm_arrivals();
        }
        let a = add(&s, "a.bin", root_s);
        let b = add(&s, "b.bin", root_s);

        let conds = [
            ("external_links", "eq", "0"),
            ("link_count", "eq", "1"),
            ("link_count", "lt", "2"),
            ("link_count", "le", "1"),
            ("external_links", "ne", "1"),
            ("external_links", "ge", "0"),
            ("external_links", "lt", "1"),
            ("link_count", "gt", "0"),
            ("freeable_bytes", "ge", "0"),
        ];
        let matched = |field: &str, op: &str, value: &str| -> std::collections::HashSet<String> {
            let w = parse(
                &serde_json::json!({
                    "id": "", "name": "noHL", "enabled": true, "interval_secs": 3600, "cap": 100,
                    "when": {"kind": "cond", "field": field, "op": op, "value": value},
                    "then": [{"type": "add_tags", "tags": ["noHL"]}],
                })
                .to_string(),
            )
            .expect("a valid workflow");
            decide(&s.state, &w, false)
                .expect("decided")
                .matches
                .into_iter()
                .map(|m| m.info_hash)
                .collect()
        };
        let only = |h: &str| std::collections::HashSet::from([h.to_string()]);

        // Before anything reaches a, b and c: the measured one matches, the
        // others (never measured, queued) match nothing.
        for (f, o, v) in conds {
            assert_eq!(matched(f, o, v), only(&m), "{f} {o} {v}");
        }

        // The queue was fed by the real add: the scanner's next look measures
        // a and b, and c (added before the queue was armed) stays unknown.
        assert_eq!(
            crate::linkscan::measure_arrivals_once(&s.state.engines, &s.state.store),
            2
        );
        for (f, o, v) in conds {
            let got = matched(f, o, v);
            assert!(
                got.contains(&m) && got.contains(&a) && got.contains(&b),
                "{f} {o} {v}"
            );
            assert!(!got.contains(&c), "{f} {o} {v}: c was never measured");
        }

        // A row the orphan walk dropped is unknown again until it is measured.
        s.state
            .store
            .lock()
            .unwrap()
            .drop_link_rows(&[(a.clone(), "hoard".to_string())])
            .unwrap();
        for (f, o, v) in conds {
            let got = matched(f, o, v);
            assert!(!got.contains(&a), "{f} {o} {v}: a has no row");
            assert!(got.contains(&b), "{f} {o} {v}");
        }
        // The walk reaches it, and c, and measures them.
        assert_eq!(
            crate::linkscan::walk_once(&s.state.engines, &s.state.store),
            2
        );
        for (f, o, v) in conds {
            let got = matched(f, o, v);
            assert!(got.contains(&a) && got.contains(&c), "{f} {o} {v}");
        }
    }
}

#[cfg(test)]
#[path = "rulesapi_since_tests.rs"]
mod since_tests;

#[cfg(test)]
#[path = "rulesapi_tagage_tests.rs"]
mod tagage_tests;

#[cfg(test)]
#[path = "rulesapi_timeline_tests.rs"]
mod timeline_tests;

#[cfg(test)]
#[path = "rulesapi_lot6_tests.rs"]
mod lot6_tests;

#[cfg(test)]
#[path = "rulesapi_graduate_cap_tests.rs"]
mod graduate_cap_tests;

#[cfg(test)]
#[path = "rulesapi_delete_files_tests.rs"]
mod delete_files_tests;

#[cfg(test)]
#[path = "rulesapi_unreadable_tests.rs"]
mod unreadable_tests;

#[cfg(test)]
#[path = "rulesapi_graduate_engine_tests.rs"]
mod graduate_engine_tests;
