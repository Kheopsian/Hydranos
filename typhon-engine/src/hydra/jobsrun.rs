//! The job runner: one task, one job at a time.
//!
//! The `jobs` table, its three routes and the Jobs tab have existed since the
//! V4 port with nothing ever writing a row. This is the half that was missing.
//!
//! ⚠ ONE job at a time, deliberately. Measured on this machine, /race to the
//! ZFS pool runs at ~520 MB/s with one copy and ~570 MB/s with four: the pool
//! is saturated on writes, not on concurrency. Running four graduations at
//! once buys 10% and puts four torrents in a seeding gap instead of one.
//!
//! ⚠ The store mutex is taken for the bookkeeping and RELEASED for the copy.
//! A long operation holding it freezes every route that touches the store --
//! which is exactly what a recheck was observed doing.

use std::sync::Arc;
use std::time::Duration;

use crate::api::AppState;

/// Queue a graduation: move a torrent's data to another engine's storage.
// Every argument is a distinct input the caller already holds; a parameter struct would only move the list.
#[allow(clippy::too_many_arguments)]
pub fn queue_graduation(
    state: &AppState,
    hash: &str,
    name: &str,
    from_engine: &str,
    to_engine: &str,
    to_category: &str,
    save_path: &str,
    total_bytes: i64,
) -> Option<String> {
    queue_graduation_allowing(
        state,
        hash,
        name,
        from_engine,
        to_engine,
        to_category,
        save_path,
        false,
        total_bytes,
    )
}

/// `queue_graduation`, for an operator who agreed to break hardlinks.
// Every argument is a distinct input the caller already holds; a parameter struct would only move the list.
#[allow(clippy::too_many_arguments)]
pub fn queue_graduation_allowing(
    state: &AppState,
    hash: &str,
    name: &str,
    from_engine: &str,
    to_engine: &str,
    to_category: &str,
    save_path: &str,
    allow_breaking_hardlinks: bool,
    total_bytes: i64,
) -> Option<String> {
    if !destination_allowed(state, hash, save_path) {
        return None;
    }
    // Keep missing/non-local engines visible as failed jobs in the runner,
    // as before. Only a known cross-network pair is refused before queuing.
    if let (Some(src), Some(dst)) = (state.engines.get(from_engine), state.engines.get(to_engine)) {
        if !crate::engines::same_swarm_network(src, dst) {
            return None;
        }
    }
    // `name` and `target` are the two keys the Jobs tab reads (jobName() and
    // the Destination column). Without them a row says "graduate" against a
    // bare hash and an empty destination -- true, and useless to look at.
    let params = serde_json::json!({
        "name": name,
        "target": save_path,
        "from_engine": from_engine,
        "to_engine": to_engine,
        "to_category": to_category,
        "save_path": save_path,
        "allow_breaking_hardlinks": allow_breaking_hardlinks,
    })
    .to_string();
    let store = match state.store.lock() {
        Ok(s) => s,
        Err(e) => e.into_inner(),
    };
    if store.job_pending_for("graduate", hash) || store.job_pending_for("move_data", hash) {
        return None;
    }
    store
        .create_job("graduate", hash, &params, total_bytes)
        .ok()
}

/// Bytes already promised to the volume `target` lands on by moves and
/// graduations that are queued or running, and not yet written.
///
/// ⭐ Each job's free-space check sees the disk as it is NOW. A rule that
/// queues a thousand graduations would have every one of them see all of the
/// free space, and together they overflow it halfway through the copy. A job
/// records what it will copy (`reserve_bytes`); a running one has written
/// `progress_bytes` of it already, which the free-space figure includes.
///
/// A graduation queued without a plan (the race drain) has no record: its
/// whole size stands in, an over-estimate that errs towards refusing.
pub fn reserved_copy_bytes(state: &AppState, target: &std::path::Path) -> u64 {
    let jobs = {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.pending_move_jobs().unwrap_or_default()
    };
    jobs.iter()
        .filter_map(|j| {
            let p: serde_json::Value = serde_json::from_str(&j.params).ok()?;
            let there = std::path::Path::new(p.get("save_path")?.as_str()?);
            if !crate::jobs::same_volume(there, target) {
                return None;
            }
            let promised = match p.get("reserve_bytes").and_then(|v| v.as_u64()) {
                Some(n) => n,
                None if j.kind == "graduate" => j.total_bytes.max(0) as u64,
                None => 0,
            };
            let written = if j.state == "running" {
                j.progress_bytes.max(0) as u64
            } else {
                0
            };
            Some(promised.saturating_sub(written))
        })
        .sum()
}

/// What graduations queued or under way will give back on the volume `volume`.
#[derive(Debug, Default)]
pub struct Leaving {
    pub bytes: u64,
    /// The torrents they take: no longer the drain's to choose.
    pub hashes: std::collections::HashSet<String>,
    /// What each adds to `bytes`.
    pub counted: Vec<(String, u64)>,
}

/// The graduations that already have torrents of `volume` to take away, for
/// the drain of `engine`.
///
/// The source is only freed once a whole torrent has been copied, and jobs run
/// one at a time: the volume stays over its watermark for many passes of the
/// drain. Counted as freed by the pass that queued them and by no other, they
/// had every later pass choose, and delete, that much more.
///
/// Under a quota the volume counts what `engine` holds: a torrent already out
/// of it is no longer in the figure, nor is one of another engine.
///
/// A graduation between two engines of the same mode may keep to the volume,
/// and then gives nothing back: it is not counted, except under a quota, where
/// leaving the engine is what counts.
///
/// An error when the jobs cannot be read: "nothing is leaving" would have the
/// drain take that much more.
pub fn leaving(
    state: &AppState,
    volume: &crate::volumes::Volume,
    engine: &str,
) -> anyhow::Result<Leaving> {
    let jobs = {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.pending_move_jobs()?
    };
    let mut out = Leaving::default();
    let mut devices = crate::volumes::DeviceLookup::default();
    for job in jobs.into_iter().filter(|j| j.kind == "graduate") {
        let Ok(p) = serde_json::from_str::<serde_json::Value>(&job.params) else {
            continue;
        };
        let from = p.get("from_engine").and_then(|v| v.as_str()).unwrap_or("");
        let held = crate::store::hex20(&job.info_hash)
            .and_then(|ih| state.engines.get(from)?.manager.get(&ih));
        let (root, bytes) = match &held {
            Some(t) => (t.save_path.read().clone(), t.meta.total_size),
            None => {
                let Some(root) = p.pointer("/record/save_path").and_then(|v| v.as_str()) else {
                    continue;
                };
                (root.into(), job.total_bytes.max(0) as u64)
            }
        };
        if devices.nearest(&root) != Some(volume.dev) {
            continue;
        }
        let frees = match volume.quota {
            None => !stays_on_volume(state, &p, volume.dev, &mut devices),
            Some(_) => held.is_some() && from == engine,
        };
        if frees {
            out.bytes = out.bytes.saturating_add(bytes);
            out.counted.push((job.info_hash.clone(), bytes));
        }
        if from == engine {
            out.hashes.insert(job.info_hash);
        }
    }
    Ok(out)
}

/// Does this graduation, between two engines of the same mode, leave the data
/// on the volume `dev`?
fn stays_on_volume(
    state: &AppState,
    params: &serde_json::Value,
    dev: u64,
    devices: &mut crate::volumes::DeviceLookup,
) -> bool {
    let of = |key: &str| params.get(key).and_then(|v| v.as_str()).unwrap_or("");
    let role = |id: &str| state.engines.get(id).map(|e| e.role.as_str());
    let from = role(of("from_engine"));
    from.is_some()
        && from == role(of("to_engine"))
        && devices.nearest(std::path::Path::new(of("save_path"))) == Some(dev)
}

/// Record what a queued job will copy, for `reserved_copy_bytes`.
pub fn set_reserve(state: &AppState, job: &str, bytes: u64) {
    let store = match state.store.lock() {
        Ok(s) => s,
        Err(e) => e.into_inner(),
    };
    let Some(j) = store.job(job) else { return };
    let Ok(mut p) = serde_json::from_str::<serde_json::Value>(&j.params) else {
        return;
    };
    p["reserve_bytes"] = serde_json::json!(bytes);
    let _ = store.set_job_params(job, &p.to_string());
}

/// A torrent out of its engine while its files travel, known to the store
/// until this is dropped: an add at its old folder still meets its claim on the
/// files that are there.
struct InTransit {
    state: AppState,
    hash: String,
}

impl InTransit {
    fn enter(
        state: &AppState,
        hash: &str,
        session: &str,
        t: &Arc<typhon_engine::torrent::meta::TorrentState>,
    ) -> Self {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.enter_transit(hash, session, t.clone());
        InTransit {
            state: state.clone(),
            hash: hash.to_string(),
        }
    }
}

impl Drop for InTransit {
    fn drop(&mut self) {
        let store = match self.state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.leave_transit(&self.hash);
    }
}

/// At start, before any job runs: the torrents that jobs interrupted halfway
/// left out of every engine are in transit again from now, not from when their
/// job's turn comes.
fn resume_transit(state: &AppState) {
    let store = match state.store.lock() {
        Ok(s) => s,
        Err(e) => e.into_inner(),
    };
    for job in store.pending_move_jobs().unwrap_or_default() {
        let Ok(p) = serde_json::from_str::<serde_json::Value>(&job.params) else {
            continue;
        };
        let Some(record) = p.get("record").and_then(|v| {
            serde_json::from_value::<typhon_engine::torrent::fastresume::ResumeData>(v.clone()).ok()
        }) else {
            continue;
        };
        let engine = |k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or("");
        let from = if job.kind == "graduate" {
            engine("from_engine")
        } else {
            engine("engine")
        };
        let Some(ih) = crate::store::hex20(&job.info_hash) else {
            continue;
        };
        let held = [from, engine("to_engine")].iter().any(|id| {
            state
                .engines
                .get(id)
                .is_some_and(|e| e.manager.get(&ih).is_some())
        });
        if held {
            continue;
        }
        let Ok(Some(metainfo)) = store.torrent_blob(&job.info_hash) else {
            continue;
        };
        let Ok(meta) = typhon_engine::torrent::metainfo::parse_torrent_bytes(&metainfo) else {
            continue;
        };
        meta.restore_renamed_files(&record.file_renames);
        store.enter_transit(&job.info_hash, from, torrent_of(meta, &record));
    }
}

pub fn spawn(state: AppState) {
    resume_transit(&state);
    tokio::spawn(async move {
        {
            let store = match state.store.lock() {
                Ok(s) => s,
                Err(e) => e.into_inner(),
            };
            let n = store.requeue_running_jobs();
            if n > 0 {
                tracing::warn!(
                    count = n,
                    "jobs were running when the process last stopped; queued again"
                );
            }
        }
        loop {
            // Between two jobs, never in the middle of one: a job that has
            // started runs to its end or is queued again at the next start
            // (`requeue_running_jobs`), but none is claimed once the stop
            // has begun.
            if crate::shutdown::stopping() {
                return;
            }
            let job = {
                let store = match state.store.lock() {
                    Ok(s) => s,
                    Err(e) => e.into_inner(),
                };
                store.claim_next_job()
            };
            let Some(job) = job else {
                if !crate::shutdown::sleep(Duration::from_secs(5)).await {
                    return;
                }
                continue;
            };
            let id = job.id.clone();
            tracing::info!(job = %id, kind = %job.kind, hash = %job.info_hash, "job started");
            // Off the async runtime: this is minutes of blocking file I/O, and
            // leaving it on a worker thread would stall every other task.
            let st = state.clone();
            let outcome = tokio::task::spawn_blocking(move || run_job(&st, &job))
                .await
                .unwrap_or_else(|e| Err(format!("job panicked: {e}")));
            let err = match &outcome {
                Ok(()) => String::new(),
                Err(e) => e.clone(),
            };
            // Stopped by the shutdown, not finished: the row stays running so
            // the next start queues it again (`requeue_running_jobs`).
            if err == crate::rehostrun::INTERRUPTED {
                tracing::info!(job = %id, "job interrupted by shutdown; resumes at next start");
                return;
            }
            {
                let store = match state.store.lock() {
                    Ok(s) => s,
                    Err(e) => e.into_inner(),
                };
                crate::store::log_store("job_finish", store.job_finish(&id, &err));
            }
            if err.is_empty() {
                tracing::info!(job = %id, "job done");
            } else {
                tracing::warn!(job = %id, error = %err, "job failed");
            }
        }
    });
}

pub(crate) fn run_job(state: &AppState, job: &crate::store::Job) -> Result<(), String> {
    let moved = |r: Result<(), String>| {
        // Whatever the job found, its turn has come: nothing is left waiting
        // for it since the start (`resume_transit`).
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.leave_transit(&job.info_hash);
        r
    };
    match job.kind.as_str() {
        "graduate" => moved(graduate(state, job)),
        "move_data" => moved(move_data(state, job)),
        "tracker_rehost" => crate::rehostrun::run(state, job),
        other => Err(format!("unknown job type {other}")),
    }
}

/// Each file of a graduating torrent: where it is, where it goes.
fn graduation_files(
    meta: &typhon_engine::torrent::meta::TorrentMeta,
    old_root: &std::path::Path,
    dest_root: &str,
) -> Vec<(std::path::PathBuf, std::path::PathBuf)> {
    // Below the save path, wherever each file was put.
    meta.disk_rels()
        .into_iter()
        .map(|rel| {
            (
                old_root.join(&rel),
                std::path::Path::new(dest_root).join(&rel),
            )
        })
        .collect()
}

#[cfg(test)]
thread_local! {
    /// Ends the next graduation or move on this thread right after the
    /// torrent left its engine, with nothing undone: what a kill or a power
    /// cut leaves behind.
    static STOP_AFTER_LEAVING_SOURCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Makes the target refuse the next adoption on this thread, after the
    /// files were copied: the rollback a refusal at that point has to do.
    static REFUSE_ADOPTION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Files written on this thread right after the next graduation took the
    /// torrent out of its engine: what another torrent added at the
    /// destination meanwhile leaves there.
    static PLANT_AFTER_LEAVING_SOURCE: std::cell::RefCell<Vec<(std::path::PathBuf, Vec<u8>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// Files written on this thread right after the next `move_data` planned
    /// and checked its destination: what another torrent adds there meanwhile.
    static PLANT_AFTER_CHECK: std::cell::RefCell<Vec<(std::path::PathBuf, Vec<u8>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static PLANT_AFTER_PLAN: std::cell::RefCell<Vec<(std::path::PathBuf, Vec<u8>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// Run on this thread once the next graduation took its torrent out of its
    /// engine: what a user or another client does while the files travel.
    static AFTER_LEAVING: std::cell::RefCell<Option<Meanwhile>> =
        const { std::cell::RefCell::new(None) };
    /// The same, once the next graduation or move is done with its first file.
    static AFTER_FIRST_FILE: std::cell::RefCell<Option<Meanwhile>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
type Meanwhile = Box<dyn FnOnce(&AppState)>;

/// Run what a test left in `slot`, once.
#[cfg(test)]
fn meanwhile(
    slot: &'static std::thread::LocalKey<std::cell::RefCell<Option<Meanwhile>>>,
    state: &AppState,
) {
    if let Some(f) = slot.with(|c| c.take()) {
        f(state);
    }
}

/// Why a move of files waits: a proof is reading them where they are.
const PROVING: &str = "its files are being proven against another torrent's; nothing was moved, \
                       move it once the check has ended";

/// Why a move of files does not start: one the torrent had is not there.
fn absent(gone: &std::path::Path) -> String {
    format!(
        "{} is not there and the torrent had data in it (is its disk mounted?); nothing was moved",
        gone.display()
    )
}

/// Move a torrent and its data to another engine's storage, keeping it seeding.
///
/// The existing `POST /api/torrents/:hash/engine` reassigns an engine WITHOUT
/// touching the files -- deliberately, it says so. Graduation is the other
/// case: the whole point is to get the bytes off the race disk.
fn graduate(state: &AppState, job: &crate::store::Job) -> Result<(), String> {
    let p: serde_json::Value = serde_json::from_str(&job.params).map_err(|e| e.to_string())?;
    let from = p
        .get("from_engine")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let to = p
        .get("to_engine")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let category = p
        .get("to_category")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let dest_root = p
        .get("save_path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let allow = p
        .get("allow_breaking_hardlinks")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if to.is_empty() || dest_root.is_empty() {
        return Err("graduation needs a target engine and a save path".into());
    }
    let hash = job.info_hash.clone();

    let src = state.engines.get(&from).ok_or("source engine is gone")?;
    let ih = typhon_engine::torrent::hex_decode(&hash)?;
    let dst = state.engines.get(&to).ok_or("target engine is gone")?;
    if !crate::engines::same_swarm_network(src, dst) {
        let why = "I2P and standard engines cannot share a torrent";
        // A restart may change an engine's network after the job removed the
        // source. Refusing must restore its carried record and partial move,
        // rather than leave the torrent in neither engine indefinitely.
        if src.manager.get(&ih).is_none() {
            if let Some(record) = p.get("record") {
                let original: typhon_engine::torrent::fastresume::ResumeData =
                    serde_json::from_value(record.clone()).map_err(|e| e.to_string())?;
                let metainfo = state
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .torrent_blob(&hash)
                    .map_err(|e| e.to_string())?
                    .ok_or("no metainfo to restore the interrupted graduation")?;
                let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&metainfo)?;
                meta.restore_renamed_files(&original.file_renames);
                let files =
                    graduation_files(&meta, std::path::Path::new(&original.save_path), &dest_root);
                // If adoption had finished before the interruption, stop that
                // engine before taking its files back to the original source.
                if dst.manager.get(&ih).is_some() {
                    dst.manager.remove_torrent(&ih, true).map_err(|e| {
                        format!("{why}; cannot stop the target before rollback: {e}")
                    })?;
                    dst.announce_cache.forget(&ih);
                }
                let undo = undo_interrupted_move(
                    state,
                    src,
                    &files,
                    &files_present(&p),
                    &original,
                    &metainfo,
                    std::path::Path::new(&dest_root),
                );
                if src.manager.get(&ih).is_some() {
                    // Adoption and the catalogue update may already have run
                    // before the crash. The durable row must follow rollback.
                    let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
                    store
                        .set_session(&hash, &to, &from)
                        .and_then(|_| store.set_save_path_in(&hash, &from, &original.save_path))
                        .map_err(|error| {
                            format!(
                                "{why}; {undo}; could not restore the source catalogue: {error}"
                            )
                        })?;
                }
                return Err(format!("{why}; {undo}"));
            }
        }
        return Err(why.into());
    }
    // Only before it leaves its source: a move already under way is finished.
    if src
        .manager
        .get(&ih)
        .is_some_and(|t| crate::engines::refuses_skipped_files(dst, &t))
    {
        return Err(crate::engines::RACE_SKIPS_NO_FILE.into());
    }
    // The metainfo must be reachable before anything moves: the target
    // adopts by reading it from the store.
    let metainfo = {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.torrent_blob(&hash).ok().flatten()
    }
    .ok_or("no metainfo in the store; nothing was moved")?;

    // ⭐ Between leaving its source engine and reaching the target, the
    // torrent is in neither, for as long as its files take to copy. A process
    // stopped in that window -- a kill, an OOM, a power cut -- used to come
    // back to a job that failed on "the source engine no longer holds it",
    // with the files split over two disks and the record gone. The record now
    // rides in the job, written before the torrent leaves, and a job run again
    // finishes the move from it.
    let carried: Option<typhon_engine::torrent::fastresume::ResumeData> = p
        .get("record")
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let (original, transit, files, present, resumed, lost) = match src.manager.get(&ih) {
        Some(t) => {
            // Its files are being proven where they are (they are shared with
            // another torrent): moved under the proof, they would be read,
            // linked and guarded at a place they have left. It moves once the
            // proof has ended.
            if t.held_for_proof() {
                return Err(PROVING.into());
            }
            // A target that already holds this torrent can only refuse it at
            // the end, after every file was copied over and then copied back;
            // the drain queued it again each tick. Asked before anything stops.
            if state
                .engines
                .get(&to)
                .is_some_and(|d| d.manager.get(&ih).is_some())
            {
                return Err(format!("{to} already holds it; nothing was moved"));
            }
            // The same checks a move inside an engine makes, before anything
            // stops: 4.4 renamed each file onto its destination unseen, so the
            // drain could overwrite another torrent's file of the same name in
            // the hoard folder.
            let plan = plan_move_checked(state, &t, std::path::Path::new(&dest_root));
            if let Some((_, why)) = plan.refusal() {
                return Err(format!("{why}; nothing was moved"));
            }
            if let (_, Some(why)) =
                named_at_destination(state, &t, &metainfo, std::path::Path::new(&dest_root))
            {
                return Err(format!("{why}; nothing was moved"));
            }
            // The torrent's own resume record, captured BEFORE it leaves the
            // engine: pieces, edited trackers, byte counters, seed time,
            // stopped state. 4.3 re-added the .torrent in seed mode instead,
            // which marked incomplete data complete, dropped tracker edits,
            // reset the counters and restarted a stopped torrent.
            // The files are there now: the disk they are on is the one to
            // compare with if they have to go back (`disk_is_gone`).
            t.note_data_vol_of_files();
            let original = src
                .manager
                .export_state(&ih)
                .ok_or("the source engine no longer holds it")?;
            let old_root = t.save_path.read().clone();
            let files = graduation_files(&t.meta, &old_root, &dest_root);
            if let Some((gone, _)) = lost_file(&t.meta, &files, &original) {
                return Err(absent(gone));
            }
            // The room for the WHOLE torrent, asked before it leaves its
            // engine: file by file, a disk that holds the first files and not
            // the last fails halfway, with half the torrent already moved.
            let needed = crate::jobs::bytes_to_copy(&files);
            if let Some(free) = crate::jobs::free_space_near(std::path::Path::new(&dest_root)) {
                if free < needed {
                    return Err(format!(
                        "{needed} bytes to copy, {free} free at {dest_root}; nothing was moved"
                    ));
                }
            }
            let mut carrying = p.clone();
            carrying["record"] = serde_json::to_value(&original).map_err(|e| e.to_string())?;
            carrying["files_present"] = plan.present_indices();
            {
                let store = match state.store.lock() {
                    Ok(s) => s,
                    Err(e) => e.into_inner(),
                };
                store
                    .set_job_params(&job.id, &carrying.to_string())
                    .map_err(|e| {
                        format!("cannot write down the torrent's record: {e}; nothing was moved")
                    })?;
            }
            (original, t, files, files_present(&carrying), false, None)
        }
        None => {
            let Some(original) = carried else {
                return Err("the source engine no longer holds it".into());
            };
            let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&metainfo)?;
            // The data sits under the renamed paths, not the .torrent's.
            meta.restore_renamed_files(&original.file_renames);
            let old_root = std::path::PathBuf::from(&original.save_path);
            let files = graduation_files(&meta, &old_root, &dest_root);
            tracing::warn!(hash = %hash, from = %from, to = %to,
                           "graduation interrupted after leaving its engine; finishing it");
            // Once the target holds it, only the store is left to do.
            let lost = if dst.manager.get(&ih).is_some() {
                None
            } else {
                lost_file(&meta, &files, &original).cloned()
            };
            let t = torrent_of(meta, &original);
            (original, t, files, files_present(&p), true, lost)
        }
    };
    let old_root = std::path::PathBuf::from(&original.save_path);
    let seeded = original.seed_secs;

    let _in_transit = InTransit::enter(state, &hash, &from, &transit);
    if !resumed {
        // Out of the engine first, KEEPING the data: moving files under a
        // running torrent is how a seed starts serving bytes that are no
        // longer there.
        src.manager
            .remove_torrent(&ih, true)
            .map_err(|e| format!("the source engine refused to release it: {e}"))?;
        src.announce_cache.forget(&ih);
    }
    #[cfg(test)]
    if STOP_AFTER_LEAVING_SOURCE.with(|c| c.replace(false)) {
        return Err("stopped where a crash would".into());
    }
    #[cfg(test)]
    for (path, bytes) in PLANT_AFTER_LEAVING_SOURCE.with(|c| c.take()) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    #[cfg(test)]
    meanwhile(&AFTER_LEAVING, state);

    // From here, any failure puts the files back and the torrent back in its
    // source engine, as it was. 4.3 had no way back: an error after the
    // removal left the torrent in no engine.
    type Places = (std::path::PathBuf, std::path::PathBuf);
    let put_back = |moved: &[Places], copied: &[Places], why: String| -> String {
        let mut problems = Vec::new();
        // What another torrent names there by now is no longer ours to remove.
        let (named, _) =
            named_at_destination(state, &transit, &metainfo, std::path::Path::new(&dest_root));
        // What a run before this one copied and this one has not come to yet.
        let earlier = files.iter().filter(|(from_path, to_path)| {
            resumed
                && from_path.exists()
                && destination_taken(from_path, to_path)
                && !copied.iter().any(|(_, c)| c == to_path)
                && !named.contains(to_path)
                && is_partial_copy_of(from_path, to_path)
        });
        // The original of a copy never left.
        for (_, to_path) in copied
            .iter()
            .filter(|(_, to_path)| !named.contains(to_path))
            .chain(earlier)
        {
            if let Err(e) = std::fs::remove_file(to_path) {
                tracing::warn!(file = %to_path.display(), error = %e, "a copy could not be removed");
            }
        }
        for (from_path, to_path) in moved.iter().rev() {
            if let Err(e) = carry_back(from_path, to_path, &original) {
                problems.push(format!("{}: {e}", to_path.display()));
            }
        }
        let back = as_it_is_now(state, &from, &original, problems.is_empty());
        match src.manager.import_state_bytes(&back, &metainfo) {
            Ok(_) if problems.is_empty() => {
                format!("{why}; rolled back, the torrent is in {from} as before")
            }
            Ok(_) => format!(
                "{why}; back in {from}, but these files did not move back: {} (it is stopped)",
                problems.join("; ")
            ),
            Err(e) => format!(
                "{why}; ROLLBACK FAILED, re-add it by hand at {}: {e}",
                old_root.display()
            ),
        }
    };

    let mut done: i64 = 0;
    // Interrupted after the target adopted it: only the store is left to do,
    // and the originals of what had been copied.
    let adopted = resumed && dst.manager.get(&ih).is_some();
    // Gone from the source, and copied with the original still there.
    let mut moved: Vec<Places> = Vec::new();
    let mut copied: Vec<Places> = Vec::new();
    if resumed && !adopted {
        // Moved before the interruption: they go back with the rest if this
        // run has to undo.
        moved = files
            .iter()
            .enumerate()
            .filter(|(i, (from_path, to_path))| {
                !from_path.exists()
                    && to_path.exists()
                    && present.as_ref().is_none_or(|p| p.contains(i))
            })
            .map(|(_, places)| places.clone())
            .collect();
    }
    let cancelling = || {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.job_cancelling(&job.id)
    };
    if let Some((from_path, to_path)) = &lost {
        let why = if cancelling() {
            "cancelled".to_string()
        } else {
            format!(
                "{} is lost: the torrent had data in it, and it is neither there nor at {}",
                from_path.display(),
                to_path.display()
            )
        };
        return Err(put_back(&moved, &copied, why));
    }
    let taken = |to: &std::path::Path| format!("{} already holds another file", to.display());
    if let (Some(to_path), false) = (
        stranger(&transit.meta, &files, &original, &present),
        adopted,
    ) {
        return Err(put_back(&moved, &copied, taken(to_path)));
    }
    // ⭐ Every copy is made before any original goes. A graduation used to
    // delete each original as soon as it was copied, on the strength of a
    // check made before the first one: a cross-seed added on these files
    // meanwhile lost them.
    let mut renames: Vec<Places> = Vec::new();
    let report = |done: i64| {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        crate::store::log_store("job_progress", store.job_progress(&job.id, done));
    };
    for (from_path, to_path) in files.iter().filter(|_| !adopted) {
        if !from_path.exists() {
            continue;
        }
        // A cancel is honoured between two files, and undone like a failure.
        if cancelling() {
            return Err(put_back(&moved, &copied, "cancelled".to_string()));
        }
        let size = std::fs::metadata(from_path).map(|m| m.len()).unwrap_or(0) as i64;
        // One path, or two names of one file: it is there already, and
        // neither name goes.
        if from_path == to_path || same_file(from_path, to_path) {
            done += size;
            report(done);
            continue;
        }
        // A destination that appeared is not ours to overwrite: give the move
        // up and put everything back. It can appear while the job was stopped
        // (`resumed`), and while this very run copies: the plan was checked
        // before the torrent left its engine. What an earlier run copied is
        // ours: whole, it is kept; cut short, it is copied again.
        if destination_taken(from_path, to_path) {
            if resumed && is_our_copy(from_path, to_path, true) {
                copied.push((from_path.clone(), to_path.clone()));
                done += size;
                report(done);
                continue;
            }
            if !(resumed && is_partial_copy_of(from_path, to_path)) {
                return Err(put_back(
                    &moved,
                    &copied,
                    format!("{} already holds another file", to_path.display()),
                ));
            }
            if let Err(e) = std::fs::remove_file(to_path) {
                return Err(put_back(
                    &moved,
                    &copied,
                    format!(
                        "{} holds a partial copy that cannot be removed: {e}",
                        to_path.display()
                    ),
                ));
            }
        }
        let made = match crate::jobs::plan(from_path, to_path) {
            Ok(crate::jobs::Plan::CopyThenDelete { .. }) => {
                crate::jobs::copy_keeping(from_path, to_path, allow)
            }
            Ok(_) => {
                renames.push((from_path.clone(), to_path.clone()));
                continue;
            }
            Err(e) => Err(e),
        };
        if let Err(e) = made {
            let why = if e.kind() == std::io::ErrorKind::AlreadyExists {
                format!("{} already holds another file", to_path.display())
            } else {
                format!("moving {}: {e}", from_path.display())
            };
            return Err(put_back(&moved, &copied, why));
        }
        copied.push((from_path.clone(), to_path.clone()));
        #[cfg(test)]
        meanwhile(&AFTER_FIRST_FILE, state);
        done += size;
        report(done);
    }

    // Finishing what an interrupted run had adopted: only an original that its
    // copy still equals may go. Read before the hold below, which an add waits
    // on for a bounded time only: whole files are compared.
    if adopted {
        copied = files
            .iter()
            .filter(|(from_path, to_path)| {
                destination_taken(from_path, to_path) && is_our_copy(from_path, to_path, true)
            })
            .cloned()
            .collect();
    }
    // From the last look at who reads the originals until they are gone, no
    // add gets in, at either end.
    let held = hold_both_ends(&transit, std::path::Path::new(&dest_root));
    let readers = read_by_another(state, &transit);
    if let (Some(why), false) = (&readers, adopted) {
        return Err(put_back(&moved, &copied, why.clone()));
    }
    // One added at the destination while the files were copied writes its own
    // bytes over ours: the originals stay.
    if !adopted {
        if let (_, Some(why)) =
            named_at_destination(state, &transit, &metainfo, std::path::Path::new(&dest_root))
        {
            return Err(put_back(&moved, &copied, why));
        }
    }
    // Looked at again: it may have appeared while the files were copied.
    if let (Some(to_path), false) = (
        stranger(&transit.meta, &files, &original, &present),
        adopted,
    ) {
        return Err(put_back(&moved, &copied, taken(to_path)));
    }
    for (from_path, to_path) in &renames {
        if cancelling() {
            return Err(put_back(&moved, &copied, "cancelled".to_string()));
        }
        let size = std::fs::metadata(from_path).map(|m| m.len()).unwrap_or(0) as i64;
        let made = to_path
            .parent()
            .map(std::fs::create_dir_all)
            .unwrap_or(Ok(()))
            .and_then(|_| {
                if destination_taken(from_path, to_path) {
                    return Err(std::io::ErrorKind::AlreadyExists.into());
                }
                move_without_replacing(from_path, to_path)
            });
        if let Err(e) = made {
            let why = if e.kind() == std::io::ErrorKind::AlreadyExists {
                format!("{} already holds another file", to_path.display())
            } else {
                format!("moving {}: {e}", from_path.display())
            };
            return Err(put_back(&moved, &copied, why));
        }
        moved.push((from_path.clone(), to_path.clone()));
        #[cfg(test)]
        meanwhile(&AFTER_FIRST_FILE, state);
        done += size;
        report(done);
    }

    let mut record = original.clone();
    record.save_path = dest_root.clone();
    if !adopted {
        #[cfg(test)]
        if REFUSE_ADOPTION.with(|c| c.replace(false)) {
            return Err(put_back(
                &moved,
                &copied,
                "the target engine refused it: refused by the test".into(),
            ));
        }
        if let Err(e) = dst.manager.import_state_bytes(&record, &metainfo) {
            return Err(put_back(
                &moved,
                &copied,
                format!("the target engine refused it: {e}"),
            ));
        }
    }
    if dst.manager.get(&ih).is_none() {
        return Err(put_back(
            &moved,
            &copied,
            "the target engine accepted it and does not hold it".into(),
        ));
    }
    // The target reads the new files from here on: the originals of what was
    // copied go, unless another torrent took to them while the job of an
    // adopted one was stopped.
    if adopted && readers.is_some() {
        copied.clear();
    }
    for (from_path, _) in &copied {
        if let Err(e) = std::fs::remove_file(from_path) {
            tracing::warn!(file = %from_path.display(), error = %e, "graduated, but the original could not be removed");
        }
    }
    drop(held);
    {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        // A refusal fails the job, which can be resumed: "only the store is
        // left to do" is exactly what a resumed job starts from.
        store
            .set_session(&hash, &from, &to)
            .map_err(|e| format!("the store refused the new engine: {e}"))?;
        // The payload MOVED. Forgetting this leaves the row pointing at the
        // directory the bytes left.
        store
            .set_save_path_in(&hash, &to, &dest_root)
            .map_err(|e| format!("the store refused the new save path: {e}"))?;
        if !category.is_empty() {
            // The row moved to `to` a few lines up; the category belongs to that
            // copy and to no other.
            store
                .set_category_in(&hash, &to, &category)
                .map_err(|e| format!("the store refused the category: {e}"))?;
        }
    }
    {
        // Done: the job no longer needs its copy of the record.
        let mut finished = p.clone();
        if let Some(m) = finished.as_object_mut() {
            m.remove("record");
            m.remove("files_present");
        }
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        crate::store::log_store(
            "set_job_params",
            store.set_job_params(&job.id, &finished.to_string()),
        );
    }
    tracing::info!(hash = %hash, from = %from, to = %to, moved_bytes = done, seed_secs = seeded,
                   "graduated");
    // What the files left behind, as a move inside an engine does: their
    // subfolders, and the torrent's own folder.
    let rels: Vec<std::path::PathBuf> = files
        .iter()
        .filter_map(|(from, _)| from.strip_prefix(&old_root).ok().map(|r| r.to_path_buf()))
        .collect();
    prune_left_dirs(
        &old_root,
        std::path::Path::new(&dest_root),
        files.iter().map(|(from, _)| from.as_path()),
        own_folder_of(&old_root, &rels).is_some(),
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Moving a torrent's data inside its engine
// ---------------------------------------------------------------------------

/// One file of a planned move.
#[derive(Debug, Clone)]
pub struct MoveFile {
    pub from: std::path::PathBuf,
    pub to: std::path::PathBuf,
    pub size: u64,
    /// On disk at the source. A file never downloaded has nothing to move.
    pub present: bool,
    /// Same filesystem: a rename, instant, and a hardlink survives it.
    pub rename: bool,
    /// Needs a copy AND has another name on disk: the copy breaks the link.
    pub hardlinked: bool,
}

/// Everything a move will do, worked out before anything is touched.
#[derive(Debug, Clone)]
pub struct MovePlan {
    pub old_root: std::path::PathBuf,
    pub new_root: std::path::PathBuf,
    pub files: Vec<MoveFile>,
    /// A path from the metainfo that is not a plain relative path (`..`, an
    /// absolute component). Joined onto a root it points OUTSIDE it, so a
    /// move would rename or delete a file that is not this torrent's.
    pub unsafe_path: Option<String>,
    /// Another torrent reads one of these same files. Renaming it away would
    /// leave that torrent serving bytes that are no longer there.
    pub shared_with: Vec<String>,
    /// Files already at the destination. `rename(2)` replaces its target
    /// without a word, so moving onto them would destroy whatever they are --
    /// another torrent's file, most likely, under the same name.
    pub occupied: Vec<String>,
    /// `old_root` is the folder this torrent was given for itself (see
    /// `own_folder`), not a category folder it shares: once the move has
    /// emptied it, it goes too.
    pub old_root_is_own: bool,
}

impl MovePlan {
    pub fn is_noop(&self) -> bool {
        self.old_root == self.new_root
    }
    /// Why this move must not run at all, whatever the operator agrees to.
    pub fn refusal(&self) -> Option<(&'static str, String)> {
        if let Some(p) = &self.unsafe_path {
            return Some((
                "unsafe_path",
                format!("the torrent names a file outside its folder ({p}); refusing to move it"),
            ));
        }
        if !self.shared_with.is_empty() {
            return Some(("shared", format!(
                "{} other torrent(s) read the same files ({}); moving them would leave those serving nothing",
                self.shared_with.len(),
                self.shared_with.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
            )));
        }
        if !self.occupied.is_empty() {
            return Some(("destination_taken", format!(
                "{} file(s) already exist at the destination ({}); moving onto them would overwrite them",
                self.occupied.len(),
                self.occupied.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
            )));
        }
        None
    }
    fn present(&self) -> impl Iterator<Item = &MoveFile> {
        self.files.iter().filter(|f| f.present)
    }
    /// The first file `t` has data in that is neither here nor at the
    /// destination: the job refuses the move (`lost_file`), so the drain does
    /// not queue it.
    pub fn gone(&self, t: &typhon_engine::torrent::meta::TorrentState) -> Option<&std::path::Path> {
        self.files
            .iter()
            .enumerate()
            .find(|(i, f)| !f.present && f.size > 0 && !f.to.exists() && holds_data_in(t, *i))
            .map(|(_, f)| f.from.as_path())
    }
    /// `present`, as a job writes it down: the indices of the files.
    fn present_indices(&self) -> serde_json::Value {
        let present = self.files.iter().enumerate().filter(|(_, f)| f.present);
        serde_json::json!(present.map(|(i, _)| i).collect::<Vec<_>>())
    }
    pub fn copy_bytes(&self) -> u64 {
        self.present().filter(|f| !f.rename).map(|f| f.size).sum()
    }
    pub fn hardlinked(&self) -> (usize, u64) {
        let h: Vec<&MoveFile> = self.present().filter(|f| f.hardlinked).collect();
        (h.len(), h.iter().map(|f| f.size).sum())
    }
    /// What the preview route and a refusal both show.
    pub fn summary(&self) -> serde_json::Value {
        let (hl_files, hl_bytes) = self.hardlinked();
        let free = crate::jobs::free_space_near(&self.new_root);
        let copy = self.copy_bytes();
        serde_json::json!({
            "from": self.old_root.display().to_string(),
            "to": self.new_root.display().to_string(),
            "files": self.files.len(),
            "bytes": self.files.iter().map(|f| f.size).sum::<u64>(),
            "missing_files": self.files.iter().filter(|f| !f.present).count(),
            "rename_files": self.present().filter(|f| f.rename).count(),
            "copy_files": self.present().filter(|f| !f.rename).count(),
            "copy_bytes": copy,
            "hardlinked_files": hl_files,
            "hardlinked_bytes": hl_bytes,
            "free_bytes": free,
            "enough_space": free.map(|f| f >= copy).unwrap_or(true),
            "unsafe_path": self.unsafe_path,
            "shared_with": self.shared_with,
            "occupied": self.occupied,
        })
    }
}

/// The paths of `t`'s files below its save path, as the engine reads them.
fn rel_paths(t: &typhon_engine::torrent::meta::TorrentState) -> Vec<std::path::PathBuf> {
    t.meta.disk_rels()
}

/// Above this many torrents the shared-file scan is split across threads.
#[cfg(not(test))]
const SHARED_SCAN_PARALLEL_FROM: usize = 20_000;
/// Zero under test, so the move tests go through the slices and their merge.
#[cfg(test)]
const SHARED_SCAN_PARALLEL_FROM: usize = 0;

/// The first component every one of `t`'s paths starts with, relative to its
/// save path: its folder for a multi-file torrent, its file for a single one.
/// None when that is not one thing (a torrent whose files were renamed into
/// different folders): no scan is then narrowed by it.
fn top_entry(t: &typhon_engine::torrent::meta::TorrentState) -> Option<std::ffi::OsString> {
    t.meta.common_root()
}

/// Only plain names: no `..`, no root, no prefix, no `.`.
fn is_plain_relative(p: &std::path::Path) -> bool {
    p.components().count() > 0
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Plan moving `t`'s files to `new_root`, and find the torrents of any engine
/// that read one of the same files.
///
/// Every operation of a move is PER FILE, on the files this torrent names:
/// nothing is copied or deleted by directory. A single file sitting directly
/// in a category folder among other torrents' files moves alone; the folder,
/// and everything else in it, stays.
pub fn plan_move_checked(
    state: &AppState,
    t: &typhon_engine::torrent::meta::TorrentState,
    new_root: &std::path::Path,
) -> MovePlan {
    let mut plan = plan_move(t, new_root);
    if plan.unsafe_path.is_some() {
        return plan;
    }
    let mine: std::collections::HashSet<std::path::PathBuf> =
        plan.files.iter().map(|f| f.from.clone()).collect();
    // This torrent's copy in another engine counts: seeded from the same path
    // (POST /copy), it would be left serving files moved out from under it.
    let (hashes, _) = scan_shared(state, t, &plan.old_root, &mine, false);
    plan.shared_with = hashes;
    plan
}

/// The files of `t` that another torrent -- in any engine -- reads too.
///
/// What a deletion must leave on disk: two torrents pointed at one path (a
/// cross-seed, an upload seeded from the files it was made from) read the same
/// bytes, and deleting them with the first torrent leaves the other one
/// announcing an empty folder, complete by its own account.
///
/// A copy of `t` in another engine counts as another torrent: it reads the
/// same files only if it points at the same path. One seeded from a payload of
/// its own (a race grab the *arr also fetched into the hoard) reads none of
/// these, and keeping them for it is how /race filled with orphans.
pub fn files_read_by_others(
    state: &AppState,
    t: &typhon_engine::torrent::meta::TorrentState,
) -> std::collections::HashSet<std::path::PathBuf> {
    let root = t.save_path.read().clone();
    let mine: std::collections::HashSet<std::path::PathBuf> =
        rel_paths(t).into_iter().map(|p| root.join(p)).collect();
    scan_shared(state, t, &root, &mine, false).1
}

/// `files_read_by_others`, not counting the copies of `t` in other engines:
/// for a removal that takes every copy at once.
pub fn files_read_by_other_hashes(
    state: &AppState,
    t: &typhon_engine::torrent::meta::TorrentState,
) -> std::collections::HashSet<std::path::PathBuf> {
    let root = t.save_path.read().clone();
    let mine: std::collections::HashSet<std::path::PathBuf> =
        rel_paths(t).into_iter().map(|p| root.join(p)).collect();
    scan_shared(state, t, &root, &mine, true).1
}

/// Every other torrent that reads one of `mine` (files of `t`, under `root`),
/// and which of those files they read. `skip_copies` leaves out the copies of
/// `t` held by other engines; `t` itself is always left out.
fn scan_shared(
    state: &AppState,
    t: &typhon_engine::torrent::meta::TorrentState,
    root: &std::path::Path,
    mine: &std::collections::HashSet<std::path::PathBuf>,
    skip_copies: bool,
) -> (Vec<String>, std::collections::HashSet<std::path::PathBuf>) {
    let skip = |other: &typhon_engine::torrent::meta::TorrentState| {
        std::ptr::eq(other, t) || (skip_copies && other.meta.info_hash == t.meta.info_hash)
    };
    // Compared by `path_key` (case-folded on Windows), answered with the
    // caller's own spelling of each path: the caller looks its files up in
    // what comes back.
    let by_key: std::collections::HashMap<std::path::PathBuf, &std::path::PathBuf> = mine
        .iter()
        .map(|p| (crate::pathclaim::path_key(p), p))
        .collect();
    let keys: std::collections::HashSet<std::path::PathBuf> = by_key.keys().cloned().collect();
    let mut hashes: Vec<String> = Vec::new();
    let mut files: std::collections::HashSet<std::path::PathBuf> = std::collections::HashSet::new();
    let top = top_entry(t);
    for (other, hit) in scan_claims(state, root, top.as_deref(), &keys, &skip) {
        let h = typhon_engine::torrent::hex_encode(&other.meta.info_hash);
        if !hashes.contains(&h) {
            hashes.push(h);
        }
        files.extend(hit.into_iter().filter_map(|(p, _)| {
            by_key
                .get(&crate::pathclaim::path_key(&p))
                .map(|m| (*m).clone())
        }));
    }
    (hashes, files)
}

/// Every torrent of every engine that names one of `mine` -- absolute paths
/// under the save path `root`, whose first component under it is `my_top` --
/// with each file it names and the size IT expects there. `skip` leaves
/// torrents out.
///
/// The same lookup serves a move, a deletion, and an add checking whether its
/// paths are already somebody's (`pathclaim`). On Windows `mine` holds
/// `pathclaim::path_key`s, so a name differing only by case still matches.
///
/// The candidates come from the store's `save_path` index rather than a walk
/// of every engine: the walk cost ~190 ms per add at a million torrents,
/// measured on a copy of production. A torrent can only name one of our
/// files if its save path is an ancestor of our root (or our root itself) or
/// lies under it -- and that holds whichever way the store spells the path:
/// for most torrents the engine's save path, for an Internet Archive item its
/// root. Each candidate is then checked against the engine's live paths.
/// `scan_claims_full` is the walk, kept under test to hold the two to the
/// same answer.
///
/// A torrent saved by another path to the same folder (a link, a second mount)
/// shares no text with ours: it is looked up by name instead
/// (`pathclaim::Aliases`), one index seek per distinct name of our files.
// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
pub fn scan_claims(
    state: &AppState,
    root: &std::path::Path,
    my_top: Option<&std::ffi::OsStr>,
    mine: &std::collections::HashSet<std::path::PathBuf>,
    skip: &(dyn Fn(&typhon_engine::torrent::meta::TorrentState) -> bool + Sync),
) -> Vec<(
    Arc<typhon_engine::torrent::meta::TorrentState>,
    Vec<(std::path::PathBuf, u64)>,
)> {
    let my_root = match my_top {
        Some(t) => root.join(t),
        None => root.to_path_buf(),
    };
    let (rows, in_transit) = {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        let rows = match (my_top, store.claim_index_ready()) {
            // A torrent saved at one of our ancestors can only name our files
            // if its own top-level entry is the next component of our path
            // below it -- or the one its store row spells in its path (the
            // Internet Archive layout puts the entry in the row's save path,
            // so a row at `.../lib` may belong to a torrent named `lib`) --
            // or if it was renamed, or has no single entry. Asked of the
            // index, a flat folder of a hundred thousand files costs the one
            // file of our name instead of all of them.
            (Some(_), true) => {
                let exact: Vec<(String, Option<Vec<String>>)> = my_root
                    .ancestors()
                    .map(|a| {
                        let tops = (a != my_root).then(|| {
                            let mut tops: Vec<String> = Vec::new();
                            if let Some(next) = my_root
                                .strip_prefix(a)
                                .ok()
                                .and_then(|r| r.components().next())
                            {
                                tops.push(next.as_os_str().to_string_lossy().into_owned());
                            }
                            if let Some(own) = a.file_name() {
                                tops.push(own.to_string_lossy().into_owned());
                            }
                            tops
                        });
                        (a.to_string_lossy().into_owned(), tops)
                    })
                    .collect();
                store.rows_by_claim(
                    &exact,
                    &my_root.to_string_lossy(),
                    std::path::MAIN_SEPARATOR,
                )
            }
            _ => {
                let exact: Vec<String> = my_root
                    .ancestors()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                store.rows_by_save_path(
                    &exact,
                    &my_root.to_string_lossy(),
                    std::path::MAIN_SEPARATOR,
                )
            }
        };
        (rows, store.torrents_in_transit())
    };
    let rows = match rows {
        Ok(r) => r,
        Err(e) => {
            // A store that cannot answer must not read as "nobody holds these
            // files": that is the overwrite this check exists for.
            tracing::warn!("path claim: store lookup failed ({e}), walking every torrent instead");
            return scan_claims_walk(state, root, my_top, mine, skip);
        }
    };
    let aliases = crate::pathclaim::Aliases::new(root, mine);
    let mut rows = rows;
    match rows_by_alias(state, &aliases) {
        Ok(more) => rows.extend(more),
        Err(e) => {
            tracing::warn!("path claim: store lookup failed ({e}), walking every torrent instead");
            return scan_claims_walk(state, root, my_top, mine, skip);
        }
    }
    let mut out = Vec::new();
    let mut seen: std::collections::HashSet<(String, [u8; 20])> = std::collections::HashSet::new();
    let mut candidates: Vec<(String, [u8; 20])> = rows
        .into_iter()
        .filter_map(|(hash, session)| Some((session, crate::store::hex20(&hash)?)))
        .collect();
    if my_top.is_some() {
        // The index lists a torrent under the entry its .torrent gives; one
        // whose files were renamed may sit under another, so those are always
        // looked at (`claim_of` still tests their save path first).
        for ih in typhon_engine::torrent::meta::ever_renamed() {
            for e in state.engines.engines() {
                if e.manager.get(&ih).is_some() {
                    candidates.push((e.id.clone(), ih));
                }
            }
        }
    }
    for (session, ih) in candidates {
        let Some(engine) = state.engines.get(&session) else {
            continue;
        };
        let Some(other) = engine.manager.get(&ih) else {
            continue;
        };
        if !seen.insert((session, ih)) {
            continue;
        }
        if let Some(hit) = claim_or_alias(&other, root, my_top, mine, skip, &aliases) {
            out.push((other, hit));
        }
    }
    out.extend(claims_in_transit(
        in_transit, root, my_top, mine, skip, &aliases,
    ));
    out
}

/// (info_hash, session) of the torrents that may name our files by another
/// path to their folder. Names are asked a few hundred at a time, so a torrent
/// of many files does not keep the store from everyone else.
///
/// Until the boot pass has indexed the names, the engines are walked instead:
/// one name compared per torrent, in memory.
fn rows_by_alias(
    state: &AppState,
    aliases: &crate::pathclaim::Aliases<'_>,
) -> anyhow::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    let names: Vec<_> = aliases.names().iter().collect();
    for some in names.chunks(256) {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        if !store.claim_index_ready() {
            drop(store);
            for e in state.engines.engines() {
                for t in e.manager.all() {
                    if aliases.may_reach(&t) {
                        let h = typhon_engine::torrent::hex_encode(&t.info_hash);
                        out.push((h, e.id.clone()));
                    }
                }
            }
            return Ok(out);
        }
        for name in some {
            out.extend(store.rows_by_top(&name.to_string_lossy())?);
        }
    }
    Ok(out)
}

/// `claim_of`, then the same question for a torrent saved by another path to
/// our folder.
fn claim_or_alias(
    other: &typhon_engine::torrent::meta::TorrentState,
    root: &std::path::Path,
    my_top: Option<&std::ffi::OsStr>,
    mine: &std::collections::HashSet<std::path::PathBuf>,
    skip: &(dyn Fn(&typhon_engine::torrent::meta::TorrentState) -> bool + Sync),
    aliases: &crate::pathclaim::Aliases<'_>,
) -> Option<Vec<(std::path::PathBuf, u64)>> {
    if skip(other) {
        return None;
    }
    claim_of(other, root, my_top, mine, skip).or_else(|| aliases.claim(other))
}

/// The same question to the torrents a move has taken out of their engine.
// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
fn claims_in_transit(
    in_transit: Vec<Arc<typhon_engine::torrent::meta::TorrentState>>,
    root: &std::path::Path,
    my_top: Option<&std::ffi::OsStr>,
    mine: &std::collections::HashSet<std::path::PathBuf>,
    skip: &(dyn Fn(&typhon_engine::torrent::meta::TorrentState) -> bool + Sync),
    aliases: &crate::pathclaim::Aliases<'_>,
) -> Vec<(
    Arc<typhon_engine::torrent::meta::TorrentState>,
    Vec<(std::path::PathBuf, u64)>,
)> {
    in_transit
        .into_iter()
        .filter_map(|t| {
            let hit = claim_or_alias(&t, root, my_top, mine, skip, aliases)?;
            Some((t, hit))
        })
        .collect()
}

/// The files of `mine` that `other` names, with the size it expects, or None.
/// `root`/`my_top` as in `scan_claims`: a prefix test first, the file list
/// only for a torrent on the same branch.
pub(crate) fn claim_of(
    other: &typhon_engine::torrent::meta::TorrentState,
    root: &std::path::Path,
    my_top: Option<&std::ffi::OsStr>,
    mine: &std::collections::HashSet<std::path::PathBuf>,
    skip: &(dyn Fn(&typhon_engine::torrent::meta::TorrentState) -> bool + Sync),
) -> Option<Vec<(std::path::PathBuf, u64)>> {
    if skip(other) {
        return None;
    }
    // Only a torrent whose save path is on the same branch can name the same
    // files: a prefix test first, the file list only then. Read in place: a
    // PathBuf clone per torrent would be an allocation for the ones that fail.
    let r = {
        let r = other.save_path.read();
        if !(crate::pathclaim::path_starts_with(root, &r)
            || crate::pathclaim::path_starts_with(&r, root))
        {
            return None;
        }
        // Same folder, different top-level entry: no file can be shared, since
        // every path of each starts with its own entry.
        if crate::pathclaim::path_starts_with(&r, root)
            && crate::pathclaim::path_starts_with(root, &r)
        {
            if let (Some(a), Some(b)) = (my_top, top_entry(other)) {
                if !crate::pathclaim::name_eq(a, &b) {
                    return None;
                }
            }
        }
        r.clone()
    };
    let hit: Vec<(std::path::PathBuf, u64)> = rel_paths(other)
        .into_iter()
        .zip(other.meta.files.iter().map(|f| f.length))
        .map(|(p, len)| (r.join(p), len))
        .filter(|(p, _)| mine.contains(&crate::pathclaim::path_key(p)))
        .collect();
    if hit.is_empty() {
        None
    } else {
        Some(hit)
    }
}

/// `scan_claims` by walking every torrent of every engine: the reference the
/// tests hold the lookup to.
#[cfg(test)]
// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
pub fn scan_claims_full(
    state: &AppState,
    root: &std::path::Path,
    my_top: Option<&std::ffi::OsStr>,
    mine: &std::collections::HashSet<std::path::PathBuf>,
    skip: &(dyn Fn(&typhon_engine::torrent::meta::TorrentState) -> bool + Sync),
) -> Vec<(
    Arc<typhon_engine::torrent::meta::TorrentState>,
    Vec<(std::path::PathBuf, u64)>,
)> {
    scan_claims_walk(state, root, my_top, mine, skip)
}

/// Every torrent of every engine, checked one by one: what `scan_claims`
/// falls back on when the store cannot answer.
// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
fn scan_claims_walk(
    state: &AppState,
    root: &std::path::Path,
    my_top: Option<&std::ffi::OsStr>,
    mine: &std::collections::HashSet<std::path::PathBuf>,
    skip: &(dyn Fn(&typhon_engine::torrent::meta::TorrentState) -> bool + Sync),
) -> Vec<(
    Arc<typhon_engine::torrent::meta::TorrentState>,
    Vec<(std::path::PathBuf, u64)>,
)> {
    let aliases = crate::pathclaim::Aliases::new(root, mine);
    let shared_by = |other: &typhon_engine::torrent::meta::TorrentState| {
        claim_or_alias(other, root, my_top, mine, skip, &aliases)
    };
    let pair = |o: &std::sync::Arc<typhon_engine::torrent::meta::TorrentState>| {
        shared_by(o).map(|files| (o.clone(), files))
    };
    let mut out: Vec<(
        Arc<typhon_engine::torrent::meta::TorrentState>,
        Vec<(std::path::PathBuf, u64)>,
    )> = Vec::new();
    // Over every torrent of every engine, in slices on their own threads: the
    // prefix test alone is a second per move at a million torrents, and a
    // move of a hundred torrents runs it a hundred times.
    for engine in state.engines.engines().iter() {
        let all = engine.manager.all();
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 16);
        // `!(FROM..).contains(&n)` is `n < FROM`, written so it stays a real test when
        // FROM is 0 (under test) instead of a comparison clippy sees as always false.
        let found: Vec<
            Vec<(
                Arc<typhon_engine::torrent::meta::TorrentState>,
                Vec<(std::path::PathBuf, u64)>,
            )>,
        > = if threads == 1 || !(SHARED_SCAN_PARALLEL_FROM..).contains(&all.len()) {
            vec![all.iter().filter_map(pair).collect()]
        } else {
            let per = all.len().div_ceil(threads).max(1);
            std::thread::scope(|sc| {
                let pair = &pair;
                let handles: Vec<_> = all
                    .chunks(per)
                    .map(|slice| {
                        sc.spawn(move || slice.iter().filter_map(pair).collect::<Vec<_>>())
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("shared-file scan slice"))
                    .collect()
            })
        };
        out.extend(found.into_iter().flatten());
    }
    let in_transit = {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.torrents_in_transit()
    };
    out.extend(claims_in_transit(
        in_transit, root, my_top, mine, skip, &aliases,
    ));
    out
}

/// The folder `root` is when a single-file torrent was put in one of its
/// own: `<category>/<name>/<name>.mkv`, the folder named after the file, with
/// or without its extension. `None` for a file sitting directly in a shared
/// folder, and for a multi-file torrent, whose own folder is already part of
/// its paths.
pub fn own_folder(
    t: &typhon_engine::torrent::meta::TorrentState,
    root: &std::path::Path,
) -> Option<std::ffi::OsString> {
    if t.meta.files.len() != 1 {
        return None;
    }
    own_folder_of(root, &[t.meta.disk_rel(0)])
}

/// `own_folder` from the files' paths below `root`.
fn own_folder_of(
    root: &std::path::Path,
    rels: &[std::path::PathBuf],
) -> Option<std::ffi::OsString> {
    let [rel] = rels else {
        return None;
    };
    if rel.components().count() != 1 {
        return None;
    }
    let folder = root.file_name()?;
    (Some(folder) == rel.file_name() || Some(folder) == rel.file_stem())
        .then(|| folder.to_os_string())
}

/// Where a move to the category folder `category_root` puts `t`: in that
/// folder, or in a folder of its own there if it has one now. Moved to the
/// bare category folder, the file lost its folder and landed among the others.
pub fn category_destination(
    t: &typhon_engine::torrent::meta::TorrentState,
    category_root: &std::path::Path,
) -> std::path::PathBuf {
    let old_root = t.save_path.read().clone();
    match own_folder(t, &old_root) {
        Some(folder) => category_root.join(folder),
        None => category_root.to_path_buf(),
    }
}

/// Plan moving `t`'s files from where it reads them to `new_root`.
pub fn plan_move(
    t: &typhon_engine::torrent::meta::TorrentState,
    new_root: &std::path::Path,
) -> MovePlan {
    let old_root = t.save_path.read().clone();
    let unsafe_path = rel_paths(t)
        .into_iter()
        .find(|p| !is_plain_relative(p))
        .map(|p| p.display().to_string());
    let files: Vec<MoveFile> = t
        .meta
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let rel = t.meta.disk_rel(i);
            let from = old_root.join(&rel);
            let to = new_root.join(&rel);
            let meta = std::fs::metadata(&from).ok();
            let present = meta.is_some();
            #[cfg(test)]
            let forced_copy = crate::jobs::FORCE_COPY.with(|c| c.get());
            #[cfg(not(test))]
            let forced_copy = false;
            let rename = present && !forced_copy && crate::jobs::same_filesystem(&from, &to);
            let hardlinked = present && !rename && crate::jobs::link_count(&from) > 1;
            MoveFile {
                size: meta.map(|m| m.len()).unwrap_or(f.length),
                from,
                to,
                present,
                rename,
                hardlinked,
            }
        })
        .collect();
    // What sits at the place of a file never downloaded is not this torrent's
    // either: it would be taken for it, then written over piece by piece. Not
    // so when none of its files are here: the data was put there by hand, and
    // the torrent is being told.
    let some_here = files.iter().any(|f| f.present);
    let occupied = files
        .iter()
        .enumerate()
        .filter(|(_, f)| f.from != f.to && f.to.exists() && !same_file(&f.from, &f.to))
        .filter(|(i, f)| f.present || (some_here && f.size > 0 && !holds_data_in(t, *i)))
        .map(|(_, f)| f.to.display().to_string())
        .collect();
    let old_root_is_own = own_folder(t, &old_root).is_some();
    MovePlan {
        old_root,
        new_root: new_root.to_path_buf(),
        files,
        unsafe_path,
        shared_with: Vec::new(),
        occupied,
        old_root_is_own,
    }
}

/// Whether `t` has a piece that overlaps its file `index`. No picker is a
/// torrent loaded whole: it has them all.
fn holds_data_in(t: &typhon_engine::torrent::meta::TorrentState, index: usize) -> bool {
    let Some(picker) = t.picker.get() else {
        return true;
    };
    let (f, pl) = (&t.meta.files[index], u64::from(t.meta.piece_length));
    let picker = picker.lock().unwrap_or_else(|e| e.into_inner());
    (f.offset / pl..(f.offset + f.length).div_ceil(pl)).any(|i| picker.has_piece(i as u32))
}

/// Something that is not this torrent's own file is at `to`: a file, a
/// directory or a dangling link (`symlink_metadata`, which does not follow it).
/// Two names of one file are not "taken".
fn destination_taken(from: &std::path::Path, to: &std::path::Path) -> bool {
    from != to && std::fs::symlink_metadata(to).is_ok() && !same_file(from, to)
}

/// Is `to` a regular file that is the start of `from`: what an earlier run of
/// this very copy leaves when it is killed. Anything else is another file.
fn is_partial_copy_of(from: &std::path::Path, to: &std::path::Path) -> bool {
    std::fs::symlink_metadata(to).is_ok_and(|m| m.is_file()) && is_our_copy(from, to, false)
}

/// Why a copy into `to` failed, worded the same on every platform: an
/// exclusive create that finds a file is `AlreadyExists` (EEXIST on Unix,
/// ERROR_FILE_EXISTS or ERROR_ALREADY_EXISTS on Windows), whose OS text differs.
fn copy_failure(from: &std::path::Path, to: &std::path::Path, e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::AlreadyExists {
        return format!(
            "{} already holds another file; the copies were removed, nothing moved",
            to.display()
        );
    }
    format!(
        "copying {}: {e}; the copies were removed, nothing moved",
        from.display()
    )
}

/// Move `from` to `to` without ever replacing something already at `to`:
/// a hard link fails with `AlreadyExists` where `rename` would overwrite, then
/// the source name goes. A filesystem that cannot link (FAT, some shares) falls
/// back to a fresh look and a plain rename.
fn move_without_replacing(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    if from != to && same_file(from, to) {
        return Ok(());
    }
    match std::fs::hard_link(from, to) {
        Ok(()) => {
            if let Err(e) = std::fs::remove_file(from) {
                // Never two names left behind, and never the source lost.
                let _ = std::fs::remove_file(to);
                return Err(e);
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(e),
        Err(_) => {
            if destination_taken(from, to) {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
    }
}

/// Files written on this thread after the last look at a destination and
/// before the action on it: what another torrent adds in that gap.
#[cfg(test)]
fn plant_after_check() {
    for (path, bytes) in PLANT_AFTER_CHECK.with(|c| c.take()) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
}

/// Two names of one file: renaming one onto the other loses nothing.
fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(a), std::fs::metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        // Two hardlinks canonicalize to two paths: the volume and file index
        // are what say they are one file, as `(dev, ino)` does above.
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(x), Ok(y)) if x == y => true,
            (Ok(x), Ok(y)) => matches!(
                (crate::platform::file_id(&x), crate::platform::file_id(&y)),
                (Some(i), Some(j)) if i.volume == j.volume && i.index == j.index
            ),
            _ => false,
        }
    }
}

/// Whether a job may take `hash` to `save_path`: only a folder under a download
/// root. Every move and graduation job is created through `queue_move` or
/// `queue_graduation_allowing`, so a folder cannot enter the engines' save
/// path table (which the roots rule reads) by a job either.
fn destination_allowed(state: &AppState, hash: &str, save_path: &str) -> bool {
    match crate::pathroots::confine_save_path(state, save_path) {
        Ok(()) => true,
        Err(why) => {
            tracing::warn!(hash = %hash, "move not queued: {why}");
            false
        }
    }
}

/// Queue moving a torrent's data to `save_path` without leaving its engine.
// Every argument is a distinct input the caller already holds; a parameter struct would only move the list.
#[allow(clippy::too_many_arguments)]
pub fn queue_move(
    state: &AppState,
    hash: &str,
    name: &str,
    engine: &str,
    category: &str,
    save_path: &str,
    allow_breaking_hardlinks: bool,
    total_bytes: i64,
) -> Option<String> {
    if !destination_allowed(state, hash, save_path) {
        return None;
    }
    let params = serde_json::json!({
        "name": name,
        "target": save_path,
        "engine": engine,
        "category": category,
        "save_path": save_path,
        "allow_breaking_hardlinks": allow_breaking_hardlinks,
    })
    .to_string();
    let store = match state.store.lock() {
        Ok(s) => s,
        Err(e) => e.into_inner(),
    };
    // One move at a time per torrent, whichever kind: a graduation and a move
    // of the same files racing each other is how both end up half-done.
    if store.job_pending_for("move_data", hash) || store.job_pending_for("graduate", hash) {
        return None;
    }
    store
        .create_job("move_data", hash, &params, total_bytes)
        .ok()
}

/// Put a torrent back where it was after a move that could not finish.
///
/// Undo the renames, drop the copies, re-add at the old root. Every step is
/// attempted even if one fails: a partial undo still leaves less to repair by
/// hand than none.
fn roll_back(
    state: &AppState,
    engine: &crate::engines::Engine,
    metainfo: &[u8],
    original: &typhon_engine::torrent::fastresume::ResumeData,
    renamed: &[(std::path::PathBuf, std::path::PathBuf)],
    copied: &[std::path::PathBuf],
) -> String {
    let old_root = std::path::Path::new(&original.save_path);
    let mut problems = Vec::new();
    for (from, to) in renamed.iter().rev() {
        if let Err(e) = carry_back(from, to, original) {
            problems.push(format!("could not put {} back: {e}", from.display()));
        }
    }
    for c in copied {
        let _ = std::fs::remove_file(c);
    }
    let back = as_it_is_now(state, &engine.id, original, problems.is_empty());
    if let Err(e) = engine.manager.import_state_bytes(&back, metainfo) {
        problems.push(format!(
            "could not re-add it at {}: {e}",
            old_root.display()
        ));
    }
    if problems.is_empty() {
        "rolled back: the torrent is where it was".into()
    } else {
        format!("ROLLBACK INCOMPLETE: {}", problems.join("; "))
    }
}

/// Move a torrent's data to another directory of the SAME engine.
///
/// The Go daemon did this for "Move to category"; the Rust port answered the
/// same request with a relabel and a 200, so for weeks a move changed the
/// label and left every byte where it was.
///
/// Order matters, and it is chosen so the torrent never serves bytes that are
/// not there:
///  1. files on ANOTHER filesystem are copied while the torrent keeps seeding
///     from the originals -- that is the long part, and nothing stops for it;
///  2. the torrent leaves the engine (data kept), same-filesystem files are
///     renamed, and its own resume record is re-imported at the new root --
///     pieces, edited trackers, counters, seed time and stopped state with it.
///     4.4 re-added the .torrent in seed mode instead, which marked an
///     incomplete torrent complete and dropped every tracker edit;
///  3. only then are the originals of the copied files deleted.
///
/// A failure in 1 deletes the copies; a failure in 2 undoes the renames and
/// re-adds the torrent where it was. Nothing is ever deleted before the new
/// copy is the one being served.
fn move_data(state: &AppState, job: &crate::store::Job) -> Result<(), String> {
    let p: serde_json::Value = serde_json::from_str(&job.params).map_err(|e| e.to_string())?;
    let s = |k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let (engine_id, category, save_path) = (s("engine"), s("category"), s("save_path"));
    let allow = p
        .get("allow_breaking_hardlinks")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if engine_id.is_empty() || save_path.is_empty() {
        return Err("a move needs an engine and a save path".into());
    }
    let hash = job.info_hash.clone();
    let engine = state.engines.get(&engine_id).ok_or("the engine is gone")?;
    let ih = typhon_engine::torrent::hex_decode(&hash)?;
    let Some(t) = engine.manager.get(&ih) else {
        return finish_interrupted_move(state, job, engine, &p, &save_path, &category, allow);
    };
    // As for a graduation: not under a proof of its files.
    if t.held_for_proof() {
        return Err(PROVING.into());
    }
    let plan = plan_move_checked(state, &t, std::path::Path::new(&save_path));
    if let Some((_, why)) = plan.refusal() {
        return Err(format!("{why}; nothing was moved"));
    }

    let set_labels = |root: Option<&str>| -> Result<(), String> {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        if let Some(r) = root {
            store
                .set_save_path_in(&hash, &engine_id, r)
                .map_err(|e| format!("the store refused the new save path: {e}"))?;
        }
        if !category.is_empty() {
            store
                .set_category_in(&hash, &engine_id, &category)
                .map_err(|e| format!("the store refused the category: {e}"))?;
        }
        Ok(())
    };
    if plan.is_noop() {
        // Already where it was asked to go: a move whose store write was
        // refused is finished here, so the store learns the place too.
        set_labels(Some(&plan.new_root.to_string_lossy()))?;
        return Ok(());
    }
    // Checked again here, not only when the request came in: a file can gain
    // a second name between the two, and the answer given then is stale now.
    let (hl, _) = plan.hardlinked();
    if hl > 0 && !allow {
        return Err(format!(
            "{hl} file(s) are hardlinked elsewhere and the target is on another filesystem; \
             nothing was moved (allow_breaking_hardlinks was not given)"
        ));
    }
    // A file copied across filesystems is read once, to its end, while the
    // torrent keeps writing pieces into the original: what lands after the
    // copy has passed is in neither place once the original is deleted.
    // A same-filesystem move renames and cannot lose a write; a copy waits
    // until the torrent is complete or stopped.
    if plan.files.iter().any(|f| f.present && !f.rename)
        && !t.is_paused.load(std::sync::atomic::Ordering::Relaxed)
        && typhon_engine::rpc::dispatch::torrent_core(&t).progress < 1.0
    {
        return Err(
            "the torrent is still downloading and the target is on another filesystem; \
             stop it or let it finish first; nothing was moved"
                .into(),
        );
    }
    // As for a graduation: the disk the files are on now (`disk_is_gone`).
    t.note_data_vol_of_files();
    let before = engine
        .manager
        .export_state(&ih)
        .ok_or("the engine no longer holds it; nothing was moved")?;
    let files: Vec<(std::path::PathBuf, std::path::PathBuf)> = plan
        .files
        .iter()
        .map(|f| (f.from.clone(), f.to.clone()))
        .collect();
    if let Some((gone, _)) = lost_file(&t.meta, &files, &before) {
        return Err(absent(gone));
    }
    let need = plan.copy_bytes();
    if let Some(free) = crate::jobs::free_space_near(&plan.new_root) {
        if free < need {
            return Err(format!(
                "{need} bytes to copy, {free} free on the target; nothing was moved"
            ));
        }
    }
    // Without the metainfo nothing could re-add the torrent: find out now,
    // while stopping is still optional.
    let metainfo = {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.torrent_blob(&hash).ok().flatten()
    }
    .ok_or("no metainfo in the store to re-add it with; nothing was moved")?;

    let progress = |done: i64| {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        crate::store::log_store("job_progress", store.job_progress(&job.id, done));
    };

    #[cfg(test)]
    for (path, bytes) in PLANT_AFTER_PLAN.with(|c| c.take()) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    if let (_, Some(why)) = named_at_destination(state, &t, &metainfo, &plan.new_root) {
        return Err(format!("{why}; nothing was moved"));
    }
    // What another torrent names there by now is no longer ours to remove.
    let drop_copies = |copied: &[std::path::PathBuf]| {
        let (named, _) = named_at_destination(state, &t, &metainfo, &plan.new_root);
        for c in copied.iter().filter(|c| !named.contains(*c)) {
            let _ = std::fs::remove_file(c);
        }
    };

    // 1. Copies, while it seeds.
    let mut copied: Vec<std::path::PathBuf> = Vec::new();
    let mut done: i64 = 0;
    for f in plan.files.iter().filter(|f| f.present && !f.rename) {
        // The plan was checked before the long part: a file that appeared at
        // the destination since is not ours to write over, or to remove. What
        // an earlier run of this copy left, cut short, is ours: it goes.
        if destination_taken(&f.from, &f.to) {
            if is_partial_copy_of(&f.from, &f.to) {
                if let Err(e) = std::fs::remove_file(&f.to) {
                    drop_copies(&copied);
                    return Err(format!(
                        "{} holds a partial copy that cannot be removed: {e}; the copies were removed, nothing moved",
                        f.to.display()
                    ));
                }
            } else {
                drop_copies(&copied);
                return Err(format!(
                    "{} already holds another file; the copies were removed, nothing moved",
                    f.to.display()
                ));
            }
        }
        #[cfg(test)]
        plant_after_check();
        // `copy_new` creates the file exclusively and removes only the partial
        // file it created: nothing is removed here, whatever sits at `f.to`.
        if let Err(e) = crate::jobs::copy_new(&f.from, &f.to) {
            drop_copies(&copied);
            return Err(copy_failure(&f.from, &f.to, &e));
        }
        copied.push(f.to.clone());
        #[cfg(test)]
        meanwhile(&AFTER_FIRST_FILE, state);
        done += f.size as i64;
        progress(done);
    }

    // From the last look at who reads the originals until they are gone, no
    // add gets in: a cross-seed added while they were copied is seen here.
    // Nor one at the destination, whose bytes would go over the copies.
    let held = hold_both_ends(&t, &plan.new_root);
    let (_, at_destination) = named_at_destination(state, &t, &metainfo, &plan.new_root);
    if let Some(why) = read_by_another(state, &t).or(at_destination) {
        drop_copies(&copied);
        return Err(format!("{why}; the copies were removed, nothing moved"));
    }

    // 2. Stop, rename, re-import. The record is taken now, after the copies,
    // so it holds every piece fetched while they ran.
    let original = match engine.manager.export_state(&ih) {
        Some(rd) => rd,
        None => {
            drop_copies(&copied);
            return Err(
                "the engine no longer holds it; the copies were removed, nothing moved".into(),
            );
        }
    };
    // Stopped or complete when the copies began, it may have been started
    // again since: a piece written into an original after the copy had passed
    // is in no copy, and the record claims it.
    if !copied.is_empty()
        && (original.bitfield != before.bitfield
            || original.total_downloaded != before.total_downloaded)
    {
        drop_copies(&copied);
        return Err(
            "the torrent received data while its files were being copied; stop it or let it \
             finish first; the copies were removed, nothing moved"
                .into(),
        );
    }
    let mut carrying = p.clone();
    carrying["files_present"] = plan.present_indices();
    // Looked at again: it may have appeared while the files were copied.
    if let Some(to) = stranger(&t.meta, &files, &original, &files_present(&carrying)) {
        drop_copies(&copied);
        return Err(format!(
            "{} already holds another file; the copies were removed, nothing moved",
            to.display()
        ));
    }
    // Written down before it leaves the engine: a process stopped between
    // here and the re-import finishes the move from it when the job runs
    // again, instead of failing on a torrent no engine holds.
    if let Err(e) = set_carried_record(state, job, &carrying, Some(&original)) {
        drop_copies(&copied);
        return Err(format!(
            "cannot write down the torrent's record: {e}; the copies were removed, nothing moved"
        ));
    }
    let _in_transit = InTransit::enter(state, &hash, &engine_id, &t);
    if let Err(e) = engine.manager.remove_torrent(&ih, true) {
        drop_copies(&copied);
        return Err(format!(
            "the engine refused to release it: {e}; nothing moved"
        ));
    }
    engine.announce_cache.forget(&ih);
    #[cfg(test)]
    if STOP_AFTER_LEAVING_SOURCE.with(|c| c.replace(false)) {
        return Err("stopped where a crash would".into());
    }

    let mut renamed: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
    // A torrent still downloading may have begun a file since the plan: it
    // would be left behind.
    if let Some(f) = plan.files.iter().find(|f| !f.present && f.from.exists()) {
        let undo = roll_back(state, engine, &metainfo, &original, &renamed, &copied);
        return Err(format!(
            "{} was begun while the move started, run it again; {undo}",
            f.from.display()
        ));
    }
    for f in plan.files.iter().filter(|f| f.present && f.rename) {
        // Look again right before; the move itself never replaces (hard link).
        if destination_taken(&f.from, &f.to) {
            let undo = roll_back(state, engine, &metainfo, &original, &renamed, &copied);
            return Err(format!(
                "{} already holds another file; {undo}",
                f.to.display()
            ));
        }
        #[cfg(test)]
        plant_after_check();
        let r =
            f.to.parent()
                .map(std::fs::create_dir_all)
                .unwrap_or(Ok(()))
                .and_then(|_| move_without_replacing(&f.from, &f.to));
        if let Err(e) = r {
            let undo = roll_back(state, engine, &metainfo, &original, &renamed, &copied);
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(format!(
                    "{} already holds another file; {undo}",
                    f.to.display()
                ));
            }
            return Err(format!("renaming {}: {e}; {undo}", f.from.display()));
        }
        renamed.push((f.from.clone(), f.to.clone()));
        #[cfg(test)]
        meanwhile(&AFTER_FIRST_FILE, state);
        done += f.size as i64;
        progress(done);
    }

    let new_root = plan.new_root.to_string_lossy().to_string();
    let mut record = original.clone();
    record.save_path = new_root.clone();
    // `import_state_bytes` refuses a metainfo that is not this torrent's.
    if let Err(e) = engine.manager.import_state_bytes(&record, &metainfo) {
        let undo = roll_back(state, engine, &metainfo, &original, &renamed, &copied);
        return Err(format!("the engine refused it at {new_root}: {e}; {undo}"));
    }
    // The engine serves the new place from here on. A store that refuses to
    // record it is not undone by moving the data back -- `roll_back` is for a
    // torrent the engine does not hold, and here it does: the move is
    // finished on the disk and the job fails with only the store left, which
    // running it again records (the move is then a no-op).
    let labels = set_labels(Some(&new_root));

    // 3. The originals of what was copied. The torrent reads the new ones now.
    for f in plan.files.iter().filter(|f| f.present && !f.rename) {
        if let Err(e) = std::fs::remove_file(&f.from) {
            tracing::warn!(file = %f.from.display(), error = %e, "moved, but the original could not be removed");
        }
    }
    drop(held);
    prune_empty_dirs(&plan);
    let _ = set_carried_record(state, job, &p, None);
    if let Err(why) = labels {
        return Err(format!(
            "{why}; the torrent is at {new_root} in the engine, run the job again to record it"
        ));
    }
    tracing::info!(hash = %hash, engine = %engine_id, from = %plan.old_root.display(),
                   to = %new_root, copied_bytes = need, "moved");
    Ok(())
}

/// Store the job's params with `record` carried in them, or without it.
fn set_carried_record(
    state: &AppState,
    job: &crate::store::Job,
    p: &serde_json::Value,
    record: Option<&typhon_engine::torrent::fastresume::ResumeData>,
) -> Result<(), String> {
    let mut params = p.clone();
    let Some(m) = params.as_object_mut() else {
        return Err("job params are not an object".into());
    };
    match record {
        Some(rd) => {
            m.insert(
                "record".into(),
                serde_json::to_value(rd).map_err(|e| e.to_string())?,
            );
        }
        None => {
            m.remove("record");
            m.remove("files_present");
        }
    }
    let store = match state.store.lock() {
        Ok(s) => s,
        Err(e) => e.into_inner(),
    };
    store
        .set_job_params(&job.id, &params.to_string())
        .map_err(|e| e.to_string())
}

/// A move stopped after its torrent left the engine: put each file where
/// the move was taking it, hand the torrent back to the engine there, then
/// drop the originals of what had been copied.
fn finish_interrupted_move(
    state: &AppState,
    job: &crate::store::Job,
    engine: &crate::engines::Engine,
    p: &serde_json::Value,
    save_path: &str,
    category: &str,
    allow: bool,
) -> Result<(), String> {
    let original: typhon_engine::torrent::fastresume::ResumeData = p
        .get("record")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .ok_or("the engine no longer holds it")?;
    let hash = job.info_hash.clone();
    let ih = typhon_engine::torrent::hex_decode(&hash)?;
    let metainfo = {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.torrent_blob(&hash).ok().flatten()
    }
    .ok_or("the engine no longer holds it, and there is no metainfo to re-add it with")?;
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&metainfo)?;
    meta.restore_renamed_files(&original.file_renames);
    let old_root = std::path::PathBuf::from(&original.save_path);
    let files = graduation_files(&meta, &old_root, save_path);
    let dest = std::path::Path::new(save_path);
    let present = files_present(p);
    tracing::warn!(hash = %hash, engine = %engine.id, "move interrupted after leaving its engine; finishing it");
    // ⭐ A file found at a destination while its original is still there is
    // either our copy or a file that appeared there while the job was
    // stopped. A move copies everything, synced, before the torrent leaves
    // its engine, so a copy of ours is always whole: an empty or shorter file
    // is somebody else's, and so is any other content. Only a whole copy lets
    // the original go; anything else gives the move up, with every file back
    // where it was and the torrent back in its engine there.
    if let Some((_, to)) = files.iter().find(|(from, to)| {
        from != to && from.exists() && to.exists() && !is_our_copy(from, to, true)
    }) {
        let undo =
            undo_interrupted_move(state, engine, &files, &present, &original, &metainfo, dest);
        return Err(format!(
            "{} already holds another file; {undo}",
            to.display()
        ));
    }
    if let Some(to) = stranger(&meta, &files, &original, &present) {
        let undo =
            undo_interrupted_move(state, engine, &files, &present, &original, &metainfo, dest);
        return Err(format!(
            "{} already holds another file; {undo}",
            to.display()
        ));
    }
    // ⭐ A file at neither place is skipped only if the torrent never had
    // data in it -- not downloaded, or not selected. One the record says held
    // data has been lost while the job was stopped: finishing would hand the
    // engine a torrent short of it with nothing said. The move is given up,
    // nothing deleted, so the loss is seen where it happened.
    if let Some((from, to)) = lost_file(&meta, &files, &original) {
        let undo =
            undo_interrupted_move(state, engine, &files, &present, &original, &metainfo, dest);
        return Err(format!(
            "{} is lost: the torrent had data in it, and it is neither there nor at {}; {undo}",
            from.display(),
            to.display()
        ));
    }
    // Copies first, with every original kept: then the last look at who reads
    // them, held until they are gone, as in a move that was not interrupted.
    let to_go =
        |f: &&(std::path::PathBuf, std::path::PathBuf)| f.0 != f.1 && !f.1.exists() && f.0.exists();
    let transit = torrent_of(meta, &original);
    let _in_transit = InTransit::enter(state, &hash, &engine.id, &transit);
    let give_up = |why: String| {
        let undo =
            undo_interrupted_move(state, engine, &files, &present, &original, &metainfo, dest);
        format!("{why}; {undo}")
    };
    for (from, to) in files.iter().filter(to_go) {
        if let Ok(crate::jobs::Plan::CopyThenDelete { .. }) = crate::jobs::plan(from, to) {
            if let Err(e) = crate::jobs::copy_keeping(from, to, allow) {
                return Err(give_up(format!("moving {}: {e}", from.display())));
            }
        }
    }
    let _held = hold_both_ends(&transit, dest);
    let (_, at_destination) = named_at_destination(state, &transit, &metainfo, dest);
    if let Some(why) = read_by_another(state, &transit).or(at_destination) {
        return Err(give_up(why));
    }
    if let Some(to) = stranger(&transit.meta, &files, &original, &present) {
        return Err(give_up(format!(
            "{} already holds another file",
            to.display()
        )));
    }
    for (from, to) in files.iter().filter(to_go) {
        let r = to
            .parent()
            .map(std::fs::create_dir_all)
            .unwrap_or(Ok(()))
            .and_then(|_| move_without_replacing(from, to));
        if let Err(e) = r {
            return Err(give_up(format!("moving {}: {e}", from.display())));
        }
    }
    let mut record = original.clone();
    record.save_path = save_path.to_string();
    if engine.manager.get(&ih).is_none() {
        if let Err(e) = engine.manager.import_state_bytes(&record, &metainfo) {
            return Err(give_up(format!(
                "the engine refused it at {save_path}: {e}"
            )));
        }
    }
    // The originals of the files that had been copied: the torrent reads the
    // new ones now. Not a file reached by two paths (a linked folder, a
    // second mount): there is no copy, and removing one removes the file.
    for (from, to) in &files {
        if from != to && from.exists() && to.exists() && !same_file(from, to) {
            let _ = std::fs::remove_file(from);
        }
    }
    {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store
            .set_save_path_in(&hash, &engine.id, save_path)
            .map_err(|e| format!("the store refused the new save path: {e}"))?;
        if !category.is_empty() {
            store
                .set_category_in(&hash, &engine.id, category)
                .map_err(|e| format!("the store refused the category: {e}"))?;
        }
    }
    let _ = set_carried_record(state, job, p, None);
    Ok(())
}

/// A torrent out of every engine, as the record of its move describes it:
/// where its files were, under the names they have.
fn torrent_of(
    meta: typhon_engine::torrent::meta::TorrentMeta,
    record: &typhon_engine::torrent::fastresume::ResumeData,
) -> Arc<typhon_engine::torrent::meta::TorrentState> {
    Arc::new(typhon_engine::torrent::meta::TorrentState::new_with_times(
        meta,
        std::path::PathBuf::from(&record.save_path),
        true,
        Some(record.added_time),
        Some(record.completed_time),
        false,
    ))
}

/// Hold the folder `t` reads its files from, and the one it goes to under
/// `dest`, against every add, for the end of a move: from the last look at who
/// else names them until the originals have left. The same hold an add takes,
/// so a cross-seed is either seen by that look or added once the files are
/// gone, and then finds them gone.
fn hold_both_ends(
    t: &typhon_engine::torrent::meta::TorrentState,
    dest: &std::path::Path,
) -> Vec<crate::pathclaim::Reservation> {
    let top = t.meta.common_root().unwrap_or_default();
    let source = t.save_path.read().join(&top);
    crate::pathclaim::reserve_all(&[&source, &dest.join(&top)])
}

/// The files of `t` under `dest`, where a move takes them, that another torrent
/// names: they are not the move's to remove. And why the move cannot end there:
/// one of those torrents has other bytes, which it writes over the copies.
fn named_at_destination(
    state: &AppState,
    t: &typhon_engine::torrent::meta::TorrentState,
    metainfo: &[u8],
    dest: &std::path::Path,
) -> (
    std::collections::HashSet<std::path::PathBuf>,
    Option<String>,
) {
    let mine: Vec<(std::path::PathBuf, u64)> = rel_paths(t)
        .into_iter()
        .zip(&t.meta.files)
        .map(|(rel, f)| (dest.join(rel), f.length))
        .collect();
    let claimants = crate::pathclaim::claimants(
        state,
        metainfo,
        dest,
        top_entry(t).as_deref(),
        &mine,
        &|other| other.meta.info_hash == t.meta.info_hash,
    );
    let with = crate::pathclaim::overlap(&mine, &claimants).with;
    let named: std::collections::HashSet<std::path::PathBuf> = claimants
        .iter()
        .flat_map(|c| &c.files)
        .map(|(p, _)| crate::pathclaim::path_key(p))
        .collect();
    let named = mine
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| named.contains(&crate::pathclaim::path_key(p)))
        .collect();
    let why = (!with.is_empty()).then(|| {
        format!(
            "another torrent writes files of the same names at the destination ({})",
            with.join(", ")
        )
    });
    (named, why)
}

/// Why the files of `t` cannot leave where they are: another torrent reads
/// them there, added since the move was checked.
fn read_by_another(
    state: &AppState,
    t: &typhon_engine::torrent::meta::TorrentState,
) -> Option<String> {
    let root = t.save_path.read().clone();
    let mine: std::collections::HashSet<std::path::PathBuf> =
        rel_paths(t).into_iter().map(|p| root.join(p)).collect();
    let (hashes, _) = scan_shared(state, t, &root, &mine, false);
    (!hashes.is_empty()).then(|| {
        format!(
            "another torrent reads the same files now ({}); moving them would leave it serving nothing",
            hashes.join(", ")
        )
    })
}

/// The first file the record says held data and that is at neither of its two
/// places: a disk that is not mounted, or a file deleted since. Moving the
/// torrent without it would make it complete, at its new place, with nothing.
///
/// A check still owed means the record does not know what is held: any file
/// missing stops the move until the check has ruled.
fn lost_file<'a>(
    meta: &typhon_engine::torrent::meta::TorrentMeta,
    files: &'a [(std::path::PathBuf, std::path::PathBuf)],
    record: &typhon_engine::torrent::fastresume::ResumeData,
) -> Option<&'a (std::path::PathBuf, std::path::PathBuf)> {
    meta.files
        .iter()
        .zip(files)
        .enumerate()
        .find(|(i, (f, (from, to)))| {
            !from.exists()
                && !to.exists()
                && ((record.recheck_pending && f.length > 0)
                    || record_had_data(record, meta.piece_length, meta.total_size, *i, f))
        })
        .map(|(_, (_, places))| places)
}

/// The files, by index, that were at the source when the move began, as the
/// job wrote them down. `None` for a job an earlier version left: it did not.
type FilesPresent = Option<std::collections::HashSet<usize>>;

fn files_present(p: &serde_json::Value) -> FilesPresent {
    let list = p.get("files_present")?.as_array()?;
    Some(
        list.iter()
            .filter_map(|i| i.as_u64().map(|i| i as usize))
            .collect(),
    )
}

/// The first file at the destination that no move put there: the torrent has
/// nothing in it, and it was not at the source when the move began. A move
/// that began with none of the files at the source has nothing to say of what
/// it finds at the destination.
fn stranger<'a>(
    meta: &typhon_engine::torrent::meta::TorrentMeta,
    files: &'a [(std::path::PathBuf, std::path::PathBuf)],
    record: &typhon_engine::torrent::fastresume::ResumeData,
    present: &FilesPresent,
) -> Option<&'a std::path::Path> {
    let present = present.as_ref().filter(|p| !p.is_empty())?;
    meta.files
        .iter()
        .zip(files)
        .enumerate()
        .find(|(i, (f, (from, to)))| {
            !present.contains(i)
                && f.length > 0
                && !from.exists()
                && to.exists()
                && !record_had_data(record, meta.piece_length, meta.total_size, *i, f)
        })
        .map(|(_, (_, (_, to)))| to.as_path())
}

/// Whether the disk `from` was on is not mounted now. Its folder may still be
/// there, empty, on the disk below: a file put back would land on that one,
/// hidden as soon as the right disk returns.
fn disk_is_gone(
    from: &std::path::Path,
    record: &typhon_engine::torrent::fastresume::ResumeData,
) -> bool {
    match typhon_engine::torrent::volume::volume_id(from) {
        Some(now) if record.data_vol != 0 => now != record.data_vol,
        _ => !std::path::Path::new(&record.save_path).exists(),
    }
}

/// Put one file of a move that is given up back where it was.
fn carry_back(
    from: &std::path::Path,
    to: &std::path::Path,
    record: &typhon_engine::torrent::fastresume::ResumeData,
) -> Result<(), String> {
    if disk_is_gone(from, record) {
        return Err("the disk it came from is not there".into());
    }
    if from == to || same_file(from, to) {
        return Ok(());
    }
    // What another torrent, or somebody, put there since is not replaced.
    let taken = || format!("another file is now at {}", from.display());
    if destination_taken(to, from) {
        return Err(taken());
    }
    let r = match crate::jobs::plan(to, from) {
        Ok(crate::jobs::Plan::CopyThenDelete { .. }) => {
            crate::jobs::copy_keeping(to, from, true).and_then(|_| std::fs::remove_file(to))
        }
        Ok(_) => from
            .parent()
            .map(std::fs::create_dir_all)
            .unwrap_or(Ok(()))
            .and_then(|_| move_without_replacing(to, from)),
        Err(e) => Err(e),
    };
    r.map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            taken()
        } else {
            e.to_string()
        }
    })
}

/// The record a torrent goes back to its engine with once a move is given up.
/// With a file that did not come back, what is at its place is not known: the
/// torrent goes back stopped, with a check owed, instead of serving it.
fn as_it_is_now(
    state: &AppState,
    session: &str,
    original: &typhon_engine::torrent::fastresume::ResumeData,
    whole: bool,
) -> typhon_engine::torrent::fastresume::ResumeData {
    let mut back = original.clone();
    if !whole {
        back.paused = true;
        back.recheck_pending = true;
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        crate::store::log_store(
            "stop a torrent whose files did not all move back",
            store.set_paused(&original.info_hash.to_lowercase(), session, true),
        );
    }
    back
}

/// Did the torrent hold data in file `index`, by the record the move carried.
///
/// A selected file had data if a piece the torrent had overlaps it at all:
/// that piece was verified whole, its bytes in this file included, however
/// small the file (a subtitle inside one piece shared with the film). A file
/// the record does not select (priority 0) can still sit in a piece had for
/// the file next to it without a byte of its own ever being wanted, so for it
/// only a piece lying wholly inside it counts: such a file smaller than a
/// piece, or with no whole piece had, never stops the move.
///
/// A seed-mode record carries no bitfield: the engine trusts it complete, and
/// so does this. A bitfield that is not hex says nothing, the way the engine
/// reads it, and a short one says nothing of the pieces past its end: an
/// unknown is never taken for data, so it never invents a loss.
fn record_had_data(
    record: &typhon_engine::torrent::fastresume::ResumeData,
    piece_length: u32,
    total_size: u64,
    index: usize,
    file: &typhon_engine::torrent::meta::FileEntry,
) -> bool {
    if file.length == 0 {
        return false;
    }
    let hex = record.bitfield.as_bytes();
    if !hex.len().is_multiple_of(2) || !hex.iter().all(u8::is_ascii_hexdigit) {
        return false;
    }
    let selected = record
        .download_order
        .as_ref()
        .is_none_or(|o| o.file_priority(index) != 0);
    let pl = u64::from(piece_length);
    let end = file.offset + file.length;
    // The pieces that overlap the file, or only those wholly inside it; the
    // torrent's last piece is short and ends where the stream does.
    let first = if selected {
        file.offset / pl
    } else {
        file.offset.div_ceil(pl)
    };
    let past = if selected || end == total_size {
        end.div_ceil(pl)
    } else {
        end / pl
    };
    // One hex digit is four pieces, the first in its high bit.
    (first..past).any(|i| {
        record.seed_mode
            || hex
                .get((i / 4) as usize)
                .and_then(|&h| (h as char).to_digit(16))
                .is_some_and(|v| (v >> (3 - i % 4)) & 1 == 1)
    })
}

/// Is `to` our own copy of `from`: the bytes it holds are the first bytes of
/// `from`, and all of them when `whole`. Anything else at that path is
/// another file.
fn is_our_copy(from: &std::path::Path, to: &std::path::Path, whole: bool) -> bool {
    use std::io::Read;
    if same_file(from, to) {
        return true;
    }
    let (Ok(a), Ok(b)) = (std::fs::metadata(from), std::fs::metadata(to)) else {
        return false;
    };
    if b.len() > a.len() || (whole && b.len() != a.len()) {
        return false;
    }
    let (Ok(mut fa), Ok(mut fb)) = (std::fs::File::open(from), std::fs::File::open(to)) else {
        return false;
    };
    let mut left = b.len();
    let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    while left > 0 {
        let n = left.min(ba.len() as u64) as usize;
        if fa.read_exact(&mut ba[..n]).is_err()
            || fb.read_exact(&mut bb[..n]).is_err()
            || ba[..n] != bb[..n]
        {
            return false;
        }
        left -= n as u64;
    }
    true
}

/// Give up an interrupted move: what had moved goes back, our copies go,
/// and the torrent returns to its engine where it was.
fn undo_interrupted_move(
    state: &AppState,
    engine: &crate::engines::Engine,
    files: &[(std::path::PathBuf, std::path::PathBuf)],
    present: &FilesPresent,
    original: &typhon_engine::torrent::fastresume::ResumeData,
    metainfo: &[u8],
    dest: &std::path::Path,
) -> String {
    let mut problems = Vec::new();
    // What another torrent names there by now is no longer ours to remove.
    let named = typhon_engine::torrent::metainfo::parse_torrent_bytes(metainfo)
        .map(|meta| {
            meta.restore_renamed_files(&original.file_renames);
            named_at_destination(state, &torrent_of(meta, original), metainfo, dest).0
        })
        .unwrap_or_default();
    for (i, (from, to)) in files.iter().enumerate() {
        if from == to {
            continue;
        }
        if !from.exists() && to.exists() {
            // Not at the source when the move began: it did not come from there.
            if present.as_ref().is_some_and(|p| !p.contains(&i)) {
                continue;
            }
            if let Err(e) = carry_back(from, to, original) {
                problems.push(format!("could not put {} back: {e}", from.display()));
            }
        } else if from.exists()
            && to.exists()
            && !named.contains(to)
            && is_our_copy(from, to, true)
            && !same_file(from, to)
        {
            let _ = std::fs::remove_file(to);
        }
    }
    let back = as_it_is_now(state, &engine.id, original, problems.is_empty());
    if let Err(e) = engine.manager.import_state_bytes(&back, metainfo) {
        problems.push(format!(
            "could not re-add it at {}: {e}",
            original.save_path
        ));
    }
    if problems.is_empty() {
        format!(
            "the move was given up; the torrent is back at {}",
            original.save_path
        )
    } else {
        format!("ROLLBACK INCOMPLETE: {}", problems.join("; "))
    }
}

/// Remove the directories the move emptied, deepest first. The old root itself
/// only when it was the torrent's own folder: otherwise it is a category
/// directory other torrents may share. `remove_dir` leaves any that is not
/// empty.
fn prune_empty_dirs(plan: &MovePlan) {
    prune_left_dirs(
        &plan.old_root,
        &plan.new_root,
        plan.files.iter().map(|f| f.from.as_path()),
        plan.old_root_is_own,
    );
}

fn prune_left_dirs<'a>(
    old_root: &std::path::Path,
    new_root: &std::path::Path,
    froms: impl Iterator<Item = &'a std::path::Path>,
    old_root_is_own: bool,
) {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    for from in froms {
        let mut cur = from.parent();
        while let Some(d) = cur {
            if d == old_root || !d.starts_with(old_root) {
                break;
            }
            if !dirs.iter().any(|x| x == d) {
                dirs.push(d.to_path_buf());
            }
            cur = d.parent();
        }
    }
    if old_root_is_own && !new_root.starts_with(old_root) {
        dirs.push(old_root.to_path_buf());
    }
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let _ = std::fs::remove_dir(&d);
    }
}

#[cfg(test)]
mod graduate_tests {
    use super::*;
    use crate::api::testing::{state_from, TestState};

    fn torrent_bytes(name: &str) -> Vec<u8> {
        let info = format!(
            "d6:lengthi16384e4:name{}:{name}12:piece lengthi16384e6:pieces20:{}e",
            name.len(),
            "G".repeat(20)
        );
        let announce = "https://tracker.example/announce";
        format!("d8:announce{}:{announce}4:info{info}e", announce.len()).into_bytes()
    }

    fn setup(tag: &str) -> (TestState, String, std::path::PathBuf, std::path::PathBuf) {
        let s = state_from(tag, "");
        let src = s.dir.join("race-data");
        let dst = s.dir.join("hoard-data");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("grad"), vec![7u8; 16384]).unwrap();
        let (hash, _) = crate::api::add_torrent_bytes(
            &s.state,
            &torrent_bytes("grad"),
            "",
            &src.display().to_string(),
            "",
            true,
            true,
            "race",
        )
        .expect("added");
        (s, hash, src, dst)
    }

    #[test]
    fn a_non_local_graduation_engine_leaves_a_visible_failed_job() {
        for (from, to, expected) in [
            ("remote-race", "hoard", "source engine is gone"),
            ("race", "remote-hoard", "target engine is gone"),
        ] {
            let (s, hash, src, dst) = setup("grad-non-local");
            let id = queue_graduation_allowing(
                &s.state,
                &hash,
                "grad",
                from,
                to,
                "",
                dst.to_str().unwrap(),
                false,
                16384,
            )
            .expect("a missing engine must not silently discard the job");
            let queued = s.state.store.lock().unwrap().claim_next_job().unwrap();
            assert_eq!(queued.id, id);
            let error = run_job(&s.state, &queued).unwrap_err();
            assert_eq!(error, expected);
            let store = s.state.store.lock().unwrap();
            store.job_finish(&id, &error).unwrap();
            let failed = store.job(&id).unwrap();
            assert_eq!(failed.state, "failed");
            assert_eq!(failed.error, expected);
            assert!(s
                .state
                .engines
                .get("race")
                .unwrap()
                .manager
                .get(&crate::store::hex20(&hash).unwrap())
                .is_some());
            assert_eq!(std::fs::read(src.join("grad")).unwrap(), vec![7u8; 16384]);
            assert!(!dst.exists());
        }
    }

    #[test]
    fn a_move_onto_a_file_that_is_already_there_is_refused() {
        // rename(2) replaces its target silently: moving onto another
        // torrent's file of the same name would destroy it.
        let (s, hash, src, dst) = setup("move-occupied");
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("grad"), b"somebody else's grad").unwrap();
        let e = s.state.engines.get("race").unwrap();
        let t = e.manager.get(&crate::store::hex20(&hash).unwrap()).unwrap();
        let plan = plan_move(&t, &dst);
        assert_eq!(plan.refusal().map(|r| r.0), Some("destination_taken"));

        // Another name of the very same file loses nothing when renamed onto.
        std::fs::remove_file(dst.join("grad")).unwrap();
        std::fs::hard_link(src.join("grad"), dst.join("grad")).unwrap();
        assert!(plan_move(&t, &dst).refusal().is_none());
    }

    /// A file that appears at the destination after the plan was checked is
    /// neither written over nor removed by a move, copying or renaming: the
    /// move is refused, the torrent stays where it was, both files are intact.
    #[test]
    fn h5_a_move_leaves_a_file_that_appears_at_the_destination_after_the_plan() {
        for copying in [true, false] {
            let s = state_from(&format!("h5-move-late-{copying}"), "");
            let src = s.dir.join("race-data");
            let dst = s.dir.join("elsewhere");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(src.join("grad"), vec![7u8; 16384]).unwrap();
            let blob = torrent_bytes("grad");
            let root = src.display().to_string();
            let race = s.state.engines.get("race").unwrap();
            let (ih, _) = race
                .manager
                .add_torrent_bytes(&blob, &root, true, false)
                .expect("added");
            let hash = typhon_engine::torrent::hex_encode(&ih);
            s.state
                .store
                .lock()
                .unwrap()
                .insert_torrent(&hash, "race", &blob, &root, "", 0.0, true, "")
                .unwrap();
            let _full = FullDisk::copying();
            crate::jobs::FORCE_COPY.with(|c| c.set(copying));
            let theirs = b"another torrent's bytes, longer than nothing".to_vec();
            PLANT_AFTER_PLAN.with(|c| c.borrow_mut().push((dst.join("grad"), theirs.clone())));
            let mut j = job(&hash, &dst);
            j.kind = "move_data".into();
            j.params = serde_json::json!({
                "engine": "race", "category": "", "save_path": dst.display().to_string(),
            })
            .to_string();
            let err = move_data(&s.state, &j).expect_err("refused");
            assert!(
                err.contains("already holds another file"),
                "{copying}: {err}"
            );
            assert_eq!(
                std::fs::read(dst.join("grad")).unwrap(),
                theirs,
                "{copying}"
            );
            assert_eq!(std::fs::read(src.join("grad")).unwrap(), vec![7u8; 16384]);
            let back = race.manager.get(&ih).expect("still in race");
            assert_eq!(*back.save_path.read(), src);
        }
    }

    /// A `move_data` job of a one-file torrent on `race`, data in `race-data`,
    /// moving to `elsewhere`.
    fn h5_move(
        name: &str,
    ) -> (
        TestState,
        crate::store::Job,
        [u8; 20],
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let s = state_from(name, "");
        let src = s.dir.join("race-data");
        let dst = s.dir.join("elsewhere");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("grad"), vec![7u8; 16384]).unwrap();
        let blob = torrent_bytes("grad");
        let root = src.display().to_string();
        let race = s.state.engines.get("race").unwrap();
        let (ih, _) = race
            .manager
            .add_torrent_bytes(&blob, &root, true, false)
            .expect("added");
        let hash = typhon_engine::torrent::hex_encode(&ih);
        s.state
            .store
            .lock()
            .unwrap()
            .insert_torrent(&hash, "race", &blob, &root, "", 0.0, true, "")
            .unwrap();
        let mut j = job(&hash, &dst);
        j.kind = "move_data".into();
        j.params = serde_json::json!({
            "engine": "race", "category": "", "save_path": dst.display().to_string(),
        })
        .to_string();
        (s, j, ih, src, dst)
    }

    /// A copy of this very move cut short (a prefix of the source) found at the
    /// destination after the plan is ours: it is replaced, not refused.
    #[test]
    fn h5_a_move_run_again_replaces_its_own_partial_copy() {
        let (s, j, ih, src, dst) = h5_move("h5-move-partial");
        let _copying = FullDisk::copying();
        PLANT_AFTER_PLAN.with(|c| c.borrow_mut().push((dst.join("grad"), vec![7u8; 4096])));
        move_data(&s.state, &j).expect("finished over its own partial copy");
        assert_eq!(std::fs::read(dst.join("grad")).unwrap(), vec![7u8; 16384]);
        assert!(!src.join("grad").exists());
        let t = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .unwrap();
        assert_eq!(*t.save_path.read(), dst);
    }

    /// A short file that is NOT a prefix of the source is another file.
    #[test]
    fn h5_a_move_does_not_take_a_short_foreign_file_for_its_partial_copy() {
        let (s, j, _ih, src, dst) = h5_move("h5-move-foreign-short");
        let _copying = FullDisk::copying();
        PLANT_AFTER_PLAN.with(|c| c.borrow_mut().push((dst.join("grad"), vec![9u8; 4096])));
        let err = move_data(&s.state, &j).expect_err("refused");
        assert!(err.contains("already holds another file"), "{err}");
        assert_eq!(std::fs::read(dst.join("grad")).unwrap(), vec![9u8; 4096]);
        assert_eq!(std::fs::read(src.join("grad")).unwrap(), vec![7u8; 16384]);
    }

    /// A copy that finds a file at its destination says so in its own words,
    /// whatever text the OS gives (Windows: "The file exists. (os error 80)").
    #[test]
    fn h5_a_copy_onto_an_existing_file_is_worded_the_same_everywhere() {
        let (from, to) = (std::path::Path::new("a"), std::path::Path::new("b"));
        let kinds = [std::io::Error::from(std::io::ErrorKind::AlreadyExists)];
        #[cfg(windows)]
        let kinds = [
            kinds[0].kind().into(),
            std::io::Error::from_raw_os_error(80),
            std::io::Error::from_raw_os_error(183),
        ];
        for e in kinds {
            let m = copy_failure(from, to, &e);
            assert!(m.contains("b already holds another file"), "{m}");
        }
        let other = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(copy_failure(from, to, &other).starts_with("copying a:"));
    }

    /// A file planted between the last look and the action is never replaced,
    /// by a copy (exclusive create) or by a rename (hard link, not rename).
    #[test]
    fn h5_a_file_planted_between_the_check_and_the_action_is_kept() {
        for copying in [true, false] {
            let (s, j, ih, src, dst) = h5_move(&format!("h5-move-between-{copying}"));
            let _full = FullDisk::copying();
            crate::jobs::FORCE_COPY.with(|c| c.set(copying));
            let theirs = b"planted after the last look".to_vec();
            PLANT_AFTER_CHECK.with(|c| c.borrow_mut().push((dst.join("grad"), theirs.clone())));
            let err = move_data(&s.state, &j).expect_err("refused");
            assert!(
                err.contains("already holds another file"),
                "{copying}: {err}"
            );
            assert_eq!(
                std::fs::read(dst.join("grad")).unwrap(),
                theirs,
                "{copying}"
            );
            assert_eq!(std::fs::read(src.join("grad")).unwrap(), vec![7u8; 16384]);
            let t = s
                .state
                .engines
                .get("race")
                .unwrap()
                .manager
                .get(&ih)
                .unwrap();
            assert_eq!(*t.save_path.read(), src, "{copying}");
        }
    }

    #[test]
    fn i2p_network_change_rolls_an_interrupted_graduation_back_to_its_source() {
        for source_i2p in [false, true] {
            for stage in ["partial", "moved", "adopted"] {
                let (race, hoard) = if source_i2p {
                    ("127.0.0.1:7656", "")
                } else {
                    ("", "127.0.0.1:7656")
                };
                let s = state_from(
                    &format!("grad-network-{source_i2p}-{stage}"),
                    &format!("[race]\ni2p_sam = \"{race}\"\n[hoard]\ni2p_sam = \"{hoard}\"\n"),
                );
                let src = s.dir.join("race-data");
                let dst = s.dir.join("hoard-data");
                for (name, value) in [("a", 1u8), ("b", 2u8)] {
                    std::fs::create_dir_all(src.join("pair")).unwrap();
                    std::fs::write(src.join("pair").join(name), vec![value; 16384]).unwrap();
                }
                let blob = if source_i2p {
                    crate::export::with_trackers(
                        &two_file_torrent_bytes(),
                        &[vec!["http://tracker.i2p/announce".into()]],
                    )
                    .unwrap()
                } else {
                    two_file_torrent_bytes()
                };
                let (hash, _) = crate::api::add_torrent_bytes(
                    &s.state,
                    &blob,
                    "",
                    &src.display().to_string(),
                    "",
                    true,
                    true,
                    "race",
                )
                .unwrap();
                let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
                let source = s.state.engines.get("race").unwrap();
                let target = s.state.engines.get("hoard").unwrap();
                source.manager.get(&ih).unwrap().restore_lifetime(5000, 700);
                let original = source.manager.export_state(&ih).unwrap();
                // A fresh incompatible graduation must refuse before removal.
                assert!(queue_graduation(
                    &s.state,
                    &hash,
                    "pair",
                    "race",
                    "hoard",
                    "",
                    dst.to_str().unwrap(),
                    32768,
                )
                .is_none());
                let fresh = graduate(&s.state, &job(&hash, &dst)).unwrap_err();
                assert!(fresh.contains("cannot share"));
                assert!(source.manager.get(&ih).is_some());
                source.manager.remove_torrent(&ih, true).unwrap();
                let mut interrupted = job(&hash, &dst);
                let mut params: serde_json::Value =
                    serde_json::from_str(&interrupted.params).unwrap();
                params["record"] = serde_json::to_value(&original).unwrap();
                interrupted.params = params.to_string();
                std::fs::create_dir_all(dst.join("pair")).unwrap();
                std::fs::rename(src.join("pair/a"), dst.join("pair/a")).unwrap();
                if stage != "partial" {
                    std::fs::rename(src.join("pair/b"), dst.join("pair/b")).unwrap();
                }
                if stage == "adopted" {
                    let mut record = original.clone();
                    record.save_path = dst.display().to_string();
                    target.manager.import_state_bytes(&record, &blob).unwrap();
                    let store = s.state.store.lock().unwrap();
                    store.set_session(&hash, "race", "hoard").unwrap();
                    store.set_save_path(&hash, &record.save_path).unwrap();
                }
                let other_path = s.dir.join("unrelated-copy").display().to_string();
                s.state
                    .store
                    .lock()
                    .unwrap()
                    .insert_torrent(
                        &hash,
                        "other",
                        &blob,
                        &other_path,
                        "unrelated",
                        0.0,
                        true,
                        "",
                    )
                    .unwrap();
                let error = graduate(&s.state, &interrupted)
                    .expect_err("network change refuses the target and restores the source");
                assert!(
                    error.contains("cannot share") && error.contains("back at"),
                    "{error}"
                );
                let restored = source
                    .manager
                    .get(&ih)
                    .expect("source holds the torrent again");
                assert!(target.manager.get(&ih).is_none());
                assert_eq!(*restored.save_path.read(), src);
                assert!(restored
                    .is_paused
                    .load(std::sync::atomic::Ordering::Relaxed));
                let record = source.manager.export_state(&ih).unwrap();
                assert_eq!(record.seed_secs, original.seed_secs);
                for (name, value) in [("a", 1u8), ("b", 2u8)] {
                    assert_eq!(
                        std::fs::read(src.join("pair").join(name)).unwrap(),
                        vec![value; 16384]
                    );
                    assert!(!dst.join("pair").join(name).exists());
                }
                let store = s.state.store.lock().unwrap();
                assert_eq!(
                    store
                        .sessions_of(&hash)
                        .into_iter()
                        .collect::<std::collections::BTreeSet<_>>(),
                    ["race".to_string(), "other".to_string()]
                        .into_iter()
                        .collect()
                );
                assert_eq!(
                    store
                        .rows_by_save_path(&[other_path], "__unused_root__", '/')
                        .unwrap(),
                    vec![(hash.clone(), "other".to_string())],
                    "rollback must not change another copy's path"
                );
            }
        }
    }

    fn job(hash: &str, dest: &std::path::Path) -> crate::store::Job {
        crate::store::Job {
            id: "j1".into(),
            kind: "graduate".into(),
            state: "running".into(),
            info_hash: hash.into(),
            params: serde_json::json!({
                "from_engine": "race", "to_engine": "hoard", "to_category": "",
                "save_path": dest.display().to_string(),
            })
            .to_string(),
            progress_bytes: 0,
            total_bytes: 16384,
            error: String::new(),
            created_at: 0,
            updated_at: 0,
        }
    }

    /// A file in a folder of its own graduates into a folder of the same name,
    /// and the emptied old one goes; the folder that held it stays.
    #[test]
    fn a_graduation_keeps_the_own_folder_and_removes_the_emptied_one() {
        let s = state_from("grad-own", "");
        let (cat, dst) = (s.dir.join("race-data"), s.dir.join("hoard-data"));
        let own = cat.join("grad");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("grad"), vec![7u8; 16384]).unwrap();
        let (hash, _) = crate::api::add_torrent_bytes(
            &s.state,
            &torrent_bytes("grad"),
            "",
            &own.display().to_string(),
            "",
            true,
            true,
            "race",
        )
        .expect("added");
        let ih = crate::store::hex20(&hash).unwrap();
        let t = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .unwrap();
        let dest = category_destination(&t, &dst);
        assert_eq!(dest, dst.join("grad"));
        drop(t);

        graduate(&s.state, &job(&hash, &dest)).expect("graduated");
        assert!(dest.join("grad").exists());
        assert!(!own.exists(), "the emptied own folder is gone");
        assert!(cat.exists(), "the folder it sat in stays");
    }

    /// The torrent arrives with its own state: the stopped flag and an edited
    /// tracker list survive the move, and the data is where the record says.
    #[test]
    fn a_graduation_carries_the_torrent_as_it_was() {
        let (s, hash, src, dst) = setup("grad-ok");
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let race = s.state.engines.get("race").unwrap();
        race.manager
            .set_trackers(&ih, vec![vec!["https://edited.example/announce".into()]])
            .unwrap();

        graduate(&s.state, &job(&hash, &dst)).expect("graduated");

        assert!(race.manager.get(&ih).is_none());
        let t = s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&ih)
            .expect("in hoard");
        assert_eq!(
            *t.live_trackers.read(),
            vec![vec!["https://edited.example/announce".to_string()]]
        );
        assert!(
            t.is_paused.load(std::sync::atomic::Ordering::Relaxed),
            "a stopped torrent stays stopped"
        );
        assert!(dst.join("grad").exists() && !src.join("grad").exists());
    }

    /// A move to another filesystem is refused while the torrent is still
    /// downloading, so the copy never races the writer.
    #[test]
    fn a_downloading_torrent_is_not_copied_across_filesystems() {
        let s = state_from("move-downloading", "");
        let src = s.dir.join("race-data");
        let dst = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("d164-dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("grad"), vec![7u8; 16384]).unwrap();
        if crate::jobs::same_filesystem(&src.join("grad"), &dst.join("grad")) {
            // Needs two filesystems to exercise a cross-FS copy; a CI runner may
            // put tmp and the target on one. Nothing to exercise then.
            let _ = std::fs::remove_dir_all(&dst);
            return;
        }
        let blob = torrent_bytes("grad");
        let root = src.display().to_string();
        let race = s.state.engines.get("race").unwrap();
        let (ih, _) = race
            .manager
            .add_torrent_bytes(&blob, &root, true, false)
            .expect("added");
        let hash = typhon_engine::torrent::hex_encode(&ih);
        s.state
            .store
            .lock()
            .unwrap()
            .insert_torrent(&hash, "race", &blob, &root, "", 0.0, true, "")
            .unwrap();
        // Incomplete and running: pieces may still be written.
        race.manager
            .get(&ih)
            .unwrap()
            .is_paused
            .store(false, std::sync::atomic::Ordering::Relaxed);

        let mut j = job(&hash, &dst);
        j.kind = "move_data".into();
        j.params = serde_json::json!({
            "engine": "race", "category": "", "save_path": dst.display().to_string(),
        })
        .to_string();
        let r = move_data(&s.state, &j);
        let _ = std::fs::remove_dir_all(&dst);
        let err = r.expect_err("a running, incomplete torrent is not copied");
        assert!(err.contains("still downloading"), "{err}");
        assert!(src.join("grad").exists(), "the original stays");
    }

    /// ⭐ A move inside the engine keeps the torrent as it was. 4.4 re-added
    /// it in seed mode: an incomplete torrent came out "complete", its tracker
    /// edits were gone and its counters were back to zero.
    #[test]
    fn a_move_carries_the_torrent_as_it_was() {
        let s = state_from("move-keeps", "");
        let src = s.dir.join("race-data");
        let dst = s.dir.join("elsewhere");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("grad"), vec![7u8; 16384]).unwrap();
        // NOT seed mode, and never checked: incomplete. Straight into the
        // engine, because the API's add starts a recheck on the runtime.
        let blob = torrent_bytes("grad");
        let root = src.display().to_string();
        let race = s.state.engines.get("race").unwrap();
        let (ih, _) = race
            .manager
            .add_torrent_bytes(&blob, &root, true, false)
            .expect("added");
        let hash = typhon_engine::torrent::hex_encode(&ih);
        s.state
            .store
            .lock()
            .unwrap()
            .insert_torrent(&hash, "race", &blob, &root, "", 0.0, true, "")
            .unwrap();
        race.manager
            .set_trackers(&ih, vec![vec!["https://edited.example/announce".into()]])
            .unwrap();
        race.manager.get(&ih).unwrap().restore_lifetime(5_000, 700);

        let mut j = job(&hash, &dst);
        j.kind = "move_data".into();
        j.params = serde_json::json!({
            "engine": "race", "category": "", "save_path": dst.display().to_string(),
        })
        .to_string();
        move_data(&s.state, &j).expect("moved");

        let t = race.manager.get(&ih).expect("still in race");
        assert!(
            !t.seed_mode,
            "an incomplete torrent is not made a seed by moving it"
        );
        assert_eq!(
            *t.live_trackers.read(),
            vec![vec!["https://edited.example/announce".to_string()]]
        );
        assert!(
            t.is_paused.load(std::sync::atomic::Ordering::Relaxed),
            "a stopped torrent stays stopped"
        );
        assert_eq!(
            t.total_uploaded.load(std::sync::atomic::Ordering::Relaxed),
            5_000
        );
        assert_eq!(*t.save_path.read(), dst);
        assert!(dst.join("grad").exists() && !src.join("grad").exists());
    }

    /// ⭐ A move stopped between taking the torrent out of its engine and
    /// putting it back is finished when its job runs again: the torrent is
    /// back in its engine, at the new place, as it was.
    #[test]
    fn a_move_interrupted_after_leaving_its_engine_is_finished_when_run_again() {
        let s = state_from("move-interrupted", "");
        let src = s.dir.join("race-data");
        let dst = s.dir.join("elsewhere");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("grad"), vec![7u8; 16384]).unwrap();
        let blob = torrent_bytes("grad");
        let root = src.display().to_string();
        let race = s.state.engines.get("race").unwrap();
        let (ih, _) = race
            .manager
            .add_torrent_bytes(&blob, &root, true, false)
            .expect("added");
        let hash = typhon_engine::torrent::hex_encode(&ih);
        race.manager.get(&ih).unwrap().restore_lifetime(5_000, 700);
        let params = serde_json::json!({
            "engine": "race", "category": "", "save_path": dst.display().to_string(),
        })
        .to_string();
        let running = {
            let store = s.state.store.lock().unwrap();
            store
                .insert_torrent(&hash, "race", &blob, &root, "", 0.0, true, "")
                .unwrap();
            store
                .create_job("move_data", &hash, &params, 16384)
                .unwrap();
            store.claim_next_job().expect("claimed")
        };
        STOP_AFTER_LEAVING_SOURCE.with(|c| c.set(true));
        move_data(&s.state, &running).expect_err("stopped where a crash would");
        assert!(race.manager.get(&ih).is_none(), "out of its engine");
        let again = {
            let store = s.state.store.lock().unwrap();
            store.requeue_running_jobs();
            store.claim_next_job().expect("claimed again")
        };

        move_data(&s.state, &again).expect("finished");
        let t = race.manager.get(&ih).expect("back in race");
        assert_eq!(*t.save_path.read(), dst);
        assert_eq!(
            t.total_uploaded.load(std::sync::atomic::Ordering::Relaxed),
            5_000
        );
        assert!(dst.join("grad").exists() && !src.join("grad").exists());
    }

    /// ⭐ The store refuses the new place AFTER the engine took the torrent
    /// back there. Undoing then emptied the place the engine serves and could
    /// not put the torrent back where it was ("already present"). The move is
    /// finished on the disk instead, the job fails saying only the store is
    /// left, and running it again records the new place.
    #[test]
    fn a_move_whose_store_refuses_the_new_place_keeps_serving_it_and_records_it_when_run_again() {
        let s = state_from("move-store-refuses", "");
        let src = s.dir.join("race-data");
        let dst = s.dir.join("elsewhere");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("grad"), vec![7u8; 16384]).unwrap();
        let blob = torrent_bytes("grad");
        let root = src.display().to_string();
        let race = s.state.engines.get("race").unwrap();
        let (ih, _) = race
            .manager
            .add_torrent_bytes(&blob, &root, true, false)
            .expect("added");
        let hash = typhon_engine::torrent::hex_encode(&ih);
        let params = serde_json::json!({
            "engine": "race", "category": "", "save_path": dst.display().to_string(),
        })
        .to_string();
        let running = {
            let store = s.state.store.lock().unwrap();
            store
                .insert_torrent(&hash, "race", &blob, &root, "", 0.0, true, "")
                .unwrap();
            store
                .create_job("move_data", &hash, &params, 16384)
                .unwrap();
            store.claim_next_job().expect("claimed")
        };
        s.state.store.lock().unwrap().execute_batch_for_tests(
            "CREATE TRIGGER refuse_move BEFORE UPDATE OF save_path ON torrents \
             BEGIN SELECT RAISE(ABORT, 'database disk image is malformed'); END;",
        );

        let err = move_data(&s.state, &running).expect_err("the store refused the new place");
        let t = race.manager.get(&ih).expect("the engine still holds it");
        assert_eq!(*t.save_path.read(), dst, "{err}");
        assert!(
            dst.join("grad").exists(),
            "the place the engine serves keeps its data: {err}"
        );
        assert!(err.contains("store"), "{err}");

        s.state
            .store
            .lock()
            .unwrap()
            .execute_batch_for_tests("DROP TRIGGER refuse_move;");
        let again = {
            let store = s.state.store.lock().unwrap();
            store.requeue_running_jobs();
            store.claim_next_job().expect("claimed again")
        };
        move_data(&s.state, &again).expect("only the store was left");
        assert_eq!(
            s.state.store.lock().unwrap().save_path_of(&hash).as_deref(),
            Some(dst.display().to_string().as_str()),
            "the store records the place the engine serves"
        );
        assert!(dst.join("grad").exists() && !src.join("grad").exists());
    }

    /// A move to a category that was interrupted after leaving its engine
    /// still labels the torrent when it is finished; a move that names no
    /// category leaves the label the torrent already wears.
    #[test]
    fn a_resumed_move_sets_its_category_and_an_empty_one_keeps_the_old() {
        for (asked, expected) in [("series", "series"), ("", "old")] {
            let s = state_from(&format!("move-category-{expected}"), "");
            let src = s.dir.join("race-data");
            let dst = s.dir.join("elsewhere");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(src.join("grad"), vec![7u8; 16384]).unwrap();
            let blob = torrent_bytes("grad");
            let root = src.display().to_string();
            let race = s.state.engines.get("race").unwrap();
            let (ih, _) = race
                .manager
                .add_torrent_bytes(&blob, &root, true, false)
                .expect("added");
            let hash = typhon_engine::torrent::hex_encode(&ih);
            let params = serde_json::json!({
                "engine": "race", "category": asked, "save_path": dst.display().to_string(),
            })
            .to_string();
            let running = {
                let store = s.state.store.lock().unwrap();
                store
                    .insert_torrent(&hash, "race", &blob, &root, "old", 0.0, true, "")
                    .unwrap();
                store
                    .create_job("move_data", &hash, &params, 16384)
                    .unwrap();
                store.claim_next_job().expect("claimed")
            };
            STOP_AFTER_LEAVING_SOURCE.with(|c| c.set(true));
            move_data(&s.state, &running).expect_err("stopped where a crash would");
            assert!(race.manager.get(&ih).is_none(), "out of its engine");
            let again = {
                let store = s.state.store.lock().unwrap();
                store.requeue_running_jobs();
                store.claim_next_job().expect("claimed again")
            };

            move_data(&s.state, &again).expect("finished");
            let store = s.state.store.lock().unwrap();
            assert_eq!(
                store.category_of(&hash, "race").as_deref(),
                Some(expected),
                "category after a resumed move asking for {asked:?}"
            );
            assert_eq!(
                store.save_path_of(&hash).as_deref(),
                Some(dst.display().to_string().as_str())
            );
        }
    }

    /// ⭐ A file that appears at a graduation's destination while it is
    /// stopped is somebody else's: the resumed run neither overwrites it nor
    /// loses the original, and the torrent goes back where it was.
    #[test]
    fn a_resumed_graduation_leaves_a_file_that_appeared_at_its_destination() {
        let (s, hash, src, dst, again) = interrupted("grad-collision");
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("grad"), b"somebody else's grad").unwrap();

        let err = graduate(&s.state, &again).expect_err("given up");
        assert!(err.contains("already holds another file"), "{err}");
        assert_eq!(
            std::fs::read(dst.join("grad")).unwrap(),
            b"somebody else's grad"
        );
        assert_eq!(std::fs::read(src.join("grad")).unwrap(), vec![7u8; 16384]);
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let back = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("back in race");
        assert_eq!(*back.save_path.read(), src);
    }

    /// The same for a move: the original is not deleted on the strength of a
    /// destination that is not its copy.
    #[test]
    fn a_resumed_move_leaves_a_file_that_appeared_at_its_destination() {
        resumed_move_meets(b"somebody else's grad", "move-collision");
    }

    /// ⭐ An empty file, or one holding the original's first bytes, is not a
    /// move's copy: a move copies everything before it takes the torrent out
    /// of its engine. Taking one for the copy deleted the original.
    #[test]
    fn a_resumed_move_does_not_take_an_empty_or_short_file_for_its_copy() {
        resumed_move_meets(b"", "move-empty");
        resumed_move_meets(&[7u8; 100], "move-short");
    }

    fn resumed_move_meets(foreign: &[u8], tag: &str) {
        let s = state_from(tag, "");
        let src = s.dir.join("race-data");
        let dst = s.dir.join("elsewhere");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("grad"), vec![7u8; 16384]).unwrap();
        let blob = torrent_bytes("grad");
        let root = src.display().to_string();
        let race = s.state.engines.get("race").unwrap();
        let (ih, _) = race
            .manager
            .add_torrent_bytes(&blob, &root, true, false)
            .expect("added");
        let hash = typhon_engine::torrent::hex_encode(&ih);
        let params = serde_json::json!({
            "engine": "race", "category": "", "save_path": dst.display().to_string(),
        })
        .to_string();
        let running = {
            let store = s.state.store.lock().unwrap();
            store
                .insert_torrent(&hash, "race", &blob, &root, "", 0.0, true, "")
                .unwrap();
            store
                .create_job("move_data", &hash, &params, 16384)
                .unwrap();
            store.claim_next_job().expect("claimed")
        };
        STOP_AFTER_LEAVING_SOURCE.with(|c| c.set(true));
        move_data(&s.state, &running).expect_err("stopped where a crash would");
        let again = {
            let store = s.state.store.lock().unwrap();
            store.requeue_running_jobs();
            store.claim_next_job().expect("claimed again")
        };
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("grad"), foreign).unwrap();

        let err = move_data(&s.state, &again).expect_err("given up");
        assert!(err.contains("already holds another file"), "{err}");
        assert_eq!(
            std::fs::read(src.join("grad")).unwrap(),
            vec![7u8; 16384],
            "the original is kept"
        );
        assert_eq!(
            std::fs::read(dst.join("grad")).unwrap(),
            foreign,
            "and so is the other file"
        );
        let t = race.manager.get(&ih).expect("back in race");
        assert_eq!(*t.save_path.read(), src);
    }

    /// ⭐ The drain graduated onto whatever sat at the destination: rename(2)
    /// replaced another torrent's file of the same name without a word.
    #[test]
    fn a_graduation_onto_a_taken_path_is_refused() {
        let (s, hash, src, dst) = setup("grad-taken");
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("grad"), b"somebody else's grad").unwrap();

        let err = graduate(&s.state, &job(&hash, &dst)).expect_err("refused");
        assert!(err.contains("already exist"), "{err}");
        assert_eq!(
            std::fs::read(dst.join("grad")).unwrap(),
            b"somebody else's grad"
        );
        assert!(src.join("grad").exists());
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        assert!(
            s.state
                .engines
                .get("race")
                .unwrap()
                .manager
                .get(&ih)
                .is_some(),
            "still in race"
        );
    }

    /// A torrent whose files a proof is reading stays where they are: moved
    /// under the proof, they would be read, linked and guarded at a place
    /// they have left. Refused with nothing touched, by a graduation as by a
    /// move of its data; once the proof has ended, it moves.
    #[test]
    fn a_torrent_under_a_proof_does_not_move_until_it_ends() {
        let (s, hash, src, dst) = setup("grad-proving");
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let race = s.state.engines.get("race").unwrap();
        let t = race.manager.get(&ih).unwrap();
        let proof = t.hold_for_proof();

        let err = graduate(&s.state, &job(&hash, &dst)).expect_err("refused");
        assert!(err.contains("being proven"), "{err}");
        let mut j = job(&hash, &dst);
        j.kind = "move_data".into();
        j.params = serde_json::json!({
            "engine": "race", "category": "", "save_path": dst.display().to_string(),
        })
        .to_string();
        let err = move_data(&s.state, &j).expect_err("refused");
        assert!(err.contains("being proven"), "{err}");
        assert!(src.join("grad").exists(), "nothing moved");
        assert!(race.manager.get(&ih).is_some(), "still in race");

        drop(proof);
        graduate(&s.state, &job(&hash, &dst)).expect("moved once the proof ended");
        assert!(dst.join("grad").exists());
    }

    /// A graduation stopped right after its torrent left the source engine,
    /// then the process back up: its job is queued again and claimed.
    fn interrupted(
        tag: &str,
    ) -> (
        TestState,
        String,
        std::path::PathBuf,
        std::path::PathBuf,
        crate::store::Job,
    ) {
        let (s, hash, src, dst) = setup(tag);
        let params = job(&hash, &dst).params;
        let running = {
            let store = s.state.store.lock().unwrap();
            store.create_job("graduate", &hash, &params, 16384).unwrap();
            store.claim_next_job().expect("claimed")
        };
        STOP_AFTER_LEAVING_SOURCE.with(|c| c.set(true));
        graduate(&s.state, &running).expect_err("stopped where a crash would");
        let again = {
            let store = s.state.store.lock().unwrap();
            assert_eq!(
                store.requeue_running_jobs(),
                1,
                "the restart queues it again"
            );
            store.claim_next_job().expect("claimed again")
        };
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        assert!(s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .is_none());
        assert!(
            s.state
                .engines
                .get("hoard")
                .unwrap()
                .manager
                .get(&ih)
                .is_none(),
            "in neither engine"
        );
        (s, hash, src, dst, again)
    }

    fn graduated_to_hoard(s: &TestState, hash: &str, dst: &std::path::Path) {
        let ih = typhon_engine::torrent::hex_decode(hash).unwrap();
        let t = s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&ih)
            .expect("in hoard");
        assert_eq!(*t.save_path.read(), dst);
        assert!(
            t.is_paused.load(std::sync::atomic::Ordering::Relaxed),
            "a stopped torrent stays stopped"
        );
        let store = s.state.store.lock().unwrap();
        assert_eq!(store.sessions_of(hash), vec!["hoard".to_string()]);
        assert!(
            store.torrent_blob(hash).unwrap().is_some(),
            "with its metainfo"
        );
    }

    /// The data of a renamed file sits under its new name: a graduation
    /// resumed after the torrent left its engine moves THAT, not the names the
    /// .torrent gives (which would leave the data behind and call it done).
    #[test]
    fn a_resumed_graduation_moves_the_renamed_files() {
        let (s, hash, src, dst) = setup("grad-renamed");
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let race = s.state.engines.get("race").unwrap();
        std::fs::rename(src.join("grad"), src.join("renamed")).unwrap();
        race.manager
            .rename_file(&ih, "grad", "renamed")
            .expect("renamed");
        let params = job(&hash, &dst).params;
        let running = {
            let store = s.state.store.lock().unwrap();
            store.create_job("graduate", &hash, &params, 16384).unwrap();
            store.claim_next_job().expect("claimed")
        };
        STOP_AFTER_LEAVING_SOURCE.with(|c| c.set(true));
        graduate(&s.state, &running).expect_err("stopped where a crash would");
        let again = {
            let store = s.state.store.lock().unwrap();
            store.requeue_running_jobs();
            store.claim_next_job().expect("claimed again")
        };
        graduate(&s.state, &again).expect("finished");
        assert!(
            dst.join("renamed").exists(),
            "the renamed file went with the torrent"
        );
        assert!(!src.join("renamed").exists());
        let t = s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&ih)
            .expect("in hoard");
        assert_eq!(
            t.meta.disk_rel(0),
            std::path::PathBuf::from("renamed"),
            "and the torrent still reads it by that name"
        );
    }

    /// ⭐ Stopped between leaving its engine and reaching the other -- a kill,
    /// an OOM, a power cut in the middle of a copy -- the graduation is
    /// finished when its job runs again, instead of failing with the torrent
    /// in no engine and its record gone.
    #[test]
    fn a_graduation_interrupted_after_leaving_its_engine_is_finished_when_run_again() {
        let (s, hash, src, dst, again) = interrupted("grad-interrupted");
        graduate(&s.state, &again).expect("finished");
        graduated_to_hoard(&s, &hash, &dst);
        assert!(dst.join("grad").exists() && !src.join("grad").exists());
    }

    /// The files that had already moved before the interruption stay where
    /// they went; the run finishes from there.
    #[test]
    fn an_interrupted_graduation_keeps_the_files_it_had_moved() {
        let (s, hash, src, dst, again) = interrupted("grad-half-moved");
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::rename(src.join("grad"), dst.join("grad")).unwrap();
        graduate(&s.state, &again).expect("finished");
        graduated_to_hoard(&s, &hash, &dst);
        assert_eq!(std::fs::read(dst.join("grad")).unwrap(), vec![7u8; 16384]);
    }

    /// A file that appears at the destination after the plan was checked --
    /// another torrent added there while this one is in neither engine -- is
    /// not overwritten by the move: the graduation is refused, the torrent goes
    /// back to its source, and both files are as they were.
    #[test]
    fn g6_a_file_that_appears_at_the_destination_after_the_plan_is_not_overwritten() {
        let (s, hash, src, dst) = setup("g6-grad-late-claim");
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let theirs = b"another torrent's bytes".to_vec();
        PLANT_AFTER_LEAVING_SOURCE
            .with(|c| c.borrow_mut().push((dst.join("grad"), theirs.clone())));
        let err = graduate(&s.state, &job(&hash, &dst)).expect_err("refused");
        assert!(err.contains("already holds another file"), "{err}");
        assert!(err.contains("rolled back"), "{err}");
        assert_eq!(std::fs::read(dst.join("grad")).unwrap(), theirs);
        assert_eq!(std::fs::read(src.join("grad")).unwrap(), vec![7u8; 16384]);
        let back = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("back in race");
        assert_eq!(*back.save_path.read(), src);
    }

    /// ⭐ A target that refuses after the copy puts everything back: the files
    /// return and the source engine holds the torrent again. 4.3 left it in no
    /// engine.
    #[test]
    fn a_refused_graduation_is_rolled_back() {
        let (s, hash, src, dst) = setup("grad-refused");
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        REFUSE_ADOPTION.with(|c| c.set(true));
        let err = graduate(&s.state, &job(&hash, &dst)).expect_err("refused");
        assert!(err.contains("rolled back"), "{err}");
        assert!(src.join("grad").exists(), "the file came back");
        assert!(!dst.join("grad").exists());
        let back = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("back in race");
        assert_eq!(*back.save_path.read(), src);
        assert!(s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&ih)
            .is_none());
    }

    /// A target engine whose state store refuses the record refuses the
    /// graduation: the torrent is not adopted, the files come back and the
    /// source engine holds it again. It used to be adopted in memory only, the
    /// job reported done, and the next start of the target did not know it.
    #[test]
    fn a_graduation_the_target_store_did_not_keep_is_rolled_back() {
        let (s, hash, src, dst) = setup("grad-store-down");
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let conn = rusqlite::Connection::open(s.dir.join("hoard").join("state.db")).unwrap();
        conn.execute("DROP TABLE torrent_state", []).unwrap();
        drop(conn);

        let err = graduate(&s.state, &job(&hash, &dst)).expect_err("the target store refused it");
        assert!(err.contains("rolled back"), "{err}");
        assert!(src.join("grad").exists(), "the file came back");
        assert!(!dst.join("grad").exists());
        let back = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("back in race");
        assert_eq!(*back.save_path.read(), src);
        assert!(s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&ih)
            .is_none());
    }

    /// ⭐ A target that already holds the very torrent (it sits in both
    /// engines) is refused before anything moves. It used to copy every file,
    /// be refused at the end, and copy them all back -- and the drain queued
    /// it again on its next tick, forever.
    #[test]
    fn a_graduation_the_target_engine_already_holds_is_refused_before_any_file_moves() {
        let (s, hash, src, dst) = setup("grad-held");
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let hoard = s.state.engines.get("hoard").unwrap();
        let other = s.dir.join("elsewhere");
        std::fs::create_dir_all(&other).unwrap();
        hoard
            .manager
            .add_torrent_bytes(
                &torrent_bytes("grad"),
                &other.display().to_string(),
                true,
                true,
            )
            .unwrap();

        let err = graduate(&s.state, &job(&hash, &dst)).expect_err("refused");
        assert!(
            err.contains("already holds it") && err.contains("nothing was moved"),
            "{err}"
        );
        assert_eq!(
            std::fs::read(src.join("grad")).unwrap(),
            vec![7u8; 16384],
            "the source is untouched"
        );
        assert!(!dst.exists(), "nothing was created at the destination");
        let kept = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("it never left race");
        assert_eq!(*kept.save_path.read(), src);
        assert!(
            hoard.manager.get(&ih).is_some(),
            "and hoard still holds its own"
        );
    }

    /// Puts the thread back to the one filesystem tests run on.
    struct FullDisk;
    impl FullDisk {
        fn copying() -> Self {
            crate::jobs::FORCE_COPY.with(|c| c.set(true));
            FullDisk
        }
    }
    impl Drop for FullDisk {
        fn drop(&mut self) {
            crate::jobs::FORCE_COPY.with(|c| c.set(false));
            crate::jobs::COPY_FULL_AFTER.with(|c| c.set(None));
            crate::jobs::FREE_SPACE.with(|c| c.set(None));
        }
    }

    /// ⭐ A copy that runs out of space leaves no partial file on the
    /// destination, and the graduation can be asked again. The partial file
    /// used to stay: the next try met "a file is already there" and was
    /// refused, every time, until someone deleted it by hand.
    #[test]
    fn a_graduation_that_fills_the_disk_leaves_no_partial_file_and_can_be_retried() {
        let (s, hash, src, dst) = setup("grad-disk-full");
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let _full = FullDisk::copying();
        crate::jobs::COPY_FULL_AFTER.with(|c| c.set(Some(4096)));

        let err = graduate(&s.state, &job(&hash, &dst)).expect_err("the disk is full");
        assert!(err.contains("no space"), "{err}");
        assert!(
            !dst.join("grad").exists(),
            "a partial file was left on the destination"
        );
        assert_eq!(
            std::fs::read(src.join("grad")).unwrap(),
            vec![7u8; 16384],
            "the source is intact"
        );
        assert!(
            s.state
                .engines
                .get("race")
                .unwrap()
                .manager
                .get(&ih)
                .is_some(),
            "back in race"
        );

        // Space came back: the same graduation goes through.
        crate::jobs::COPY_FULL_AFTER.with(|c| c.set(None));
        graduate(&s.state, &job(&hash, &dst)).expect("the retry is not blocked");
        assert_eq!(std::fs::read(dst.join("grad")).unwrap(), vec![7u8; 16384]);
        assert!(s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&ih)
            .is_some());
    }

    /// ⭐ The room for the whole torrent is asked before anything is copied:
    /// each of its two files fits, both together do not.
    #[test]
    fn a_graduation_checks_the_room_for_the_whole_torrent_first() {
        let s = state_from("grad-room", "");
        let src = s.dir.join("race-data");
        let dst = s.dir.join("hoard-data");
        std::fs::create_dir_all(src.join("pair")).unwrap();
        std::fs::write(src.join("pair").join("a"), vec![1u8; 16384]).unwrap();
        std::fs::write(src.join("pair").join("b"), vec![2u8; 16384]).unwrap();
        let (hash, _) = crate::api::add_torrent_bytes(
            &s.state,
            &files_torrent_bytes(&[("a", 16384), ("b", 16384)]),
            "",
            &src.display().to_string(),
            "",
            true,
            true,
            "race",
        )
        .expect("added");
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let _full = FullDisk::copying();
        crate::jobs::FREE_SPACE.with(|c| c.set(Some(20000)));

        let err =
            graduate(&s.state, &job(&hash, &dst)).expect_err("32768 bytes do not fit in 20000");
        assert!(err.contains("nothing was moved"), "{err}");
        assert!(src.join("pair").join("a").exists() && src.join("pair").join("b").exists());
        assert!(
            !dst.join("pair").exists(),
            "nothing was copied before the refusal"
        );
        assert!(
            s.state
                .engines
                .get("race")
                .unwrap()
                .manager
                .get(&ih)
                .is_some(),
            "still in race"
        );
    }

    /// A graduation that names no target engine is refused before anything
    /// moves, even with a save path: the check needs BOTH, not one of them.
    #[test]
    fn a_graduation_without_a_target_engine_is_refused_before_anything_moves() {
        let (s, hash, src, dst) = setup("grad-no-target");
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let mut j = job(&hash, &dst);
        j.params = serde_json::json!({
            "from_engine": "race", "to_engine": "", "to_category": "",
            "save_path": dst.display().to_string(),
        })
        .to_string();

        let err = graduate(&s.state, &j).expect_err("no target engine");
        assert_eq!(err, "graduation needs a target engine and a save path");
        assert_eq!(std::fs::read(src.join("grad")).unwrap(), vec![7u8; 16384]);
        assert!(!dst.exists(), "nothing was created at the destination");
        assert!(
            s.state
                .engines
                .get("race")
                .unwrap()
                .manager
                .get(&ih)
                .is_some(),
            "still in race"
        );
    }

    /// Room for exactly the bytes to copy is room enough: the refusal is for
    /// a disk with less, not one with just as much.
    #[test]
    fn a_graduation_that_exactly_fits_the_free_space_goes_through() {
        let (s, hash, src, dst) = setup("grad-room-exact");
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let _full = FullDisk::copying();

        crate::jobs::FREE_SPACE.with(|c| c.set(Some(16383)));
        let err = graduate(&s.state, &job(&hash, &dst)).expect_err("one byte short");
        assert!(err.contains("16384 bytes to copy, 16383 free"), "{err}");

        crate::jobs::FREE_SPACE.with(|c| c.set(Some(16384)));
        graduate(&s.state, &job(&hash, &dst)).expect("16384 bytes fit in 16384");
        assert_eq!(std::fs::read(dst.join("grad")).unwrap(), vec![7u8; 16384]);
        assert!(!src.join("grad").exists());
        assert!(s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&ih)
            .is_some());
    }

    /// The job's progress counts every byte moved, file after file, and
    /// ends at the size of the whole torrent.
    #[test]
    fn a_graduation_reports_the_bytes_it_moved_as_its_progress() {
        let s = state_from("grad-progress", "");
        let src = s.dir.join("race-data");
        let dst = s.dir.join("hoard-data");
        std::fs::create_dir_all(src.join("pair")).unwrap();
        std::fs::write(src.join("pair").join("a"), vec![1u8; 16384]).unwrap();
        std::fs::write(src.join("pair").join("b"), vec![2u8; 16384]).unwrap();
        let (hash, _) = crate::api::add_torrent_bytes(
            &s.state,
            &files_torrent_bytes(&[("a", 16384), ("b", 16384)]),
            "",
            &src.display().to_string(),
            "",
            true,
            true,
            "race",
        )
        .expect("added");
        let running = {
            let store = s.state.store.lock().unwrap();
            store
                .create_job("graduate", &hash, &job(&hash, &dst).params, 32768)
                .unwrap();
            store.claim_next_job().expect("claimed")
        };

        graduate(&s.state, &running).expect("graduated");
        let after = s.state.store.lock().unwrap().job(&running.id).unwrap();
        assert_eq!(after.progress_bytes, 32768, "both files counted");
    }

    /// A graduation to a category labels the copy in the target engine; one
    /// that names no category leaves the label the torrent already wears.
    #[test]
    fn a_graduation_sets_its_category_and_an_empty_one_keeps_the_old() {
        for (asked, expected) in [("series", "series"), ("", "old")] {
            let (s, hash, _src, dst) = setup(&format!("grad-category-{expected}"));
            s.state
                .store
                .lock()
                .unwrap()
                .set_category_in(&hash, "race", "old")
                .unwrap();
            let mut j = job(&hash, &dst);
            j.params = serde_json::json!({
                "from_engine": "race", "to_engine": "hoard", "to_category": asked,
                "save_path": dst.display().to_string(),
            })
            .to_string();

            graduate(&s.state, &j).expect("graduated");
            assert_eq!(
                s.state
                    .store
                    .lock()
                    .unwrap()
                    .category_of(&hash, "hoard")
                    .as_deref(),
                Some(expected),
                "category after a graduation asking for {asked:?}"
            );
        }
    }

    /// ⭐ A rollback that could not put every file back says so, and which:
    /// "as before" would send the operator looking in the source for data
    /// that is still at the destination.
    #[test]
    fn a_rollback_that_leaves_a_file_behind_names_it() {
        // Two files in two folders: pair/x/a, then pair/y/b.
        let info = format!(
            "d5:filesl{}{}e4:name4:pair12:piece lengthi16384e6:pieces40:{}e",
            "d6:lengthi16384e4:pathl1:x1:aee",
            "d6:lengthi16384e4:pathl1:y1:bee",
            "G".repeat(40)
        );
        let announce = "https://tracker.example/announce";
        let blob = format!("d8:announce{}:{announce}4:info{info}e", announce.len()).into_bytes();
        let s = state_from("grad-rollback-short", "");
        let src = s.dir.join("race-data");
        let dst = s.dir.join("hoard-data");
        // One component per join, so a path the error names displays the same
        // on Windows, where `join("pair/x/a")` keeps its forward slashes.
        let at = |root: &std::path::Path, d: &str, f: &str| root.join("pair").join(d).join(f);
        let (sa, sb) = (at(&src, "x", "a"), at(&src, "y", "b"));
        let (da, db) = (at(&dst, "x", "a"), at(&dst, "y", "b"));
        std::fs::create_dir_all(sa.parent().unwrap()).unwrap();
        std::fs::create_dir_all(sb.parent().unwrap()).unwrap();
        std::fs::write(&sa, vec![1u8; 16384]).unwrap();
        std::fs::write(&sb, vec![2u8; 16384]).unwrap();
        let (hash, _) = crate::api::add_torrent_bytes(
            &s.state,
            &blob,
            "",
            &src.display().to_string(),
            "",
            true,
            true,
            "race",
        )
        .expect("added");
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let running = {
            let store = s.state.store.lock().unwrap();
            store
                .create_job("graduate", &hash, &job(&hash, &dst).params, 32768)
                .unwrap();
            store.claim_next_job().expect("claimed")
        };
        STOP_AFTER_LEAVING_SOURCE.with(|c| c.set(true));
        graduate(&s.state, &running).expect_err("stopped where a crash would");
        let again = {
            let store = s.state.store.lock().unwrap();
            store.requeue_running_jobs();
            store.claim_next_job().expect("claimed again")
        };
        // a had moved before the stop, and its old folder is now a file: it
        // cannot go back. b's destination holds somebody else's file: the
        // resumed run gives up and puts back what it can.
        std::fs::create_dir_all(da.parent().unwrap()).unwrap();
        std::fs::rename(&sa, &da).unwrap();
        std::fs::remove_dir(sa.parent().unwrap()).unwrap();
        std::fs::write(sa.parent().unwrap(), b"in the way").unwrap();
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, b"somebody else's b").unwrap();

        let err = graduate(&s.state, &again).expect_err("given up");
        assert!(err.contains("already holds another file"), "{err}");
        assert!(
            err.contains("back in race, but these files did not move back")
                && err.contains(&da.display().to_string()),
            "{err}"
        );
        assert!(!err.contains("as before"), "{err}");
        assert_eq!(std::fs::read(&da).unwrap(), vec![1u8; 16384], "a is kept");
        assert_eq!(std::fs::read(&sb).unwrap(), vec![2u8; 16384]);
        assert_eq!(std::fs::read(&db).unwrap(), b"somebody else's b");
        assert!(
            s.state
                .engines
                .get("race")
                .unwrap()
                .manager
                .get(&ih)
                .is_some(),
            "back in race"
        );
    }

    /// A move interrupted after its torrent left the engine, with the job's
    /// record in its params, picked up again.
    fn interrupted_move(
        tag: &str,
        dest_is_source: bool,
    ) -> (
        TestState,
        typhon_engine::torrent::meta::InfoHash,
        std::path::PathBuf,
        std::path::PathBuf,
        crate::store::Job,
    ) {
        let s = state_from(tag, "");
        let src = s.dir.join("race-data");
        let dst = if dest_is_source {
            src.clone()
        } else {
            s.dir.join("elsewhere")
        };
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("grad"), vec![7u8; 16384]).unwrap();
        let blob = torrent_bytes("grad");
        let root = src.display().to_string();
        let race = s.state.engines.get("race").unwrap();
        let (ih, _) = race
            .manager
            .add_torrent_bytes(&blob, &root, true, false)
            .expect("added");
        let hash = typhon_engine::torrent::hex_encode(&ih);
        let original = race.manager.export_state(&ih).expect("exported");
        race.manager
            .remove_torrent(&ih, true)
            .expect("out of its engine");
        let params = serde_json::json!({
            "engine": "race", "category": "", "save_path": dst.display().to_string(),
            "record": serde_json::to_value(&original).unwrap(),
        })
        .to_string();
        let again = {
            let store = s.state.store.lock().unwrap();
            store
                .insert_torrent(&hash, "race", &blob, &root, "", 0.0, true, "")
                .unwrap();
            store
                .create_job("move_data", &hash, &params, 16384)
                .unwrap();
            store.claim_next_job().expect("claimed")
        };
        (s, ih, src, dst, again)
    }

    /// A resumed move whose destination is the very path it started from has
    /// nothing to copy and nothing to drop: the file is the torrent's only one.
    #[test]
    fn a_resumed_move_onto_its_own_path_keeps_the_file() {
        let (s, ih, src, dst, again) = interrupted_move("move-same-path", true);
        assert_eq!(src, dst);

        move_data(&s.state, &again).expect("finished");

        assert_eq!(
            std::fs::read(src.join("grad")).unwrap(),
            vec![7u8; 16384],
            "the only copy stays"
        );
        let t = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("back in race");
        assert_eq!(*t.save_path.read(), src);
    }

    /// ⭐ A destination that is a whole, identical copy of the original is the
    /// move's own copy: the resumed run adopts it and lets the original go.
    #[test]
    fn a_resumed_move_takes_a_whole_identical_file_for_its_copy() {
        let (s, ih, src, dst, again) = interrupted_move("move-own-copy", false);
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("grad"), vec![7u8; 16384]).unwrap();

        move_data(&s.state, &again).expect("finished");

        assert!(!src.join("grad").exists(), "the original is released");
        assert_eq!(std::fs::read(dst.join("grad")).unwrap(), vec![7u8; 16384]);
        let t = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("back in race");
        assert_eq!(*t.save_path.read(), dst);
    }

    /// `is_our_copy`, off a thread: a loop that never ends must fail the test,
    /// not hang the run.
    fn ours(from: &std::path::Path, to: &std::path::Path, whole: bool) -> bool {
        let (from, to) = (from.to_path_buf(), to.to_path_buf());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(is_our_copy(&from, &to, whole));
        });
        rx.recv_timeout(std::time::Duration::from_secs(20))
            .expect("is_our_copy did not return")
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    /// The comparison runs by blocks of 1 MiB: whole, prefix and different
    /// copies are told apart across less than a block, exactly one, and several.
    #[test]
    fn a_copy_is_recognised_by_its_bytes_block_by_block() {
        const MIB: usize = 1 << 20;
        let s = state_from("our-copy-bytes", "");
        let d = s.dir.join("copies");
        std::fs::create_dir_all(&d).unwrap();
        let from = d.join("original");
        let to = d.join("copy");
        for len in [0usize, 1, 100, MIB - 1, MIB, MIB + 1, 2 * MIB + 5] {
            let full = pattern(len);
            std::fs::write(&from, &full).unwrap();
            // The same bytes: ours, whole or not.
            std::fs::write(&to, &full).unwrap();
            assert!(ours(&from, &to, true), "{len}: identical, whole");
            assert!(ours(&from, &to, false), "{len}: identical, prefix");
            if len == 0 {
                continue;
            }
            // Only the last byte differs: another file, whole or not.
            let mut last = full.clone();
            last[len - 1] ^= 0xff;
            std::fs::write(&to, &last).unwrap();
            assert!(!ours(&from, &to, true), "{len}: last byte differs, whole");
            assert!(!ours(&from, &to, false), "{len}: last byte differs, prefix");
            // Only the first byte differs.
            let mut first = full.clone();
            first[0] ^= 0xff;
            std::fs::write(&to, &first).unwrap();
            assert!(!ours(&from, &to, false), "{len}: first byte differs");
            // Cut short: a prefix, ours only when a prefix is asked for.
            let cut = len - 1;
            std::fs::write(&to, &full[..cut]).unwrap();
            assert!(ours(&from, &to, false), "{len}: cut at {cut}, prefix");
            assert!(!ours(&from, &to, true), "{len}: cut at {cut}, whole");
            // Longer than the original: never ours.
            let mut longer = full.clone();
            longer.push(0);
            std::fs::write(&to, &longer).unwrap();
            assert!(!ours(&from, &to, false), "{len}: longer, prefix");
            assert!(!ours(&from, &to, true), "{len}: longer, whole");
        }
        // An empty file is the empty prefix of anything.
        std::fs::write(&from, pattern(300)).unwrap();
        std::fs::write(&to, b"").unwrap();
        assert!(ours(&from, &to, false), "empty, prefix");
        assert!(!ours(&from, &to, true), "empty, whole");
        // The same file under two names is its own copy.
        let link = d.join("link");
        std::fs::hard_link(&from, &link).unwrap();
        assert!(ours(&from, &link, true));
    }

    /// An original that cannot be read is not matched by whatever zeros sit at
    /// the destination.
    #[test]
    fn an_original_that_cannot_be_read_is_not_matched_by_zeros() {
        let s = state_from("our-copy-unreadable", "");
        let d = s.dir.join("copies");
        let dir_original = d.join("a-directory");
        std::fs::create_dir_all(&dir_original).unwrap();
        std::fs::write(dir_original.join("x"), b"x").unwrap();
        let to = d.join("zero");
        std::fs::write(&to, [0u8]).unwrap();
        assert!(!ours(&dir_original, &to, false));
    }

    /// ⭐ Giving up an interrupted move changes the disk like this: a file that
    /// had moved goes back, our own copies go, the originals stay, and what is
    /// not ours -- another file, or the same file under another name -- stays.
    #[test]
    fn giving_up_an_interrupted_move_puts_the_disk_back() {
        let (s, ih, _src, _dst, job) = interrupted_move("undo-disk", false);
        let race = s.state.engines.get("race").unwrap();
        let p: serde_json::Value = serde_json::from_str(&job.params).unwrap();
        let original: typhon_engine::torrent::fastresume::ResumeData =
            serde_json::from_value(p["record"].clone()).unwrap();
        let metainfo = torrent_bytes("grad");
        assert!(race.manager.get(&ih).is_none(), "out of its engine");

        let d = s.dir.join("undo");
        std::fs::create_dir_all(&d).unwrap();
        let put = |name: &str, bytes: &[u8]| {
            let f = d.join(name);
            std::fs::write(&f, bytes).unwrap();
            f
        };
        let (gone_from, moved_to) = (d.join("gone-from"), put("moved-to", b"moved"));
        let (ours_from, ours_to) = (
            put("ours-from", b"same bytes"),
            put("ours-to", b"same bytes"),
        );
        let (other_from, other_to) = (
            put("other-from", b"same bytes"),
            put("other-to", b"another file"),
        );
        let same = put("same", b"one path");
        let (link_from, link_to) = (put("link-from", b"one inode"), d.join("link-to"));
        std::fs::hard_link(&link_from, &link_to).unwrap();
        let (lone_from, lone_to) = (put("lone-from", b"lone"), d.join("lone-to"));
        let files = vec![
            (gone_from.clone(), moved_to.clone()),
            (ours_from.clone(), ours_to.clone()),
            (other_from.clone(), other_to.clone()),
            (same.clone(), same.clone()),
            (link_from.clone(), link_to.clone()),
            (lone_from.clone(), lone_to.clone()),
        ];

        let said = undo_interrupted_move(&s.state, race, &files, &None, &original, &metainfo, &d);

        assert!(said.starts_with("the move was given up"), "{said}");
        assert_eq!(
            std::fs::read(&gone_from).expect("what had moved is back at its source"),
            b"moved",
            "what had moved goes back"
        );
        assert!(!moved_to.exists());
        assert_eq!(
            std::fs::read(&ours_from).expect("the original stays"),
            b"same bytes",
            "the original stays"
        );
        assert!(!ours_to.exists(), "our copy goes");
        assert_eq!(std::fs::read(&other_from).unwrap(), b"same bytes");
        assert_eq!(
            std::fs::read(&other_to).expect("another file stays"),
            b"another file",
            "another file stays"
        );
        assert_eq!(
            std::fs::read(&same).unwrap(),
            b"one path",
            "from == to is left alone"
        );
        assert_eq!(std::fs::read(&link_from).unwrap(), b"one inode");
        assert_eq!(
            std::fs::read(&link_to).expect("the other name stays"),
            b"one inode",
            "the other name of a file stays"
        );
        assert_eq!(std::fs::read(&lone_from).unwrap(), b"lone");
        assert!(!lone_to.exists());
        assert!(
            race.manager.get(&ih).is_some(),
            "the torrent is back in its engine"
        );
    }

    fn two_file_torrent_bytes() -> Vec<u8> {
        let info = format!(
            "d5:filesld6:lengthi16384e4:pathl1:aeed6:lengthi16384e4:pathl1:beee4:name4:pair12:piece lengthi16384e6:pieces40:{}e",
            "G".repeat(40)
        );
        let announce = "https://tracker.example/announce";
        format!("d8:announce{}:{announce}4:info{info}e", announce.len()).into_bytes()
    }

    /// A move of a two-file torrent interrupted after it left its engine,
    /// with the job's record in its params, picked up again. Both files are
    /// at the source; the caller sets the disk the interruption left.
    fn interrupted_pair_move(
        tag: &str,
    ) -> (
        TestState,
        typhon_engine::torrent::meta::InfoHash,
        std::path::PathBuf,
        std::path::PathBuf,
        crate::store::Job,
    ) {
        interrupted_pair_move_with(tag, |_| {})
    }

    /// `interrupted_pair_move`, with the record the job carries changed by
    /// `edit` first. As added, the record has no piece: the torrent's
    /// piece hashes match nothing on disk.
    fn interrupted_pair_move_with(
        tag: &str,
        edit: impl FnOnce(&mut typhon_engine::torrent::fastresume::ResumeData),
    ) -> (
        TestState,
        typhon_engine::torrent::meta::InfoHash,
        std::path::PathBuf,
        std::path::PathBuf,
        crate::store::Job,
    ) {
        interrupted_files_move_with(tag, &[("a", 16384), ("b", 16384)], edit)
    }

    /// A torrent named `pair` with these files, in pieces of 16 KiB.
    fn files_torrent_bytes(files: &[(&str, usize)]) -> Vec<u8> {
        let list: String = files
            .iter()
            .map(|(p, l)| format!("d6:lengthi{l}e4:pathl{}:{p}ee", p.len()))
            .collect();
        let pieces = files.iter().map(|(_, l)| l).sum::<usize>().div_ceil(16384);
        let info = format!(
            "d5:filesl{list}e4:name4:pair12:piece lengthi16384e6:pieces{}:{}e",
            20 * pieces,
            "G".repeat(20 * pieces)
        );
        let announce = "https://tracker.example/announce";
        format!("d8:announce{}:{announce}4:info{info}e", announce.len()).into_bytes()
    }

    /// `interrupted_pair_move_with` for a torrent of these files; the n-th
    /// file is filled with the byte n + 1.
    fn interrupted_files_move_with(
        tag: &str,
        files: &[(&str, usize)],
        edit: impl FnOnce(&mut typhon_engine::torrent::fastresume::ResumeData),
    ) -> (
        TestState,
        typhon_engine::torrent::meta::InfoHash,
        std::path::PathBuf,
        std::path::PathBuf,
        crate::store::Job,
    ) {
        let s = state_from(tag, "");
        let src = s.dir.join("race-data");
        let dst = s.dir.join("elsewhere");
        std::fs::create_dir_all(src.join("pair")).unwrap();
        for (n, (name, len)) in files.iter().enumerate() {
            std::fs::write(src.join("pair").join(name), vec![n as u8 + 1; *len]).unwrap();
        }
        let blob = files_torrent_bytes(files);
        let root = src.display().to_string();
        let race = s.state.engines.get("race").unwrap();
        let (ih, _) = race
            .manager
            .add_torrent_bytes(&blob, &root, true, false)
            .expect("added");
        let hash = typhon_engine::torrent::hex_encode(&ih);
        let mut original = race.manager.export_state(&ih).expect("exported");
        edit(&mut original);
        race.manager
            .remove_torrent(&ih, true)
            .expect("out of its engine");
        let params = serde_json::json!({
            "engine": "race", "category": "", "save_path": dst.display().to_string(),
            "record": serde_json::to_value(&original).unwrap(),
        })
        .to_string();
        let again = {
            let store = s.state.store.lock().unwrap();
            store
                .insert_torrent(&hash, "race", &blob, &root, "", 0.0, true, "")
                .unwrap();
            store
                .create_job(
                    "move_data",
                    &hash,
                    &params,
                    files.iter().map(|(_, l)| *l as i64).sum(),
                )
                .unwrap();
            store.claim_next_job().expect("claimed")
        };
        (s, ih, src.join("pair"), dst.join("pair"), again)
    }

    /// ⭐ A move stopped while it dropped the originals: one original is gone,
    /// its copy at the destination, the other is still there beside its whole
    /// copy. The resumed run does not move again what has already moved, and
    /// finishes: the torrent at the destination, the last original dropped.
    #[test]
    fn a_move_stopped_while_dropping_its_originals_is_finished_when_run_again() {
        let (s, ih, src, dst, again) = interrupted_pair_move("move-dropping-originals");
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::rename(src.join("a"), dst.join("a")).unwrap();
        std::fs::write(dst.join("b"), vec![2u8; 16384]).unwrap();

        move_data(&s.state, &again).expect("finished");

        assert_eq!(std::fs::read(dst.join("a")).unwrap(), vec![1u8; 16384]);
        assert_eq!(std::fs::read(dst.join("b")).unwrap(), vec![2u8; 16384]);
        assert!(
            !src.join("a").exists() && !src.join("b").exists(),
            "no original is left behind"
        );
        let t = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("back in race");
        assert_eq!(*t.save_path.read(), dst.parent().unwrap());
    }

    /// A file the torrent never had -- not downloaded, at neither place -- is
    /// not a file to move: the resumed run moves the others and finishes.
    #[test]
    fn a_resumed_move_steps_over_a_file_that_is_nowhere() {
        let (s, ih, src, dst, again) = interrupted_pair_move("move-file-nowhere");
        std::fs::remove_file(src.join("b")).unwrap();

        move_data(&s.state, &again).expect("finished");

        assert_eq!(std::fs::read(dst.join("a")).unwrap(), vec![1u8; 16384]);
        assert!(!src.join("a").exists());
        assert!(
            !src.join("b").exists() && !dst.join("b").exists(),
            "nothing was made of the missing file"
        );
        let t = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("back in race");
        assert_eq!(*t.save_path.read(), dst.parent().unwrap());
    }

    /// The same, with a record that has the first file's piece and not the
    /// second's: a file never downloaded is stepped over, the others move.
    #[test]
    fn a_resumed_move_steps_over_a_file_it_never_had() {
        let (s, ih, src, dst, again) =
            interrupted_pair_move_with("move-file-never-had", |rd| rd.bitfield = "80".into());
        std::fs::remove_file(src.join("b")).unwrap();

        move_data(&s.state, &again).expect("finished");

        assert_eq!(std::fs::read(dst.join("a")).unwrap(), vec![1u8; 16384]);
        assert!(!src.join("a").exists());
        assert!(!src.join("b").exists() && !dst.join("b").exists());
        let t = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("back in race");
        assert_eq!(*t.save_path.read(), dst.parent().unwrap());
    }

    /// ⭐ A file the record says held data, found at neither place, was lost
    /// while the job was stopped. The resumed run does not finish without it:
    /// it fails naming the file, puts back what had moved, deletes nothing,
    /// and the torrent is back in its engine where it was.
    #[test]
    fn a_resumed_move_stops_on_a_file_it_had_and_that_is_nowhere() {
        let (s, ih, src, dst, again) =
            interrupted_pair_move_with("move-file-lost", |rd| rd.bitfield = "c0".into());
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::rename(src.join("a"), dst.join("a")).unwrap();
        std::fs::remove_file(src.join("b")).unwrap();

        let err = move_data(&s.state, &again).expect_err("a file it had is lost");

        assert!(
            err.contains(&src.join("b").display().to_string()),
            "the lost file is named: {err}"
        );
        assert!(err.contains("lost"), "{err}");
        assert!(err.contains("given up"), "{err}");
        assert_eq!(
            std::fs::read(src.join("a")).expect("what had moved is back"),
            vec![1u8; 16384]
        );
        assert!(!dst.join("a").exists());
        assert!(
            !src.join("b").exists() && !dst.join("b").exists(),
            "nothing was made of the lost file"
        );
        let t = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("back in race");
        assert_eq!(
            *t.save_path.read(),
            src.parent().unwrap(),
            "at its old save path"
        );
    }

    /// A film, a subtitle of 384 bytes and a second film: piece 0 holds the
    /// first film and the whole subtitle, piece 1 the second film. The record
    /// has piece 0 only.
    const FILM_SUB_FILM: [(&str, usize); 3] = [("a", 16000), ("s", 384), ("b", 16384)];

    /// ⭐ A small selected file, inside a piece it shares with another file,
    /// had its bytes once that piece was had: lost, it stops the move like
    /// any other file the torrent had.
    #[test]
    fn a_resumed_move_stops_on_a_small_file_it_had_in_a_shared_piece() {
        let (s, ih, src, dst, again) =
            interrupted_files_move_with("move-sub-lost", &FILM_SUB_FILM, |rd| {
                rd.bitfield = "80".into()
            });
        std::fs::remove_file(src.join("s")).unwrap();

        let err = move_data(&s.state, &again).expect_err("the subtitle it had is lost");

        assert!(
            err.contains(&src.join("s").display().to_string()),
            "the lost file is named: {err}"
        );
        assert!(err.contains("given up"), "{err}");
        assert_eq!(
            std::fs::read(src.join("a")).unwrap(),
            vec![1u8; 16000],
            "nothing deleted"
        );
        assert_eq!(
            std::fs::read(src.join("b")).unwrap(),
            vec![3u8; 16384],
            "nothing deleted"
        );
        assert!(!dst.join("a").exists() && !dst.join("s").exists() && !dst.join("b").exists());
        let t = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("back in race");
        assert_eq!(
            *t.save_path.read(),
            src.parent().unwrap(),
            "at its old save path"
        );
    }

    /// The same subtitle, not selected: the shared piece was had for the film
    /// beside it, and says nothing of a file whose bytes were never wanted.
    /// Missing, it is stepped over and the move finishes.
    #[test]
    fn a_resumed_move_steps_over_an_unselected_file_in_a_shared_piece() {
        let (s, ih, src, dst, again) =
            interrupted_files_move_with("move-sub-unselected", &FILM_SUB_FILM, |rd| {
                rd.bitfield = "80".into();
                rd.download_order = Some(typhon_engine::torrent::piece_picker::DownloadOrder {
                    file_prio: vec![1, 0, 1],
                    ..Default::default()
                });
            });
        std::fs::remove_file(src.join("s")).unwrap();

        move_data(&s.state, &again).expect("finished");

        assert_eq!(std::fs::read(dst.join("a")).unwrap(), vec![1u8; 16000]);
        assert_eq!(std::fs::read(dst.join("b")).unwrap(), vec![3u8; 16384]);
        assert!(!src.join("s").exists() && !dst.join("s").exists());
        let t = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("back in race");
        assert_eq!(*t.save_path.read(), dst.parent().unwrap());
    }

    /// Whether a file had data is read off the pieces that cover it: for a
    /// selected file, a piece at its edge counts, one just past its end does
    /// not; for an unselected one, only a piece wholly inside it counts. A
    /// record that cannot say says no.
    #[test]
    fn a_file_had_data_when_a_piece_it_overlaps_was_had() {
        let rd =
            |seed_mode: bool, bitfield: &str| -> typhon_engine::torrent::fastresume::ResumeData {
                serde_json::from_value(serde_json::json!({
                "info_hash": "", "save_path": "", "seed_mode": seed_mode, "paused": false,
                "total_uploaded": 0, "total_downloaded": 0, "added_time": 0, "completed_time": 0,
                "bitfield": bitfield,
            }))
            .unwrap()
            };
        let file = |offset: u64, length: u64| typhon_engine::torrent::meta::FileEntry {
            path: "f".into(),
            offset,
            length,
        };
        let had = |seed_mode: bool, bitfield: &str, offset: u64, length: u64| {
            record_had_data(
                &rd(seed_mode, bitfield),
                100,
                1000,
                0,
                &file(offset, length),
            )
        };
        // File 1 of an order that selects file 0 and not file 1.
        let order = typhon_engine::torrent::piece_picker::DownloadOrder {
            file_prio: vec![1, 0],
            ..Default::default()
        };
        let with = |seed_mode: bool,
                    bitfield: &str,
                    total: u64,
                    index: usize,
                    offset: u64,
                    length: u64| {
            let mut r = rd(seed_mode, bitfield);
            r.download_order = Some(order.clone());
            record_had_data(&r, 100, total, index, &file(offset, length))
        };
        let unsel = |bitfield: &str, offset: u64, length: u64| {
            with(false, bitfield, 1000, 1, offset, length)
        };
        // Selected by the order: as with no order at all.
        assert!(with(false, "40", 1000, 0, 0, 150), "priority 1 is selected");
        // Not selected: a piece shared with the next file is not its own.
        assert!(!unsel("40", 0, 150) && unsel("80", 0, 150));
        assert!(!unsel("40", 150, 150) && unsel("20", 150, 150));
        assert!(unsel("40", 0, 250), "piece 1 is wholly inside [0, 250)");
        assert!(
            !unsel("20", 250, 10) && !unsel("ff", 250, 10),
            "inside one piece, no piece of its own"
        );
        assert!(!with(true, "", 1000, 1, 250, 10), "even complete");
        assert!(with(true, "", 1000, 1, 200, 100));
        // The torrent's last piece is short: [900, 950) holds all of it.
        assert!(
            with(false, "0040", 950, 1, 900, 50),
            "the short last piece is wholly inside"
        );
        assert!(
            !with(false, "0040", 1000, 1, 900, 50),
            "a full piece 9 is not"
        );
        // a = [0,150) and b = [150,300) share piece 1.
        assert!(
            had(false, "40", 0, 150) && had(false, "40", 150, 150),
            "a shared piece is had by both files"
        );
        assert!(had(false, "80", 0, 150) && !had(false, "80", 150, 150));
        assert!(!had(false, "20", 0, 150) && had(false, "20", 150, 150));
        // A piece just past either end of the file is not one of its pieces.
        assert!(!had(false, "40", 0, 100), "ends where piece 1 starts");
        assert!(!had(false, "a0", 100, 100), "between pieces 0 and 2");
        assert!(had(false, "20", 250, 10), "inside piece 2");
        // The second hex digit: piece 4 is its high bit.
        assert!(had(false, "08", 400, 50));
        assert!(!had(false, "f7", 400, 50), "every piece but 4");
        assert!(had(false, "04", 500, 1) && had(false, "01", 700, 1));
        assert!(!had(false, "fe", 700, 1));
        // A record that cannot say: no bitfield, a short one, one not hex.
        assert!(!had(false, "", 0, 150));
        assert!(!had(false, "ff", 800, 10), "past the bitfield's end");
        assert!(had(false, "ff", 0, 10));
        assert!(!had(false, "fff", 0, 10), "odd length");
        assert!(!had(false, "fg", 0, 10), "not hex");
        // Seed mode: complete, no bitfield.
        assert!(had(true, "", 300, 10));
        // An empty file holds nothing to have.
        assert!(!had(true, "", 0, 0) && !had(false, "ff", 0, 0) && !had(false, "ff", 100, 0));
    }

    /// A graduation of a two-file torrent, a cancelled before it reaches its
    /// second file. The first file's two places are set by the caller.
    fn cancelled_pair(
        tag: &str,
        stop_first: bool,
        prepare: impl FnOnce(&std::path::Path, &std::path::Path),
    ) -> (TestState, std::path::PathBuf, std::path::PathBuf, String) {
        let s = state_from(tag, "");
        let src = s.dir.join("race-data");
        let dst = s.dir.join("hoard-data");
        std::fs::create_dir_all(src.join("pair")).unwrap();
        std::fs::write(src.join("pair").join("a"), vec![1u8; 16384]).unwrap();
        std::fs::write(src.join("pair").join("b"), vec![2u8; 16384]).unwrap();
        let (hash, _) = crate::api::add_torrent_bytes(
            &s.state,
            &two_file_torrent_bytes(),
            "",
            &src.display().to_string(),
            "",
            true,
            true,
            "race",
        )
        .expect("added");
        let params = job(&hash, &dst).params;
        let running = {
            let store = s.state.store.lock().unwrap();
            store.create_job("graduate", &hash, &params, 32768).unwrap();
            store.claim_next_job().expect("claimed")
        };
        let run = if stop_first {
            STOP_AFTER_LEAVING_SOURCE.with(|c| c.set(true));
            graduate(&s.state, &running).expect_err("stopped where a crash would");
            let store = s.state.store.lock().unwrap();
            store.requeue_running_jobs();
            store.claim_next_job().expect("claimed again")
        } else {
            running
        };
        prepare(&src.join("pair"), &dst.join("pair"));
        s.state.store.lock().unwrap().cancel_job(&run.id);
        let err = graduate(&s.state, &run).expect_err("cancelled");
        (s, src, dst, err)
    }

    /// A resumed graduation does not count as moved a file it finds at neither
    /// place: should it have to undo, there is nothing of it to carry back.
    #[test]
    fn a_resumed_graduation_does_not_carry_back_a_file_that_is_nowhere() {
        let (s, src, dst, err) = cancelled_pair("grad-nowhere", true, |from, _to| {
            std::fs::remove_file(from.join("a")).unwrap();
        });
        assert!(err.contains("cancelled"), "{err}");
        assert!(
            err.contains("rolled back"),
            "a clean undo, not a failed carry-back: {err}"
        );
        assert!(!err.contains("did not move back"), "{err}");
        assert!(std::fs::read(src.join("pair").join("b")).is_ok());
        assert!(!dst.join("pair").join("a").exists());
        let _ = s;
    }

    /// A graduation that is not a resumed one does not count as its own a file
    /// that sits at the destination while the source has none: undoing must not
    /// carry that file anywhere.
    #[test]
    fn a_fresh_graduation_does_not_carry_back_a_file_that_was_already_at_its_destination() {
        let (s, src, dst, err) = cancelled_pair("grad-already-there", false, |from, to| {
            std::fs::remove_file(from.join("a")).unwrap();
            std::fs::create_dir_all(to).unwrap();
            std::fs::write(to.join("a"), b"somebody else's a").unwrap();
        });
        assert!(err.contains("cancelled"), "{err}");
        assert_eq!(
            std::fs::read(dst.join("pair").join("a"))
                .expect("the file at the destination is still there"),
            b"somebody else's a"
        );
        assert!(
            !src.join("pair").join("a").exists(),
            "nothing was carried to the source"
        );
        assert!(src.join("pair").join("b").exists());
        let _ = s;
    }
}

#[cfg(test)]
#[path = "jobsrun_failure_tests.rs"]
mod move_failure_tests;

#[cfg(test)]
#[path = "jobsrun_loss_tests.rs"]
mod move_loss_tests;
