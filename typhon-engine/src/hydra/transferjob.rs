//! Runs a transfer (`transfer`) from the side that asked for it: a `transfer`
//! job pushes a torrent to a node, or pulls one from it.
//!
//! A job waits rather than works, as a fast move does, so that hours of copying
//! never hold the runner every local move queues behind. Its `phase` is what a
//! restart goes by:
//!
//! - `copying`: the pieces go over, the copy they come from keeps running.
//! - `frozen`: that copy is stopped, and the last pieces go over.
//! - `committing`: the other side was told to take over, and may have. The copy
//!   here stays stopped until it says so: never both, never neither.
//! - `cleanup`: it has. The copy that moved goes.

use crate::api::AppState;
use crate::nodes::Wire;
use crate::store::{Job, Node};
use crate::transfer::{self, Record, Refused};
use futures::StreamExt;
use reqwest::Method;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use typhon_engine::torrent::meta::{TorrentMeta, TorrentState};

pub const KIND: &str = "transfer";

/// Param of a move to a node that had files of the torrent already: they may be
/// the very ones of the copy that leaves, so those stay.
pub const KEEP_FILES: &str = "keep_files";

/// How often the waiting jobs are looked at.
const TICK: Duration = Duration::from_secs(5);

/// Transfers run side by side; the others wait their turn.
static RUNNING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

/// Jobs a task is on.
static BUSY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

/// Nodes that did not answer, and when: one that is away is tried less often,
/// or a hundred moves to it would keep every other waiting.
static AWAY: LazyLock<Mutex<HashMap<String, std::time::Instant>>> = LazyLock::new(Default::default);

const AWAY_FOR: Duration = Duration::from_secs(30);

/// Bytes on their way at once, whatever the size of a piece.
const IN_FLIGHT: u64 = 32 << 20;

/// How often a damaged piece is sent again.
const PIECE_TRIES: u32 = 3;

/// Why a run stops short.
#[derive(Debug, PartialEq)]
pub(crate) enum Stop {
    /// Nothing is lost: again at a later tick.
    Later(String),
    /// It cannot end well: the copy that was to move goes on as before.
    Failed(String),
    /// The job is no longer waiting: somebody cancelled it.
    Cancelled,
}

fn later(why: impl Into<String>) -> Stop {
    Stop::Later(why.into())
}

fn failed(why: impl Into<String>) -> Stop {
    Stop::Failed(why.into())
}

/// A refusal of this node's own side.
fn of_refusal(r: Refused) -> Stop {
    match r.0.as_u16() {
        503 | 507 | 500 => later(r.1),
        _ => failed(r.1),
    }
}

fn why_of(status: u16, v: &Value) -> String {
    match v["error"].as_str() {
        Some(e) => e.to_string(),
        None => format!("HTTP {status}"),
    }
}

/// What the other side answered, when it is not a yes.
fn of_status(status: u16, v: &Value) -> Stop {
    let why = why_of(status, v);
    match status {
        401 | 403 => later("the node refuses this node's API key"),
        // Checking, full, or in trouble: each can end.
        408 | 409 | 429 | 500..=599 => later(why),
        _ => failed(why),
    }
}

struct Run<'a> {
    state: &'a AppState,
    job: &'a Job,
    id: String,
    node: String,
    /// The engine here the torrent leaves, or the one it enters when pulled.
    here: String,
    /// The same on the node; empty lets its category decide.
    there: String,
    category: String,
    moves: bool,
    pull: bool,
    phase: String,
    /// A piece of the copy it comes from could not be read: that disk is no
    /// reason to delete what has arrived.
    unreadable: AtomicBool,
}

impl<'a> Run<'a> {
    fn of(state: &'a AppState, job: &'a Job) -> Self {
        let p: Value = serde_json::from_str(&job.params).unwrap_or_default();
        let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
        let pull = p["pull"] == true;
        let (from, to) = (s("from_engine"), s("engine"));
        let (here, there) = if pull { (to, from) } else { (from, to) };
        Run {
            state,
            job,
            id: s("id"),
            node: s("node"),
            here,
            there,
            category: s("category"),
            moves: s("then") == "remove",
            pull,
            phase: s("phase"),
            unreadable: AtomicBool::new(false),
        }
    }

    fn store(&self) -> crate::store::StoreGuard<'_> {
        self.state.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wire(&self) -> Result<Wire, Stop> {
        let node = self.store().node(&self.node).ok().flatten();
        let node = node.ok_or_else(|| later(format!("no node named {} any more", self.node)))?;
        Wire::to(&node.url, &node.api_key).map_err(Stop::Later)
    }

    fn advance(&self, phase: &str) -> Result<(), Stop> {
        if self.store().advance_waiting_job(&self.job.id, phase) {
            Ok(())
        } else {
            Err(Stop::Cancelled)
        }
    }

    /// Keep what has arrived with the job, and let it wait as long again.
    fn progressed(&self, held: u64) -> Result<(), Stop> {
        let waiting = self
            .store()
            .job(&self.job.id)
            .is_some_and(|j| j.state == "waiting");
        if !waiting {
            return Err(Stop::Cancelled);
        }
        crate::store::log_store(
            "job_progress",
            self.store().job_progress(&self.job.id, held as i64),
        );
        let until = transfer::now() + crate::nodes::HANDOFF_WAIT_SECS;
        crate::api::set_job_param(self.state, &self.job.id, "deadline", json!(until));
        Ok(())
    }

    /// Send `todo` through `one`, several at a time, counting from `held`.
    async fn copy<F, Fut>(
        &self,
        meta: &TorrentMeta,
        todo: &[u32],
        mut held: u64,
        one: F,
    ) -> Result<(), Stop>
    where
        F: Fn(u32) -> Fut,
        Fut: std::future::Future<Output = Result<(), Stop>>,
    {
        let width = (IN_FLIGHT / (meta.piece_length as u64).max(1)).clamp(1, 16) as usize;
        let one = &one;
        // After a failure no more are started, and those on their way land:
        // what has arrived need not be sent again.
        let stopped = AtomicBool::new(false);
        let todo = todo.iter().copied();
        let mut sent = futures::stream::iter(todo.take_while(|_| !stopped.load(Relaxed)))
            .map(|i| async move { one(i).await.map(|()| i) })
            .buffer_unordered(width);
        let mut told = std::time::Instant::now();
        let (mut moved, mut first) = (false, None);
        while let Some(r) = sent.next().await {
            match r {
                Ok(i) => held += meta.piece_size(i) as u64,
                Err(stop) => {
                    stopped.store(true, Relaxed);
                    first.get_or_insert(stop);
                    continue;
                }
            }
            moved = true;
            if told.elapsed() >= Duration::from_secs(1) {
                self.progressed(held)?;
                told = std::time::Instant::now();
            }
        }
        if moved {
            self.progressed(held)?;
        }
        first.map_or(Ok(()), Err)
    }

    async fn run(&self) -> Result<(), Stop> {
        if self.pull {
            self.run_pull().await
        } else {
            self.run_push().await
        }
    }

    // -- push ---------------------------------------------------------------

    async fn run_push(&self) -> Result<(), Stop> {
        if self.phase == "cleanup" {
            return self.clean_up().await;
        }
        let wire = self.wire()?;
        let told = self.phase == "committing";
        if told && self.taken_there(&wire).await? {
            return self.clean_up().await;
        }
        if told {
            if let Some(record) = transfer::last_record(self.state, &self.id) {
                return self.commit_without_source(&wire, &record).await;
            }
        }
        let t = crate::api::find_copy(self.state, &self.here, &self.job.info_hash)
            .ok_or_else(|| failed("the torrent is no longer in the engine it was to leave"))?;
        if t.is_being_checked() {
            return Err(later("the torrent is being checked"));
        }
        let there = prepare_there(self.state, &wire, &self.id, &self.here, &t, self).await?;
        let Some(mut held) = there else {
            // Only the answer was lost. A move asks that before anything else.
            return if self.moves {
                Err(later("the node has just taken the torrent over"))
            } else {
                Ok(())
            };
        };
        held = self.push_pieces(&wire, &t, held).await?;
        if !self.moves {
            let record = Record::of(self.state, &self.here, &t)
                .map_err(Stop::Later)?
                .without_history();
            // What was sent, should it have gained a piece since.
            let record = Record {
                pieces: transfer::hex(&held),
                ..record
            };
            return self.commit_there(&wire, &record).await;
        }
        // Everything it holds is there: from here on it stops, for as long as
        // the last pieces and one answer take.
        // Told once, it stays told: a commit that is slow there may still go
        // through, so nothing here may take the phase back.
        let phase = if told { "committing" } else { "frozen" };
        let job = Some((self.job.id.as_str(), phase));
        let record = transfer::freeze(self.state, &self.id, &self.here, &self.job.info_hash, job)
            .await
            .map_err(|r| match r.0.as_u16() {
                404 => Stop::Cancelled,
                _ => later(r.1),
            })?;
        self.push_pieces(&wire, &t, held).await?;
        self.advance("committing")?;
        self.commit_there(&wire, &record).await?;
        self.clean_up().await
    }

    /// The copy here was removed when the node had been told to take over. With
    /// all of its pieces there, its last record is all that is missing.
    async fn commit_without_source(&self, wire: &Wire, record: &Record) -> Result<(), Stop> {
        let (status, v) = wire
            .json(Method::GET, &format!("/api/transfers/{}", self.id), None)
            .await
            .map_err(Stop::Later)?;
        if status == 200 && v["checking"] == true {
            return Err(later("the node is checking the files it found"));
        }
        if status == 200 && v["state"] == "receiving" {
            let unhex = |s: &str| crate::nodes::unhex(s).unwrap_or_default();
            let there = unhex(v["pieces"].as_str().unwrap_or_default());
            let lacks = transfer::lacking(&unhex(&record.pieces), &there);
            if lacks.iter().any(|b| *b != 0) {
                return Err(failed("the torrent was removed before all of it had gone"));
            }
        }
        self.commit_there(wire, record).await?;
        self.clean_up().await
    }

    /// Send what the node lacks of what the copy here holds. What it then holds.
    async fn push_pieces(
        &self,
        wire: &Wire,
        t: &Arc<TorrentState>,
        there: Vec<u8>,
    ) -> Result<Vec<u8>, Stop> {
        let mine = t.held_bitfield();
        let n = t.meta.num_pieces();
        let has: HashSet<u32> = transfer::pieces_of(&there, n).into_iter().collect();
        let wanted = transfer::pieces_of(&mine, n);
        let todo: Vec<u32> = wanted
            .iter()
            .copied()
            .filter(|i| !has.contains(i))
            .collect();
        let held = transfer::bytes_of(&t.meta, &wanted) - transfer::bytes_of(&t.meta, &todo);
        self.copy(&t.meta, &todo, held, |i| async move {
            let path = format!("/api/transfers/{}/pieces/{i}", self.id);
            for left in (0..PIECE_TRIES).rev() {
                let data = transfer::read_piece(t, i).await.map_err(|why| {
                    self.unreadable.store(true, Relaxed);
                    Stop::Failed(why)
                })?;
                let (status, v) = wire.put(&path, data).await.map_err(Stop::Later)?;
                match status {
                    200 => return Ok(()),
                    422 if left > 0 => continue,
                    _ => return Err(of_status(status, &v)),
                }
            }
            Err(failed(format!("piece {i} arrives damaged")))
        })
        .await?;
        Ok(mine)
    }

    async fn commit_there(&self, wire: &Wire, record: &Record) -> Result<(), Stop> {
        let path = format!("/api/transfers/{}/commit", self.id);
        let (status, v) = wire
            .json(Method::POST, &path, Some(&json!(record)))
            .await
            .map_err(Stop::Later)?;
        match status {
            200 if v["state"] == "done" => Ok(()),
            // It may have taken it over before it failed: asked again.
            404 | 410 if self.taken_there(wire).await? => Ok(()),
            400 | 404 | 410 | 413 | 422 => Err(failed(why_of(status, &v))),
            _ => Err(later(why_of(status, &v))),
        }
    }

    /// Whether the node has taken the torrent over, when it says so. No answer
    /// is no verdict.
    async fn taken_there(&self, wire: &Wire) -> Result<bool, Stop> {
        let (status, v) = wire
            .json(Method::GET, &format!("/api/transfers/{}", self.id), None)
            .await
            .map_err(Stop::Later)?;
        match (status, v["state"].as_str()) {
            (200, Some("done")) => Ok(true),
            (200, Some("receiving" | "preparing")) => Ok(false),
            (200, _) => Err(in_place(&v)),
            (404, _) if v["error"].is_string() => Ok(false),
            _ => Err(later(why_of(status, &v))),
        }
    }

    async fn clean_up(&self) -> Result<(), Stop> {
        self.advance("cleanup")?;
        // As it is now: the node may have said so in this very run.
        let job = self.store().job(&self.job.id);
        let p: Value = job
            .and_then(|j| serde_json::from_str(&j.params).ok())
            .unwrap_or_default();
        transfer::release(self.state, &self.id, p[KEEP_FILES] == true)
            .await
            .map(|_| ())
            .map_err(Stop::Later)
    }

    // -- pull ---------------------------------------------------------------

    fn source(&self, what: &str) -> String {
        format!(
            "/api/transfer-source/{}{what}?engine={}&id={}",
            self.job.info_hash, self.there, self.id
        )
    }

    async fn run_pull(&self) -> Result<(), Stop> {
        let wire = self.wire()?;
        let local = transfer::status(self.state, &self.id).map_err(of_refusal)?;
        let keep = local["found_files"] == true;
        if local["state"] == "done" {
            return self.release_there(&wire, keep).await;
        }
        if local["state"] == "missing" {
            return Err(in_place(&local));
        }
        if local["state"] != "receiving" || local["checking"] == true {
            return Err(later("the files found here are being checked"));
        }
        let (status, v) = wire
            .json(Method::GET, &self.source(""), None)
            .await
            .map_err(Stop::Later)?;
        if status != 200 {
            return Err(of_status(status, &v));
        }
        if v["checking"] == true {
            return Err(later(
                "the torrent is being checked on the node that has it",
            ));
        }
        let mut record = record_in(&v)?;
        self.pull_pieces(&wire, &record).await?;
        if self.moves {
            let (status, v) = wire
                .json(Method::POST, &self.source("/freeze"), None)
                .await
                .map_err(Stop::Later)?;
            if status != 200 {
                return Err(of_status(status, &v));
            }
            record = record_in(&v)?;
            self.pull_pieces(&wire, &record).await?;
        } else {
            record = record.without_history();
        }
        self.advance("committing")?;
        transfer::commit_read(self.state, &self.id, record)
            .await
            .map_err(of_refusal)?;
        self.release_there(&wire, keep).await
    }

    async fn pull_pieces(&self, wire: &Wire, record: &Record) -> Result<(), Stop> {
        let t = crate::api::find_copy(self.state, &self.here, &self.job.info_hash)
            .ok_or_else(|| failed("the torrent was removed while it arrived"))?;
        let n = t.meta.num_pieces();
        let offered = crate::nodes::unhex(&record.pieces).unwrap_or_default();
        let has: HashSet<u32> = transfer::pieces_of(&t.held_bitfield(), n)
            .into_iter()
            .collect();
        let wanted = transfer::pieces_of(&offered, n);
        let todo: Vec<u32> = wanted
            .iter()
            .copied()
            .filter(|i| !has.contains(i))
            .collect();
        let held = transfer::bytes_of(&t.meta, &wanted) - transfer::bytes_of(&t.meta, &todo);
        let max = t.meta.piece_length as usize;
        self.copy(&t.meta, &todo, held, |i| async move {
            for left in (0..PIECE_TRIES).rev() {
                let path = self.source(&format!("/pieces/{i}"));
                let (status, data) = wire.get(&path, max).await.map_err(Stop::Later)?;
                if status != 200 {
                    self.unreadable.fetch_or(status == 422, Relaxed);
                    let v = serde_json::from_slice(&data).unwrap_or_default();
                    return Err(of_status(status, &v));
                }
                match transfer::take_piece(self.state, &self.id, i, data).await {
                    Ok(()) => return Ok(()),
                    Err(r) if r.0.as_u16() == 422 && left > 0 => continue,
                    Err(r) => return Err(of_refusal(r)),
                }
            }
            Err(failed(format!("piece {i} arrives damaged")))
        })
        .await
    }

    async fn release_there(&self, wire: &Wire, keep: bool) -> Result<(), Stop> {
        if !self.moves {
            return Ok(());
        }
        let mut path = self.source("/release");
        if keep {
            path += "&keep_files=1";
        }
        let (status, v) = wire
            .json(Method::POST, &path, None)
            .await
            .map_err(Stop::Later)?;
        if status == 200 {
            Ok(())
        } else {
            Err(later(why_of(status, &v)))
        }
    }

    // -- stopping short -------------------------------------------------------

    /// Undo what can be: what was received goes, unless it may be the last copy
    /// (`transfer::give_up`), and the copy that was to move runs again. `sure`:
    /// only once the node says it gave the transfer up. `None`: not undone;
    /// otherwise whether what was received stays.
    async fn back_out(&self, sure: bool) -> Option<bool> {
        if self.pull {
            return self.back_out_pull(sure).await;
        }
        let still = self.still_here().await;
        let path = format!("/api/transfers/{}", self.id);
        let body = json!({"held": transfer::hex(&still)});
        // Should it never hear of this, the node gives the transfer up in a day.
        let given_up = match self.wire() {
            Ok(wire) => {
                self.try_hard(|| wire.json(Method::DELETE, &path, Some(&body)))
                    .await
            }
            Err(_) => None,
        };
        if sure && given_up.is_none() {
            return None;
        }
        if let Err(why) = transfer::thaw(self.state, &self.id).await {
            tracing::error!(hash = %self.job.info_hash, why = %why, "a torrent that was to move could not be started again");
        }
        Some(given_up.map_or(still.is_empty(), |v| v["status"] == "left"))
    }

    async fn back_out_pull(&self, sure: bool) -> Option<bool> {
        let (mut thawed, mut still) = (!self.moves, Vec::new());
        if let Ok(wire) = self.wire() {
            let path = self.source("/thaw");
            thawed = thawed
                || self
                    .try_hard(|| wire.json(Method::POST, &path, None))
                    .await
                    .is_some();
            let path = self.source("") + "&held=1";
            if !self.unreadable.load(Relaxed) {
                let v = self.try_hard(|| wire.json(Method::GET, &path, None)).await;
                still = v
                    .and_then(|v| crate::nodes::unhex(v["held"].as_str()?))
                    .unwrap_or_default();
            }
        }
        if sure && !thawed {
            return None;
        }
        if !thawed {
            tracing::warn!(hash = %self.job.info_hash, node = %self.node, "the node cannot be told that the move was cancelled: its copy may still be stopped there");
        }
        let (state, id) = (self.state.clone(), self.id.clone());
        let r = tokio::task::spawn_blocking(move || transfer::give_up(&state, &id, &still)).await;
        match r {
            Ok(Ok(left)) => Some(left),
            Ok(Err(e)) => {
                tracing::warn!(hash = %self.job.info_hash, why = %e.1, "a cancelled transfer was not taken out");
                Some(true)
            }
            Err(_) => Some(true),
        }
    }

    /// The pieces the copy here still has on its disk.
    async fn still_here(&self) -> Vec<u8> {
        let t = crate::api::find_copy(self.state, &self.here, &self.job.info_hash);
        match t.filter(|_| !self.unreadable.load(Relaxed)) {
            Some(t) => tokio::task::spawn_blocking(move || transfer::still_held(&t))
                .await
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }

    /// What the node answers once it says yes, asked a few times.
    async fn try_hard<F, Fut>(&self, call: F) -> Option<Value>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<(u16, Value), String>>,
    {
        for pause in [0, 1, 3] {
            tokio::time::sleep(Duration::from_secs(pause)).await;
            match call().await {
                Ok((status, v)) if status < 500 => return (status == 200).then_some(v),
                _ => {}
            }
        }
        None
    }
}

fn record_in(v: &Value) -> Result<Record, Stop> {
    serde_json::from_value(v["record"].clone())
        .map_err(|e| failed(format!("the node's record does not read: {e}")))
}

/// Have the node expect the torrent. What it holds of it already; `None` once it
/// has taken it over.
async fn prepare_there(
    state: &AppState,
    wire: &Wire,
    id: &str,
    engine: &str,
    t: &Arc<TorrentState>,
    to: &Run<'_>,
) -> Result<Option<Vec<u8>>, Stop> {
    let v = ask_to_prepare(state, wire, id, engine, t, &to.there, &to.category)
        .await
        .map_err(|(status, why)| match status {
            0 => later(why),
            s => of_status(s, &json!({"error": why})),
        })?;
    if v["found_files"] == true {
        crate::api::set_job_param(state, &to.job.id, KEEP_FILES, json!(true));
    }
    match v["state"].as_str() {
        Some("receiving") if v["checking"] == true => {
            Err(later("the node is checking the files it found"))
        }
        Some("receiving") => crate::nodes::unhex(v["pieces"].as_str().unwrap_or_default())
            .map(Some)
            .ok_or_else(|| failed("the node did not say what it holds")),
        Some("done") => Ok(None),
        _ => Err(in_place(&v)),
    }
}

/// Taken over there, and not to be relied on yet.
fn in_place(v: &Value) -> Stop {
    later(
        v["error"]
            .as_str()
            .unwrap_or("the node is putting the torrent in place"),
    )
}

/// `Err` with status 0: no answer.
async fn ask_to_prepare(
    state: &AppState,
    wire: &Wire,
    id: &str,
    engine: &str,
    t: &Arc<TorrentState>,
    there: &str,
    category: &str,
) -> Result<Value, (u16, String)> {
    let hash = typhon_engine::torrent::hex_encode(&t.info_hash);
    let blob = {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        store.torrent_blob(&hash).ok().flatten()
    };
    let blob = blob.ok_or((404, "its .torrent is not in the store".to_string()))?;
    let record = Record::of(state, engine, t).map_err(|e| (0, e))?;
    let held = transfer::pieces_of(&t.held_bitfield(), t.meta.num_pieces());
    let request = json!(transfer::Request {
        version: transfer::VERSION,
        id: id.into(),
        category: category.into(),
        engine: there.into(),
        bytes: transfer::bytes_of(&t.meta, &held),
        tags: record.tags,
        order: record.order,
        renames: record.renames,
    });
    let (status, v) = wire
        .prepare(&request, crate::api::with_live_trackers(t, blob))
        .await
        .map_err(|why| (0, why))?;
    match status {
        200 => Ok(v),
        _ => Err((status, why_of(status, &v))),
    }
}

// ---------------------------------------------------------------------------
// Starting one
// ---------------------------------------------------------------------------

fn new_id() -> String {
    transfer::hex(&rand::random::<[u8; 16]>())
}

/// Whether a node speaks transfers. `Err`: it did not answer.
pub async fn spoken_by(node: &Node) -> Result<bool, String> {
    let wire = Wire::to(&node.url, &node.api_key)?;
    let (status, v) = wire.json(Method::GET, "/api/transfers", None).await?;
    match status {
        200 => Ok(v["version"] == transfer::VERSION),
        404 | 405 | 410 => Ok(false),
        401 | 403 => Err("the node refuses this node's API key".into()),
        _ => Err(why_of(status, &v)),
    }
}

/// What an older node is refused with.
pub const TOO_OLD: &str = "this node is too old to take or give a torrent directly: update it, or \
                           choose a fast move, which downloads from the swarm";

/// Move (`then` = `remove`) or duplicate a torrent of this node to another,
/// directly. Refused at once when the node would not take it.
pub async fn push(
    state: &AppState,
    node: &Node,
    from_engine: &str,
    t: &Arc<TorrentState>,
    engine: &str,
    category: &str,
    then: &str,
) -> Result<Value, Refused> {
    let gateway = |why: String| Refused(axum::http::StatusCode::BAD_GATEWAY, why);
    if !spoken_by(node).await.map_err(gateway)? {
        return Err(Refused(axum::http::StatusCode::CONFLICT, TOO_OLD.into()));
    }
    let wire = Wire::to(&node.url, &node.api_key).map_err(gateway)?;
    let id = new_id();
    let v = ask_to_prepare(state, &wire, &id, from_engine, t, engine, category)
        .await
        .map_err(|(status, why)| {
            let status = axum::http::StatusCode::from_u16(status)
                .ok()
                .filter(|s| s.is_client_error())
                .unwrap_or(axum::http::StatusCode::BAD_GATEWAY);
            Refused(status, why)
        })?;
    let hash = typhon_engine::torrent::hex_encode(&t.info_hash);
    let job = start(
        state,
        &hash,
        t,
        json!({
            "node": node.name, "engine": engine, "from_engine": from_engine,
            "category": category, "then": then, "id": id,
            KEEP_FILES: v["found_files"] == true,
            "target": target_name(&node.name, v["engine"].as_str().unwrap_or(engine)),
        }),
    )?;
    Ok(json!({
        "status": "ok", "mode": "direct", "info_hash": hash, "then": then, "job": job,
        "left_behind": v["left_behind"],
    }))
}

fn target_name(node: &str, engine: &str) -> String {
    if engine.is_empty() {
        node.to_string()
    } else {
        format!("{node}-{engine}")
    }
}

/// Take a torrent from a node, directly. `then`: `keep` leaves the node its
/// copy, `remove` moves it here.
#[allow(clippy::too_many_arguments)]
pub async fn pull(
    state: &AppState,
    node: &Node,
    from_engine: &str,
    hash: &str,
    blob: &[u8],
    engine: &str,
    category: &str,
    then: &str,
) -> Result<Value, Refused> {
    let gateway = |why: String| Refused(axum::http::StatusCode::BAD_GATEWAY, why);
    if !spoken_by(node).await.map_err(gateway)? {
        return Err(Refused(axum::http::StatusCode::CONFLICT, TOO_OLD.into()));
    }
    let wire = Wire::to(&node.url, &node.api_key).map_err(gateway)?;
    let path = format!("/api/transfer-source/{hash}?engine={from_engine}");
    let (status, v) = wire.json(Method::GET, &path, None).await.map_err(gateway)?;
    if status != 200 {
        return Err(gateway(why_of(status, &v)));
    }
    let record: Record = serde_json::from_value(v["record"].clone())
        .map_err(|e| gateway(format!("the node's record does not read: {e}")))?;
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(blob).map_err(gateway)?;
    let offered = crate::nodes::unhex(&record.pieces).unwrap_or_default();
    let request = transfer::Request {
        version: transfer::VERSION,
        id: new_id(),
        category: category.into(),
        engine: engine.into(),
        bytes: transfer::bytes_of(&meta, &transfer::pieces_of(&offered, meta.num_pieces())),
        tags: record.tags,
        order: record.order,
        renames: record.renames,
    };
    let v = transfer::prepare(state, &request, blob).await?;
    let here = v["engine"].as_str().unwrap_or(engine).to_string();
    let t = crate::api::find_copy(state, &here, hash)
        .ok_or_else(|| gateway("the torrent is gone".into()))?;
    let job = start(
        state,
        hash,
        &t,
        json!({
            "pull": true, "node": node.name, "engine": here, "from_engine": from_engine,
            "then": then, "id": request.id, "target": here,
        }),
    )
    .inspect_err(|_| {
        let _ = transfer::cancel(state, &request.id);
    })?;
    Ok(json!({
        "status": "ok", "mode": "direct", "info_hash": hash, "name": t.meta.name,
        "engine": here, "from": node.name, "then": then, "job": job,
        "left_behind": v["left_behind"],
    }))
}

fn start(
    state: &AppState,
    hash: &str,
    t: &TorrentState,
    mut params: Value,
) -> Result<String, Refused> {
    params["name"] = json!(t.meta.name);
    params["phase"] = json!("copying");
    params["mode"] = json!("direct");
    params["deadline"] = json!(transfer::now() + crate::nodes::HANDOFF_WAIT_SECS);
    let id = {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        store.create_waiting_job(KIND, hash, &params.to_string(), t.meta.total_size as i64)
    }
    .map_err(|e| {
        Refused(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("the move could not be recorded, nothing was changed here: {e}"),
        )
    })?;
    WAKE.notify_one();
    Ok(id)
}

static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

// ---------------------------------------------------------------------------
// Running them
// ---------------------------------------------------------------------------

pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        recover(&state).await;
        let mut tidied = None::<std::time::Instant>;
        loop {
            if tidied.is_none_or(|t| t.elapsed() > Duration::from_secs(600)) {
                let st = state.clone();
                let _ = tokio::task::spawn_blocking(move || transfer::tidy(&st)).await;
                tidied = Some(std::time::Instant::now());
            }
            for job in waiting(&state) {
                let p: Value = serde_json::from_str(&job.params).unwrap_or_default();
                let away = AWAY.lock().unwrap_or_else(|e| e.into_inner());
                let node = p["node"].as_str().unwrap_or_default();
                // Not the ones whose torrent is stopped until the node answers.
                if p["phase"] == "copying" && away.get(node).is_some_and(|t| t.elapsed() < AWAY_FOR)
                {
                    continue;
                }
                drop(away);
                let state = state.clone();
                tokio::spawn(async move { run_one(&state, &job).await });
            }
            tokio::select! {
                _ = WAKE.notified() => {}
                on = crate::shutdown::sleep(TICK) => if !on { return },
            }
        }
    });
}

fn waiting(state: &AppState) -> Vec<Job> {
    let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
    store.waiting_jobs(KIND)
}

/// Let go of the copies held for a job that ended while the daemon stopped.
async fn recover(state: &AppState) {
    let held: Vec<(String, String)> = {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        let rows = store.transfers_in("out", &["frozen"]).unwrap_or_default();
        rows.into_iter()
            .filter_map(|r| {
                // None for a copy a node pulls: that node has the job.
                let p: Value = serde_json::from_str(&r.params).ok()?;
                let over = store
                    .job(p["job"].as_str()?)
                    .is_none_or(|j| j.state != "waiting");
                over.then_some((r.id, r.info_hash))
            })
            .collect()
    };
    for (id, hash) in held {
        if let Err(why) = transfer::thaw(state, &id).await {
            tracing::error!(hash = %hash, why = %why, "a torrent that was to move could not be started again");
        }
    }
}

/// Take `job` as far as it goes now.
pub(crate) async fn run_one(state: &AppState, job: &Job) {
    if !BUSY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(job.id.clone())
    {
        return;
    }
    struct Free<'a>(&'a str);
    impl Drop for Free<'_> {
        fn drop(&mut self) {
            BUSY.lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(self.0);
        }
    }
    let _free = Free(&job.id);
    let queued = std::time::Instant::now();
    let _turn = RUNNING.acquire().await;
    let queued = queued.elapsed().as_secs() as i64;
    // As it is now: it may have waited its turn for hours.
    let fresh = {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        store.job(&job.id).filter(|j| j.state == "waiting")
    };
    let Some(job) = fresh else { return };
    if queued > 0 {
        // Waiting for its turn is not waiting for the node.
        let p: Value = serde_json::from_str(&job.params).unwrap_or_default();
        if let Some(d) = p["deadline"].as_i64() {
            crate::api::set_job_param(state, &job.id, "deadline", json!(d + queued));
        }
    }
    let run = Run::of(state, &job);
    let stop = match run.run().await {
        Ok(()) => {
            let store = run.store();
            crate::store::log_store("job_progress", store.job_progress(&job.id, job.total_bytes));
            store.settle_waiting_job(&job.id, "done", "");
            tracing::info!(hash = %job.info_hash, node = %run.node, "direct transfer complete");
            return;
        }
        Err(stop) => stop,
    };
    // Its phase, once more: the run moved it.
    let now = {
        let store = run.store();
        store.job(&job.id)
    };
    let Some(now) = now else { return };
    if now.state != "waiting" {
        // Whoever cancelled it backed out, perhaps before this run last had the
        // node expect the torrent, or stop its copy.
        run.back_out(false).await;
        return;
    }
    let p: Value = serde_json::from_str(&now.params).unwrap_or_default();
    let told = matches!(p["phase"].as_str(), Some("committing" | "cleanup"));
    // Pulled, the commit is this node's own: what it holds is the verdict.
    let told = told
        && !(run.pull && transfer::status(state, &run.id).is_ok_and(|v| v["state"] == "receiving"));
    let (why, over) = match stop {
        // Still waiting, so the copy went: the next run says so.
        Stop::Cancelled => return,
        Stop::Failed(why) => (why, true),
        Stop::Later(why) => {
            if why == crate::nodes::UNREACHABLE {
                let mut away = AWAY.lock().unwrap_or_else(|e| e.into_inner());
                away.insert(run.node.clone(), std::time::Instant::now());
            }
            let late = p["deadline"].as_i64().is_some_and(|d| transfer::now() >= d);
            (why, late && !told)
        }
    };
    if over {
        // Told to take over, it has to say that it did not.
        if let Some(left) = run.back_out(told || (run.pull && run.moves)).await {
            let now = match (left, run.pull) {
                (false, _) => "the torrent stays where it was",
                (true, false) => "what the node received stays there, stopped",
                (true, true) => "what arrived stays here, stopped",
            };
            end(&run, &format!("{why}; {now}"));
            return;
        }
    }
    if p["waiting_for"] != json!(why) {
        crate::api::set_job_param(state, &job.id, "waiting_for", json!(why));
        tracing::info!(hash = %job.info_hash, node = %run.node, why = %why, "direct transfer waits");
    }
    // Not stopped for as long as a node is away: it stops again when the last
    // pieces can go.
    if !told && p["phase"] != "copying" {
        if !run.pull {
            if let Err(why) = transfer::thaw(state, &run.id).await {
                tracing::error!(hash = %job.info_hash, why = %why, "a torrent that was to move could not be started again");
            }
        }
        let _ = run.advance("copying");
    }
}

fn end(run: &Run<'_>, why: &str) {
    let settled = run.store().settle_waiting_job(&run.job.id, "failed", why);
    if settled {
        tracing::warn!(hash = %run.job.info_hash, node = %run.node, why = %why, "direct transfer failed");
    }
}

/// Cancel a waiting transfer. `Err` says why not: once the other side was told
/// to take over, only its answer can say where the torrent is. `force` is for a
/// node that will never answer again: the copy here runs again.
pub async fn cancel(state: &AppState, job: &Job, force: bool) -> Result<(), String> {
    {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        let Some(now) = store.job(&job.id).filter(|j| j.state == "waiting") else {
            return Err("the job is over already".into());
        };
        let p: Value = serde_json::from_str(&now.params).unwrap_or_default();
        match p["phase"].as_str() {
            Some("cleanup") => {
                return Err(
                    "the other node has the torrent: only the old copy is left to remove".into(),
                )
            }
            Some("committing") if !force => {
                return Err(
                    "the other node was told to take the torrent over and has not answered: \
                            cancelling now could leave it running on both. If that node is gone \
                            for good, cancel with force=1"
                        .into(),
                )
            }
            _ => {}
        }
        store.cancel_job(&job.id);
    }
    Run::of(state, job).back_out(false).await;
    Ok(())
}

/// The history of a torrent moved through the swarm, for the node that now has
/// all of it. `Ok(false)`: the node is too old to take it.
pub async fn send_past(
    state: &AppState,
    node: &Node,
    job: &Job,
    source: &str,
    engine: &str,
) -> Result<bool, String> {
    if !spoken_by(node).await? {
        return Ok(false);
    }
    let Some(t) = crate::api::find_copy(state, source, &job.info_hash) else {
        return Ok(true);
    };
    let record = Record::of(state, source, &t)?;
    // The job's own, whatever its form: the same on every pass.
    use sha1::Digest;
    let id = transfer::hex(&sha1::Sha1::digest(job.id.as_bytes())[..16]);
    let body = json!({"info_hash": job.info_hash, "engine": engine, "record": record});
    let wire = Wire::to(&node.url, &node.api_key)?;
    let path = format!("/api/transfers/{id}/history");
    let (status, v) = wire.json(Method::POST, &path, Some(&body)).await?;
    match status {
        200 if v["state"] == "done" => Ok(true),
        _ => Err(why_of(status, &v)),
    }
}

#[cfg(test)]
pub(crate) async fn run_all_once(state: &AppState) {
    for job in waiting(state) {
        run_one(state, &job).await;
    }
}
