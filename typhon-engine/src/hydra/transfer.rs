//! A torrent received from another node, or given to one, with its history.
//!
//! The bytes are copied from node to node over the nodes' own API: no peer
//! uploads or downloads anything, so no tracker counts anything. The receiving
//! side holds the torrent stopped while its pieces arrive (`TorrentManager::
//! set_moving`), then takes over the record of the other node in one
//! transaction (`Store::adopt_transfer`).
//!
//! `docs/NODE-MOVES.md` has the whole sequence; `transferjob` runs it from the
//! side that asked for it.

use crate::api::{authorised, guard, unauthorised, AppState};
use crate::sharelimits::TorrentShareLimits;
use crate::store::{AdoptedRow, Transfer};
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use typhon_engine::torrent::handover::{History, PieceRefused, Setup};
use typhon_engine::torrent::meta::{TorrentMeta, TorrentState};
use typhon_engine::torrent::piece_picker::DownloadOrder;
use typhon_engine::torrent::TorrentManager;

/// The version of the routes and of the record. A node with another refuses.
pub const VERSION: u32 = 1;

/// A torrent nobody sent anything for since is given up, with what it received.
const ABANDONED_SECS: i64 = 24 * 3600;

/// How long a transfer that is over is remembered: until then, the other node
/// can still ask how it ended.
const REMEMBERED_SECS: i64 = 30 * 24 * 3600;

/// Pieces held in memory at once, over every torrent being received or read:
/// one can be 128 MiB.
static PIECES_IN_HAND: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// One preparation at a time: two of the same torrent would both find it absent.
static PREPARING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// One commit or cancellation at a time, for the same reason.
static SETTLING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Everything that follows a torrent to another node besides its pieces.
///
/// A format of its own rather than the engine's record: that one holds paths
/// and facts about a disk, which mean nothing here and are not to be trusted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub version: u32,
    /// Absent for a duplicate: the original goes on with it.
    #[serde(default)]
    pub history: Option<Past>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Bytes a second, 0 for none.
    #[serde(default)]
    pub up_limit: u64,
    #[serde(default)]
    pub down_limit: u64,
    #[serde(default)]
    pub share: Share,
    #[serde(default)]
    pub order: DownloadOrder,
    /// File index to path, as renamed.
    #[serde(default)]
    pub renames: BTreeMap<usize, String>,
    #[serde(default)]
    pub trackers: Vec<Vec<String>>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub seed_only: bool,
    #[serde(default)]
    pub paused: bool,
    /// The pieces held, as a hex bitfield.
    #[serde(default)]
    pub pieces: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Past {
    pub uploaded: u64,
    pub downloaded: u64,
    pub added_time: i64,
    pub completed_time: i64,
    pub seeding_seconds: i64,
    /// When each tag was set.
    #[serde(default)]
    pub tag_dates: BTreeMap<String, i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Share {
    pub ratio: f64,
    pub seeding_minutes: i64,
    pub inactive_minutes: i64,
}

impl Default for Share {
    fn default() -> Self {
        TorrentShareLimits::default().into()
    }
}

impl From<TorrentShareLimits> for Share {
    fn from(l: TorrentShareLimits) -> Self {
        Share {
            ratio: l.ratio,
            seeding_minutes: l.seeding_minutes,
            inactive_minutes: l.inactive_minutes,
        }
    }
}

impl Record {
    /// Of the copy `engine` holds, as it is now.
    pub fn of(state: &AppState, engine: &str, t: &TorrentState) -> Result<Self, String> {
        let hash = typhon_engine::torrent::hex_encode(&t.info_hash);
        let (tags, pinned, share, dates, paused) = {
            let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
            let (tags, pinned) = store.tags_and_pin(&hash, engine);
            (
                tags,
                pinned,
                store.share_limits_of(&hash),
                store.tag_since(&hash).map_err(|e| e.to_string())?,
                store.paused_copy(&hash, engine),
            )
        };
        let (up_limit, down_limit) = t.rate_limits();
        let load = |n: &std::sync::atomic::AtomicI64| n.load(Ordering::Relaxed);
        Ok(Record {
            version: VERSION,
            history: Some(Past {
                uploaded: t.total_uploaded.load(Ordering::Relaxed),
                downloaded: t.total_downloaded.load(Ordering::Relaxed),
                added_time: load(&t.added_time),
                completed_time: load(&t.completed_time),
                seeding_seconds: t.seed_time_now(now()),
                tag_dates: dates.into_iter().collect(),
            }),
            tags,
            up_limit,
            down_limit,
            share: share.into(),
            order: t.download_order(),
            renames: t.meta.renamed_files(),
            trackers: t.live_trackers.read().clone(),
            pinned,
            seed_only: t.is_seed_only(),
            // The operator's wish: one the queue parked is not stopped.
            paused: paused.unwrap_or_else(|| t.is_paused.load(Ordering::Relaxed)),
            pieces: hex(&t.held_bitfield()),
        })
    }

    /// For a second copy: the settings, and a life of its own.
    pub fn without_history(mut self) -> Self {
        self.history = None;
        self.paused = false;
        self
    }

    /// Refuse what no node would send, and keep dates out of the future.
    fn checked(mut self) -> Result<Self, String> {
        if self.version != VERSION {
            return Err(format!(
                "the record is of version {}, this node reads {VERSION}",
                self.version
            ));
        }
        let now = now();
        if let Some(h) = &mut self.history {
            let too_big = |n: u64| i64::try_from(n).is_err();
            if too_big(h.uploaded) || too_big(h.downloaded) {
                return Err("the record counts more bytes than a total can hold".into());
            }
            if h.added_time < 0 || h.completed_time < 0 || h.seeding_seconds < 0 {
                return Err("the record holds a negative date or duration".into());
            }
            // Two clocks never agree to the second.
            h.added_time = h.added_time.min(now);
            h.completed_time = h.completed_time.min(now);
            h.tag_dates
                .values_mut()
                .for_each(|d| *d = (*d).clamp(0, now));
        }
        let Share {
            ratio,
            seeding_minutes,
            inactive_minutes,
        } = self.share;
        if !ratio.is_finite() || ratio < -2.0 || seeding_minutes < -2 || inactive_minutes < -2 {
            return Err("the record holds a share limit out of range".into());
        }
        let sound = |u: &String| {
            reqwest::Url::parse(u)
                .is_ok_and(|u| matches!(u.scheme(), "http" | "https" | "udp" | "ws" | "wss"))
        };
        if !self.trackers.iter().flatten().all(sound) {
            // As in the .torrent, which came with them.
            self.trackers.clear();
        }
        Ok(self)
    }
}

/// What the asking side says first.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub version: u32,
    /// Chosen by the side that asks, so that asking twice is asking once.
    pub id: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub engine: String,
    /// The bytes that will come.
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub order: DownloadOrder,
    #[serde(default)]
    pub renames: BTreeMap<usize, String>,
}

/// What a received torrent's row remembers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Received {
    #[serde(default)]
    bytes: u64,
    #[serde(default)]
    left_behind: Vec<String>,
    /// Files were there before it: a cancellation leaves them, and so does the
    /// node the torrent comes from, which may read the very same ones.
    #[serde(default)]
    found_files: bool,
    /// How many pieces it was taken over with.
    #[serde(default)]
    arrived: usize,
    /// Its category bars downloads, whatever the record says.
    #[serde(default)]
    seed_only: bool,
    /// Ran here already: the history is added, not installed.
    #[serde(default)]
    running: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Refused(pub StatusCode, pub String);

impl Refused {
    fn bad(why: impl Into<String>) -> Self {
        Refused(StatusCode::BAD_REQUEST, why.into())
    }
    fn conflict(why: impl Into<String>) -> Self {
        Refused(StatusCode::CONFLICT, why.into())
    }
    /// What was received has gone from the disk. Not asked again: a disk that is
    /// not mounted must not be written to either.
    fn lost() -> Self {
        Refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "what arrived is no longer on the receiving node's disk, or does not read back".into(),
        )
    }
    /// Somebody took the torrent out: nothing to send again.
    fn removed() -> Self {
        Refused(
            StatusCode::GONE,
            "the torrent was removed on the receiving node while it arrived".into(),
        )
    }
    fn gone() -> Self {
        Refused(
            StatusCode::NOT_FOUND,
            "no such transfer, or its torrent is no longer here".into(),
        )
    }
    fn inside(e: impl std::fmt::Display) -> Self {
        Refused(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

pub fn now() -> i64 {
    typhon_engine::torrent::meta::now_secs()
}

pub fn hex(bytes: &[u8]) -> String {
    typhon_engine::torrent::hex_encode_bytes(bytes)
}

/// A bitfield as the pieces it names, in order.
pub fn pieces_of(field: &[u8], n: u32) -> Vec<u32> {
    (0..n)
        .filter(|&i| {
            field
                .get(i as usize / 8)
                .is_some_and(|b| b & (0x80 >> (i % 8)) != 0)
        })
        .collect()
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn store(state: &AppState) -> crate::store::StoreGuard<'_> {
    state.store.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Receiving
// ---------------------------------------------------------------------------

/// Reserve the torrent here, stopped and held, and say what it holds already.
pub async fn prepare(state: &AppState, req: &Request, blob: &[u8]) -> Result<Value, Refused> {
    if req.version != VERSION {
        return Err(Refused::bad(format!(
            "this node speaks version {VERSION} of transfers, not {}",
            req.version
        )));
    }
    if !valid_id(&req.id) {
        return Err(Refused::bad("the transfer id must be 32 hex digits"));
    }
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(blob)
        .map_err(|e| Refused::bad(format!("torrent file did not parse: {e}")))?;
    for (i, path) in &req.renames {
        if *i >= meta.files.len() || typhon_engine::torrent::clean_relative(path).is_none() {
            return Err(Refused::bad("a renamed file is not a plain relative path"));
        }
    }
    let hash = typhon_engine::torrent::hex_encode(&meta.info_hash);
    let _one = PREPARING.lock().await;
    let known = store(state)
        .transfer(&req.id, "in")
        .map_err(Refused::inside)?
        .filter(|row| row.state != "cancelled");
    match &known {
        Some(row) if row.info_hash != hash => {
            return Err(Refused::conflict("this transfer id is another torrent's"))
        }
        Some(row) if row.state == "removed" => return Err(Refused::removed()),
        Some(row) if row.state == "left" => {
            take_up(state, row)?;
            return status(state, &req.id);
        }
        Some(row) if row.state != "preparing" => return status(state, &req.id),
        Some(_) => {}
        None => {
            if let Some((engine, _)) = crate::api::find_torrent(state, &hash) {
                return Err(Refused::conflict(format!(
                    "the node already has that torrent, in {engine}"
                )));
            }
        }
    }
    let engine = target_engine(state, req, &meta).await?;
    room_for(state, req, &engine)?;
    let row = Transfer {
        id: req.id.clone(),
        role: "in".into(),
        info_hash: hash.clone(),
        engine: engine.clone(),
        state: "preparing".into(),
        params: "{}".into(),
        record: String::new(),
        updated_at: 0,
    };
    if known.is_none() {
        let store = store(state);
        store
            .drop_transfer(&req.id, "in")
            .and_then(|_| store.open_transfer(&row))
            .map_err(Refused::inside)?;
    }
    // Found already: the daemon stopped between the add and the row.
    if crate::api::find_torrent(state, &hash).is_none() {
        let (st, category, tags) = (state.clone(), req.category.clone(), req.tags.join(","));
        let (bytes, asked) = (blob.to_vec(), engine.clone());
        let placed = tokio::task::spawn_blocking(move || {
            crate::api::place_torrent_bytes(
                &st,
                &bytes,
                &category,
                "",
                &tags,
                true,
                false,
                &asked,
                true,
                false,
                Default::default(),
            )
        })
        .await
        .map_err(Refused::inside)?;
        if let Err(why) = placed {
            crate::store::log_store("transfer", store(state).drop_transfer(&req.id, "in"));
            return Err(Refused::bad(why));
        }
    }
    let Some((engine, t)) = crate::api::find_torrent(state, &hash) else {
        return Err(Refused::gone());
    };
    let manager = &state
        .engines
        .get(&engine)
        .ok_or_else(Refused::gone)?
        .manager;
    // Before it is held, which bars renaming.
    let mut left = Vec::new();
    if !req.renames.is_empty() && !rename(state, &engine, &hash, blob, &req.renames).await {
        left.push("file names".to_string());
    }
    manager.set_moving(&t.info_hash, true);
    let kept = Received {
        bytes: req.bytes,
        left_behind: left,
        found_files: manager.any_file_exists(&t.info_hash),
        seed_only: t.is_seed_only(),
        ..Default::default()
    };
    // It would refuse its own pieces: set again once it holds them.
    if kept.seed_only {
        manager
            .set_seed_only(&t.info_hash, false)
            .map_err(Refused::inside)?;
    }
    t.set_download_order(req.order.clone());
    store(state)
        .transfer_placed(&req.id, &engine, &json!(kept).to_string())
        .map_err(Refused::inside)?;
    tracing::info!(hash = %hash, engine = %engine, "receiving a torrent from another node");
    status(state, &req.id)
}

/// Go on with a transfer given up here while the other node was away.
fn take_up(state: &AppState, row: &Transfer) -> Result<(), Refused> {
    let _one = SETTLING.lock().unwrap_or_else(|e| e.into_inner());
    let (Some(t), Some(e)) = (held_torrent(state, row), state.engines.get(&row.engine)) else {
        return Err(Refused::removed());
    };
    e.manager.set_moving(&t.info_hash, true);
    if !t.is_paused.load(Ordering::Relaxed) {
        e.manager.set_moving(&t.info_hash, false);
        return Err(Refused::conflict(
            "the torrent was started on the receiving node since: stop it there to go on",
        ));
    }
    if received(row).seed_only {
        e.manager
            .set_seed_only(&t.info_hash, false)
            .map_err(Refused::inside)?;
    }
    store(state)
        .move_transfer(&row.id, "left", "receiving")
        .map(|_| ())
        .map_err(Refused::inside)
}

async fn target_engine(
    state: &AppState,
    req: &Request,
    meta: &TorrentMeta,
) -> Result<String, Refused> {
    let mut engine = crate::api::add_target_engine(state, &req.engine, "").map_err(Refused::bad)?;
    if engine.is_empty() {
        let size = meta.total_size;
        match crate::spread::resolve(state, &req.category, size, Some(&meta.info_hash)).await {
            Err(why) => return Err(Refused::bad(why)),
            Ok(crate::spread::Chosen::Local(Some(e))) => engine = e,
            Ok(crate::spread::Chosen::Local(None)) => {
                engine = crate::api::placement(state, &req.category, "").0;
            }
            Ok(crate::spread::Chosen::Remote { node, .. }) => {
                return Err(Refused::conflict(format!(
                    "the category sends this torrent on to {}: name an engine of this node",
                    node.name
                )))
            }
        }
    }
    match state.engines.get(&engine) {
        None => Err(Refused::bad(format!("no engine {engine}"))),
        Some(e) if e.swarm_network_i2p => {
            Err(Refused::bad("an I2P engine takes no torrent from a node"))
        }
        Some(_) => Ok(engine),
    }
}

/// Whether it fits, with what the torrents already arriving still have to take.
fn room_for(state: &AppState, req: &Request, engine: &str) -> Result<(), Refused> {
    let (_, path) = crate::api::placement(state, &req.category, engine);
    if path.is_empty() {
        return Ok(()); // the add says why
    }
    let path = std::path::Path::new(&path);
    let volume = typhon_engine::torrent::volume::volume_id(path);
    // Asked once per folder: many torrents arrive in the same few.
    let mut on_it: std::collections::HashMap<std::path::PathBuf, bool> = Default::default();
    let arriving: u64 = store(state)
        .transfers_in("in", &["receiving"])
        .unwrap_or_default()
        .iter()
        .filter_map(|row| {
            let t = held_torrent(state, row)?;
            let folder = t.save_path.read().clone();
            let same = *on_it
                .entry(folder)
                .or_insert_with_key(|f| typhon_engine::torrent::volume::volume_id(f) == volume);
            let held = t.meta.total_size.saturating_sub(t.bytes_left());
            same.then(|| received(row).bytes.saturating_sub(held))
        })
        .sum();
    match crate::jobs::free_space_near(path) {
        Some(free) if free < req.bytes.saturating_add(arriving) => Err(Refused(
            StatusCode::INSUFFICIENT_STORAGE,
            format!(
                "not enough space there: {} needed, {} free, {} of it for torrents already arriving",
                gib(req.bytes),
                gib(free),
                gib(arriving)
            ),
        )),
        _ => Ok(()),
    }
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
}

async fn rename(
    state: &AppState,
    engine: &str,
    hash: &str,
    blob: &[u8],
    renames: &BTreeMap<usize, String>,
) -> bool {
    let parse = || typhon_engine::torrent::metainfo::parse_torrent_bytes(blob).ok();
    let (Some(original), Some(renamed)) = (parse(), parse()) else {
        return false;
    };
    renamed.restore_renamed_files(renames);
    let caller = crate::selection::Caller::new(state);
    crate::carried::Carried::renamed(&original, &renamed)
        .rename(
            &crate::carried::At::Here(&caller),
            &format!("/api/torrents/{hash}/files/rename?engine={engine}"),
        )
        .await
}

fn received(row: &Transfer) -> Received {
    serde_json::from_str(&row.params).unwrap_or_default()
}

fn held_torrent(state: &AppState, row: &Transfer) -> Option<Arc<TorrentState>> {
    crate::api::find_copy(state, &row.engine, &row.info_hash)
}

pub fn bytes_of(meta: &TorrentMeta, pieces: &[u32]) -> u64 {
    pieces.iter().map(|&i| meta.piece_size(i) as u64).sum()
}

/// The pieces of a copy that are on its disk, as far as the length of its files
/// tells. Empty while it is being checked: nobody knows yet.
pub fn still_held(t: &TorrentState) -> Vec<u8> {
    if t.is_being_checked() {
        return Vec::new();
    }
    let mut field = t.held_bitfield();
    let (root, size) = (t.save_path.read().clone(), t.meta.piece_length as u64);
    let bit = |i: u64| (i as usize / 8, 0x80u8 >> (i % 8));
    for (i, f) in t
        .meta
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| f.length > 0)
    {
        let end = f.offset + f.length;
        let pieces = f.offset / size..=(end - 1) / size;
        let held = |p: &u64| field.get(bit(*p).0).is_some_and(|b| b & bit(*p).1 != 0);
        let Some(last) = pieces.clone().rev().find(held) else {
            continue;
        };
        let needed = ((last + 1) * size).min(end) - f.offset;
        let there = std::fs::metadata(t.meta.disk_path(&root, i));
        if !there.is_ok_and(|m| m.is_file() && m.len() >= needed) {
            for (byte, mask) in pieces.map(bit) {
                if let Some(b) = field.get_mut(byte) {
                    *b &= !mask;
                }
            }
        }
    }
    field
}

/// Where a transfer to this node is. One taken over is `done` for as long as
/// what arrived is on the disk: the other node deletes its files on that word.
pub fn status(state: &AppState, id: &str) -> Result<Value, Refused> {
    let mut v = describe(state, id)?;
    if v["state"] == "done" && lost_since(state, id)? {
        v["state"] = json!("missing");
        v["error"] = json!("what arrived is not all on the node's disk, or is being checked");
    }
    Ok(v)
}

/// Whether a torrent taken over, and still here, lacks pieces it came with.
fn lost_since(state: &AppState, id: &str) -> Result<bool, Refused> {
    let row = store(state).transfer(id, "in").map_err(Refused::inside)?;
    // Removed here since: it did arrive.
    let Some((row, t)) = row.and_then(|r| held_torrent(state, &r).map(|t| (r, t))) else {
        return Ok(false);
    };
    let v: Value = serde_json::from_str(&row.record).unwrap_or_default();
    let arrived = v["kept"]["arrived"].as_u64().unwrap_or_default() as usize;
    Ok(pieces_of(&still_held(&t), t.meta.num_pieces()).len() < arrived)
}

fn describe(state: &AppState, id: &str) -> Result<Value, Refused> {
    let row = store(state)
        .transfer(id, "in")
        .map_err(Refused::inside)?
        .filter(|r| !matches!(r.state.as_str(), "cancelled" | "left" | "removed"))
        .ok_or_else(Refused::gone)?;
    let mut v = json!({
        "version": VERSION, "id": row.id, "state": row.state,
        "info_hash": row.info_hash, "engine": row.engine,
        "left_behind": received(&row).left_behind,
        "found_files": received(&row).found_files,
    });
    // One that is this node's now may have been moved or removed since: it
    // arrived all the same.
    if row.state == "receiving" {
        let t = held_torrent(state, &row).ok_or_else(Refused::gone)?;
        v["checking"] = json!(t.is_being_checked());
        v["pieces"] = json!(hex(&t.held_bitfield()));
    }
    Ok(v)
}

/// Keep one piece.
pub async fn take_piece(
    state: &AppState,
    id: &str,
    index: u32,
    data: Vec<u8>,
) -> Result<(), Refused> {
    let row = store(state)
        .transfer(id, "in")
        .map_err(Refused::inside)?
        .filter(|r| r.state == "receiving")
        .ok_or_else(Refused::gone)?;
    let ih = typhon_engine::torrent::hex_decode(&row.info_hash).map_err(Refused::inside)?;
    let engine = state.engines.get(&row.engine).ok_or_else(Refused::gone)?;
    match engine.manager.receive_piece(&ih, index, data).await {
        Ok(()) => {
            store(state).touch_transfer(id);
            Ok(())
        }
        Err(PieceRefused::Gone) => Err(Refused::gone()),
        Err(PieceRefused::Checking) => Err(Refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "the files found there are being checked".into(),
        )),
        Err(PieceRefused::Invalid) => Err(Refused::bad("no such piece, or not its length")),
        Err(PieceRefused::Damaged) => Err(Refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the piece does not match the .torrent".into(),
        )),
        Err(PieceRefused::Disk(why)) => Err(Refused(StatusCode::INSUFFICIENT_STORAGE, why)),
    }
}

/// `commit`, once a few of the pieces that arrived were read back.
pub async fn commit_read(state: &AppState, id: &str, record: Record) -> Result<Value, Refused> {
    let row = store(state).transfer(id, "in").map_err(Refused::inside)?;
    if let Some(row) = row.filter(|r| r.state == "receiving") {
        if let Some(t) = held_torrent(state, &row) {
            read_some(&t, &record).await?;
        }
    }
    let (state, id) = (state.clone(), id.to_string());
    blocking(move || commit(&state, &id, record)).await
}

/// `add_past`, after the same.
async fn add_past_read(state: &AppState, id: &str, b: PastBody) -> Result<Value, Refused> {
    let known = store(state).transfer(id, "in").map_err(Refused::inside)?;
    if known.is_none_or(|r| r.state != "done" && r.state != "adopting") {
        let t = if b.engine.is_empty() {
            crate::api::find_torrent(state, &b.info_hash).map(|(_, t)| t)
        } else {
            crate::api::find_copy(state, &b.engine, &b.info_hash)
        };
        if let Some(t) = t {
            read_some(&t, &b.record).await?;
        }
    }
    let (state, id) = (state.clone(), id.to_string());
    blocking(move || add_past(&state, &id, &b.info_hash, &b.engine, b.record)).await
}

/// Read a few of the pieces claimed and held, as many as the proof of a fast
/// move asks for: a file can have its length and not its bytes.
async fn read_some(t: &TorrentState, record: &Record) -> Result<(), Refused> {
    if t.is_being_checked() {
        return Ok(()); // refused as such next
    }
    let claimed = crate::nodes::unhex(&record.pieces).unwrap_or_default();
    let held = t.held_bitfield();
    let both: Vec<u8> = claimed.iter().zip(&held).map(|(c, h)| c & h).collect();
    let both = pieces_of(&both, t.meta.num_pieces());
    let some = crate::nodes::pick_proof_pieces(
        both.len() as u32,
        t.meta.piece_length as u64,
        &mut rand::thread_rng(),
    );
    let _permit = PIECES_IN_HAND.acquire().await;
    for i in some {
        if typhon_engine::disk::read_verified_piece(t, both[i as usize])
            .await
            .is_err()
        {
            return Err(Refused::lost());
        }
    }
    Ok(())
}

/// Take the torrent over. Asked twice, the answer is the same.
pub fn commit(state: &AppState, id: &str, record: Record) -> Result<Value, Refused> {
    let _one = SETTLING.lock().unwrap_or_else(|e| e.into_inner());
    let row = store(state)
        .transfer(id, "in")
        .map_err(Refused::inside)?
        .ok_or_else(Refused::gone)?;
    match row.state.as_str() {
        "done" => return status(state, id),
        "adopting" => {
            finish(state, &row).map_err(Refused::inside)?;
            return status(state, id);
        }
        "receiving" => {}
        _ => return Err(Refused::gone()),
    }
    let record = record.checked().map_err(Refused::bad)?;
    let t = held_torrent(state, &row).ok_or_else(Refused::gone)?;
    let manager = &state
        .engines
        .get(&row.engine)
        .ok_or_else(Refused::gone)?
        .manager;
    holds_all(manager, &t, &record)?;
    let mut kept = received(&row);
    kept.arrived = claimed(&record, &t);
    if record.renames != t.meta.renamed_files() && kept.left_behind.is_empty() {
        kept.left_behind.push("file names".into());
    }
    adopt(state, &row, &record, &kept, &t)?;
    describe(state, id)
}

/// How many pieces the record says the copy holds.
fn claimed(record: &Record, t: &TorrentState) -> usize {
    let field = crate::nodes::unhex(&record.pieces).unwrap_or_default();
    pieces_of(&field, t.meta.num_pieces()).len()
}

/// Whether the pieces of the record are on the disk here: the other node
/// deletes its files on the answer.
fn holds_all(manager: &TorrentManager, t: &TorrentState, record: &Record) -> Result<(), Refused> {
    let claimed = crate::nodes::unhex(&record.pieces).unwrap_or_default();
    let missing = |held: &[u8]| pieces_of(&lacking(&claimed, held), t.meta.num_pieces()).len();
    let all_held = || match missing(&t.held_bitfield()) {
        0 => Ok(()),
        n => Err(Refused::conflict(format!("{n} pieces are missing"))),
    };
    if claimed.len() != t.held_bitfield().len() {
        return Err(Refused::bad("the list of pieces is not this torrent's"));
    }
    if t.is_being_checked() {
        return Err(Refused::conflict("the torrent is being checked there"));
    }
    all_held()?;
    // What it remembers is one thing, its files another: they can have been
    // deleted since, or their disk be gone.
    if missing(&still_held(t)) > 0 {
        return Err(Refused::lost());
    }
    // A piece that does not get to the disk is no longer held afterwards.
    manager.persist_now(&t.info_hash).map_err(Refused::inside)?;
    all_held()
}

/// The pieces of `these` that `held` has not.
pub fn lacking(these: &[u8], held: &[u8]) -> Vec<u8> {
    let held = held.iter().copied().chain(std::iter::repeat(0));
    these.iter().zip(held).map(|(c, h)| c & !h).collect()
}

/// The history of a torrent this node downloaded itself from the swarm: added
/// to what it did here. `id` makes asking twice asking once.
pub fn add_past(
    state: &AppState,
    id: &str,
    hash: &str,
    engine: &str,
    record: Record,
) -> Result<Value, Refused> {
    if !valid_id(id) {
        return Err(Refused::bad("the transfer id must be 32 hex digits"));
    }
    let _one = SETTLING.lock().unwrap_or_else(|e| e.into_inner());
    // Not in the `match`: the store would stay locked through its arms.
    let known = store(state).transfer(id, "in").map_err(Refused::inside)?;
    match known {
        Some(row) if row.state == "done" => return status(state, id),
        Some(row) if row.state == "adopting" => {
            finish(state, &row).map_err(Refused::inside)?;
            return status(state, id);
        }
        _ => {}
    }
    let record = record.checked().map_err(Refused::bad)?;
    let found = if engine.is_empty() {
        crate::api::find_torrent(state, hash)
    } else {
        crate::api::find_copy(state, engine, hash).map(|t| (engine.to_string(), t))
    };
    let (engine, t) = found.ok_or_else(Refused::gone)?;
    let manager = &state
        .engines
        .get(&engine)
        .ok_or_else(Refused::gone)?
        .manager;
    holds_all(manager, &t, &record)?;
    let kept = Received {
        running: true,
        arrived: claimed(&record, &t),
        ..Default::default()
    };
    let row = Transfer {
        id: id.into(),
        role: "in".into(),
        info_hash: hash.to_lowercase(),
        engine,
        state: "receiving".into(),
        params: json!(kept).to_string(),
        record: String::new(),
        updated_at: 0,
    };
    {
        // One cut short before this torrent was adopted starts over.
        let store = store(state);
        store
            .drop_transfer(id, "in")
            .and_then(|_| store.open_transfer(&row))
            .map_err(Refused::inside)?;
    }
    adopt(state, &row, &record, &kept, &t)?;
    describe(state, id)
}

fn adopt(
    state: &AppState,
    row: &Transfer,
    record: &Record,
    kept: &Received,
    t: &TorrentState,
) -> Result<(), Refused> {
    let past = record.history.clone().unwrap_or_default();
    // The bucket `delete_absorb` gives them back to when it is removed.
    let host = crate::api::tracker_bucket(if record.trackers.is_empty() {
        t.live_trackers.read().clone()
    } else {
        record.trackers.clone()
    });
    let s = &record.share;
    let into = AdoptedRow {
        tags: record.tags.clone(),
        tag_dates: past.tag_dates.clone(),
        share: TorrentShareLimits {
            ratio: s.ratio,
            seeding_minutes: s.seeding_minutes,
            inactive_minutes: s.inactive_minutes,
        },
        pinned: record.pinned,
        paused: record.paused,
        added_time: past.added_time,
        completed_time: past.completed_time,
        uploaded: past.uploaded as i64,
        downloaded: past.downloaded as i64,
        counters: vec![
            "global".into(),
            crate::store::Store::tracker_counter_key(&row.engine, &host),
        ],
    };
    // Kept for as long as the row: the list of pieces has served.
    let record = Record {
        pieces: String::new(),
        ..record.clone()
    };
    let text = json!({"record": record, "kept": kept}).to_string();
    let taken = store(state)
        .adopt_transfer(
            &row.id,
            "receiving",
            &row.info_hash,
            &row.engine,
            &text,
            &into,
        )
        .map_err(Refused::inside)?;
    if !taken {
        return Err(Refused::gone());
    }
    let row = Transfer {
        state: "adopting".into(),
        record: text,
        ..row.clone()
    };
    finish(state, &row).map_err(Refused::inside)
}

/// The engine's half of a commit already in the store: a restart in between
/// comes back here.
fn finish(state: &AppState, row: &Transfer) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Kept {
        record: Record,
        kept: Received,
    }
    let Kept { record, kept } = serde_json::from_str(&row.record).map_err(|e| e.to_string())?;
    let done = || {
        store(state)
            .move_transfer(&row.id, "adopting", "done")
            .map(|_| ())
            .map_err(|e| e.to_string())
    };
    // Removed here since: it did arrive.
    let (Some(t), Some(engine)) = (held_torrent(state, row), state.engines.get(&row.engine)) else {
        return done();
    };
    let ih = t.info_hash;
    let past = record.history.as_ref().map(|h| History {
        uploaded: h.uploaded,
        downloaded: h.downloaded,
        added_time: h.added_time,
        completed_time: h.completed_time,
        seed_secs: h.seeding_seconds,
    });
    if kept.running {
        // Added, so not twice: its date is written with it.
        if let Some(past) = &past {
            if t.added_time.load(Ordering::Relaxed) != past.added_time {
                engine.manager.add_history(&ih, past)?;
            }
        }
        done()?;
        if record.paused {
            crate::api::apply_pause_to_engine(state, &row.engine, &row.info_hash, true);
        }
        return Ok(());
    }
    let setup = Setup {
        up_limit: record.up_limit,
        down_limit: record.down_limit,
        order: record.order.clone(),
        trackers: record.trackers.clone(),
        seed_only: record.seed_only || kept.seed_only,
    };
    let past = past.unwrap_or_else(|| History {
        // A second copy, complete as of now.
        completed_time: if t.is_whole() { now() } else { 0 },
        ..Default::default()
    });
    engine.manager.take_over(&ih, Some(&past), &setup)?;
    done()?;
    engine.manager.set_moving(&ih, false);
    if !record.paused {
        crate::api::apply_pause_to_engine(state, &row.engine, &row.info_hash, false);
    }
    tracing::info!(hash = %row.info_hash, engine = %row.engine, "torrent taken over from another node");
    Ok(())
}

/// Take out a transfer that was not committed, with what it received.
pub fn cancel(state: &AppState, id: &str) -> Result<(), Refused> {
    let _one = SETTLING.lock().unwrap_or_else(|e| e.into_inner());
    match open_row(state, id)? {
        Some(row) => take_out(state, &row),
        None => Ok(()),
    }
}

/// Give up a transfer that was not committed. What it received goes only when
/// the node it comes from still has all of it (`still`, a list of pieces):
/// what is here may be the last copy. Otherwise it stays, stopped and free.
/// Whether it does.
pub fn give_up(state: &AppState, id: &str, still: &[u8]) -> Result<bool, Refused> {
    let _one = SETTLING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(row) = open_row(state, id)? else {
        let row = store(state).transfer(id, "in").map_err(Refused::inside)?;
        return Ok(row.is_some_and(|r| r.state == "left"));
    };
    let last = held_torrent(state, &row).filter(|t| {
        t.is_moving()
            && (t.is_being_checked() || lacking(&t.held_bitfield(), still).iter().any(|b| *b != 0))
    });
    let Some(t) = last else {
        return take_out(state, &row).map(|()| false);
    };
    store(state)
        .move_transfer(id, &row.state, "left")
        .map_err(Refused::inside)?;
    if let Some(e) = state.engines.get(&row.engine) {
        if received(&row).seed_only {
            let _ = e.manager.set_seed_only(&t.info_hash, true);
        }
        if let Err(why) = e.manager.persist_now(&t.info_hash) {
            tracing::warn!(hash = %row.info_hash, why = %why, "what arrived of a torrent is not written down yet");
        }
        e.manager.set_moving(&t.info_hash, false);
    }
    tracing::info!(hash = %row.info_hash, "a transfer was given up: what arrived stays, stopped");
    Ok(true)
}

/// A transfer that can still be given up; `None` when it was, or never came.
fn open_row(state: &AppState, id: &str) -> Result<Option<Transfer>, Refused> {
    let row = store(state).transfer(id, "in").map_err(Refused::inside)?;
    let Some(row) = row else { return Ok(None) };
    match row.state.as_str() {
        "receiving" | "preparing" => Ok(Some(row)),
        "cancelled" | "left" | "removed" => Ok(None),
        _ => Err(Refused::conflict(
            "the torrent is this node's already: remove it here",
        )),
    }
}

fn take_out(state: &AppState, row: &Transfer) -> Result<(), Refused> {
    store(state)
        .move_transfer(&row.id, &row.state, "cancelled")
        .map_err(Refused::inside)?;
    let kept = received(row);
    let Some(t) = held_torrent(state, row).filter(|t| t.is_moving() && !kept.running) else {
        return Ok(());
    };
    let removed = crate::api::remove_one_torrent(
        state,
        &row.info_hash,
        std::slice::from_ref(&row.engine),
        &row.engine,
        !kept.found_files,
    );
    // Also when it could not go: nothing else would let go of it.
    if let Some(e) = state.engines.get(&row.engine) {
        e.manager.set_moving(&t.info_hash, false);
    }
    removed.map(|_| ()).map_err(Refused::inside)
}

// ---------------------------------------------------------------------------
// The copy that leaves
// ---------------------------------------------------------------------------

/// One freeze or thaw at a time: crossed, they would leave a torrent stopped
/// that nobody is moving.
static HOLDING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How long a copy that stops is given to tell its trackers and let go of its
/// peers, before its record is read.
const LAST_WORDS: std::time::Duration = std::time::Duration::from_secs(10);

/// Stop a copy and keep it stopped, until `thaw` or its removal. `job`: the one
/// it is done for, and the phase it is in from here on; refused when it was
/// cancelled meanwhile.
pub async fn freeze(
    state: &AppState,
    id: &str,
    engine: &str,
    hash: &str,
    job: Option<(&str, &str)>,
) -> Result<Record, Refused> {
    let t = crate::api::find_copy(state, engine, hash).ok_or_else(Refused::gone)?;
    let e = state.engines.get(engine).ok_or_else(Refused::gone)?;
    {
        let _one = HOLDING.lock().await;
        let store = store(state);
        let mut known = store.transfer(id, "out").map_err(Refused::inside)?;
        if known.as_ref().is_some_and(|r| r.state == "removed") {
            // That copy is gone; this one was added since.
            store.drop_transfer(id, "out").map_err(Refused::inside)?;
            known = None;
        }
        if known.is_none() {
            if t.held_for_proof() || t.is_being_checked() {
                return Err(Refused::conflict("the torrent is being checked or moved"));
            }
            if crate::api::local_move_pending(&store, hash) {
                return Err(Refused::conflict("its files are being moved on this node"));
            }
        }
        if job.is_some_and(|(j, phase)| !store.advance_waiting_job(j, phase)) {
            return Err(Refused::gone());
        }
        if known.is_none() {
            let was_paused = store
                .paused_copy(hash, engine)
                .unwrap_or_else(|| t.is_paused.load(Ordering::Relaxed));
            store
                .open_transfer(&Transfer {
                    id: id.into(),
                    role: "out".into(),
                    info_hash: hash.into(),
                    engine: engine.into(),
                    state: "frozen".into(),
                    params: json!({"was_paused": was_paused, "job": job.map(|j| j.0)}).to_string(),
                    record: String::new(),
                    updated_at: 0,
                })
                .and_then(|_| store.set_paused(hash, engine, true))
                .map_err(Refused::inside)?;
        }
        drop(store);
        e.manager.set_moving(&t.info_hash, true);
        if !t.is_paused.load(Ordering::Relaxed) {
            e.manager
                .stop_torrent(&t.info_hash)
                .map_err(Refused::inside)?;
        }
    }
    let online = e.bump.get().is_some();
    let started = std::time::Instant::now();
    while started.elapsed() < LAST_WORDS {
        let owed = t.pending_announce_event.load(Ordering::Relaxed)
            & typhon_engine::torrent::meta::ANNOUNCE_EVENT_STOPPED
            != 0;
        if t.peers_connected.load(Ordering::Relaxed) == 0 && !(online && owed) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let (manager, ih) = (e.manager.clone(), t.info_hash);
    tokio::task::spawn_blocking(move || manager.persist_now(&ih))
        .await
        .map_err(Refused::inside)?
        .map_err(Refused::inside)?;
    let mut record = Record::of(state, engine, &t).map_err(Refused::inside)?;
    record.paused = was_paused(state, id);
    store(state)
        .keep_record(id, &json!(record).to_string())
        .map_err(Refused::inside)?;
    Ok(record)
}

/// The record of a copy `freeze` held, when it was removed here since.
pub fn last_record(state: &AppState, id: &str) -> Option<Record> {
    let row = store(state).transfer(id, "out").ok().flatten()?;
    let gone = row.state == "removed" || held_torrent(state, &row).is_none();
    gone.then(|| serde_json::from_str(&row.record).ok())?
}

fn was_paused(state: &AppState, id: &str) -> bool {
    let row = store(state).transfer(id, "out").ok().flatten();
    row.and_then(|r| serde_json::from_str::<Value>(&r.params).ok())
        .is_some_and(|p| p["was_paused"] == true)
}

/// Let a copy held by `freeze` go on as before. Nothing to do when none is.
pub async fn thaw(state: &AppState, id: &str) -> Result<(), String> {
    let _one = HOLDING.lock().await;
    let row = store(state)
        .transfer(id, "out")
        .map_err(|e| e.to_string())?;
    let Some(row) = row else { return Ok(()) };
    if row.state == "removed" {
        return store(state)
            .drop_transfer(id, "out")
            .map_err(|e| e.to_string());
    }
    let paused = was_paused(state, id);
    let ih = typhon_engine::torrent::hex_decode(&row.info_hash)?;
    if let Some(e) = state.engines.get(&row.engine) {
        e.manager.set_moving(&ih, false);
        store(state)
            .set_paused(&row.info_hash, &row.engine, paused)
            .map_err(|e| e.to_string())?;
        if !paused {
            crate::api::apply_pause_to_engine(state, &row.engine, &row.info_hash, false);
        }
    }
    store(state)
        .drop_transfer(id, "out")
        .map_err(|e| e.to_string())
}

/// Remove the copy held by `freeze`, which the other node has taken over. Its
/// files stay when something else here reads them, and with `keep_files`: the
/// other node found files there already, perhaps these (a folder both mount).
pub async fn release(state: &AppState, id: &str, keep_files: bool) -> Result<bool, String> {
    let _one = HOLDING.lock().await;
    let row = store(state)
        .transfer(id, "out")
        .map_err(|e| e.to_string())?;
    let Some(row) = row else { return Ok(false) };
    if row.state == "removed" {
        // Not one added again since.
        store(state)
            .drop_transfer(id, "out")
            .map_err(|e| e.to_string())?;
        return Ok(false);
    }
    let st = state.clone();
    let r = row.clone();
    tokio::task::spawn_blocking(move || {
        let sessions = [r.engine.clone()];
        crate::api::remove_one_torrent(&st, &r.info_hash, &sessions, &r.engine, !keep_files)
    })
    .await
    .map_err(|e| e.to_string())??;
    if let (Some(e), Ok(ih)) = (
        state.engines.get(&row.engine),
        typhon_engine::torrent::hex_decode(&row.info_hash),
    ) {
        e.manager.set_moving(&ih, false);
    }
    if keep_files {
        tracing::info!(hash = %row.info_hash, "moved, its files kept here: the other node had files of it already, which may be the same ones");
    }
    store(state)
        .drop_transfer(id, "out")
        .map_err(|e| e.to_string())?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Restart
// ---------------------------------------------------------------------------

/// Hold again, before anything can start them, the torrents that were moving
/// when the daemon stopped.
pub fn hold_again(engines: &crate::engines::EngineHost, store: &crate::store::StoreLock) {
    let store = store.lock().unwrap_or_else(|e| e.into_inner());
    let rows = store
        .transfers_in("in", &["preparing", "receiving", "adopting"])
        .and_then(|mut rows| {
            rows.retain(|r| !received(r).running);
            rows.extend(store.transfers_in("out", &["frozen"])?);
            Ok(rows)
        });
    match rows {
        Ok(rows) => {
            for row in rows {
                if let (Some(e), Ok(ih)) = (
                    engines.get(&row.engine),
                    typhon_engine::torrent::hex_decode(&row.info_hash),
                ) {
                    e.manager.set_moving(&ih, true);
                }
            }
        }
        Err(e) => tracing::error!("transfers: cannot read which torrents were moving: {e}"),
    }
}

/// Finish what was committed when the daemon stopped, give up what nobody sends
/// any more, and forget what has long been over.
pub fn tidy(state: &AppState) {
    crate::store::log_store(
        "transfer",
        store(state).purge_transfers(now() - REMEMBERED_SECS),
    );
    let rows = store(state).transfers_in("in", &["preparing", "receiving", "adopting"]);
    for row in rows.unwrap_or_default() {
        if row.state == "adopting" {
            let _one = SETTLING.lock().unwrap_or_else(|e| e.into_inner());
            // Another may have finished it since the list was read.
            let still = store(state).transfer(&row.id, "in").ok().flatten();
            if let Some(row) = still.filter(|r| r.state == "adopting") {
                if let Err(why) = finish(state, &row) {
                    tracing::warn!(hash = %row.info_hash, why = %why, "a torrent taken over from a node is not in place yet; tried again");
                }
            }
        } else if row.updated_at < now() - ABANDONED_SECS {
            tracing::warn!(hash = %row.info_hash, "a node stopped sending this torrent a day ago: given up");
            // Whether that node still has it, nobody can say.
            let _ = give_up(state, &row.id, &[]);
        }
    }
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

/// Run `f` off the runtime: it writes SQLite and syncs files.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, Refused> + Send + 'static,
) -> Result<T, Refused> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(Refused::inside)?
}

fn answer(r: Result<Value, Refused>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `GET /api/transfers`: what this node speaks, and what it is receiving.
async fn list(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let rows = store(&state)
        .transfers_in("in", &["preparing", "receiving", "adopting"])
        .unwrap_or_default();
    let rows: Vec<Value> = rows
        .iter()
        .map(
            |r| json!({"id": r.id, "info_hash": r.info_hash, "engine": r.engine, "state": r.state}),
        )
        .collect();
    Json(json!({"version": VERSION, "receiving": rows})).into_response()
}

/// `POST /api/transfers`, multipart: `request` (JSON) and `torrent`.
async fn post_prepare(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    mut form: axum::extract::Multipart,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let (mut req, mut blob) = (None, None);
    loop {
        let field = match form.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return Refused::bad(e.to_string()).into_response(),
        };
        let name = field.name().unwrap_or_default().to_string();
        let Ok(bytes) = field.bytes().await else {
            return Refused::bad("the request was cut short").into_response();
        };
        match name.as_str() {
            "request" => req = serde_json::from_slice::<Request>(&bytes).ok(),
            "torrent" => blob = Some(bytes),
            _ => {}
        }
    }
    let (Some(req), Some(blob)) = (req, blob) else {
        return Refused::bad("a request and a torrent are needed").into_response();
    };
    answer(prepare(&state, &req, &blob).await)
}

async fn get_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    answer(status(&state, &id))
}

async fn put_piece(
    State(state): State<AppState>,
    Path((id, index)): Path<(String, u32)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    // Before the body is read: the others wait on the wire, not in memory.
    let _permit = PIECES_IN_HAND.acquire().await;
    let max = typhon_engine::torrent::metainfo::MAX_PIECE_LENGTH as usize;
    let Ok(data) = axum::body::to_bytes(body, max).await else {
        return Refused::bad("the piece was cut short or is too long").into_response();
    };
    answer(
        take_piece(&state, &id, index, data.into())
            .await
            .map(|()| json!({"status": "ok"})),
    )
}

async fn post_commit(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let record = match serde_json::from_str::<Record>(&body) {
        Ok(r) => r,
        Err(e) => return Refused::bad(format!("the record does not read: {e}")).into_response(),
    };
    answer(commit_read(&state, &id, record).await)
}

#[derive(Deserialize)]
struct PastBody {
    info_hash: String,
    #[serde(default)]
    engine: String,
    record: Record,
}

async fn post_past(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let b = match serde_json::from_str::<PastBody>(&body) {
        Ok(b) => b,
        Err(e) => return Refused::bad(format!("the record does not read: {e}")).into_response(),
    };
    answer(add_past_read(&state, &id, b).await)
}

async fn delete_one(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    // What the other node still has. Without a word of it, nothing.
    let said: Value = serde_json::from_str(&body).unwrap_or_default();
    let still = crate::nodes::unhex(said["held"].as_str().unwrap_or_default()).unwrap_or_default();
    answer(
        blocking(move || {
            let left = give_up(&state, &id, &still)?;
            Ok(json!({"status": if left { "left" } else { "cancelled" }}))
        })
        .await,
    )
}

/// The copy a `/api/transfer-source` route is about.
fn source(
    state: &AppState,
    hash: &str,
    query: &str,
) -> Result<(String, String, Arc<TorrentState>), Refused> {
    let hash = hash.to_lowercase();
    let engine = crate::api::query_param(query, "engine").unwrap_or_default();
    let t = crate::api::find_copy(state, &engine, &hash).ok_or_else(|| {
        Refused(
            StatusCode::NOT_FOUND,
            format!("no torrent {hash} in an engine named {engine:?}"),
        )
    })?;
    if state
        .engines
        .get(&engine)
        .is_some_and(|e| e.swarm_network_i2p)
    {
        return Err(Refused::bad("an I2P engine gives no torrent to a node"));
    }
    Ok((engine, hash, t))
}

/// `GET /api/transfer-source/:info_hash?engine=`: its record as it is now.
/// With `held=1`, the pieces its disk still has instead.
async fn get_source(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    if crate::api::query_param(&query, "held").as_deref() == Some("1") {
        let t = match source(&state, &hash, &query) {
            Ok((_, _, t)) => t,
            Err(e) => return e.into_response(),
        };
        return answer(blocking(move || Ok(json!({"held": hex(&still_held(&t))}))).await);
    }
    answer(source(&state, &hash, &query).and_then(|(engine, _, t)| {
        let record = Record::of(&state, &engine, &t).map_err(Refused::inside)?;
        Ok(json!({"version": VERSION, "checking": t.is_being_checked(), "record": record}))
    }))
}

async fn get_source_piece(
    State(state): State<AppState>,
    Path((hash, index)): Path<(String, u32)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let t = match source(&state, &hash, &query) {
        Ok((_, _, t)) => t,
        Err(e) => return e.into_response(),
    };
    if index >= t.meta.num_pieces() {
        return Refused::bad("no such piece").into_response();
    }
    let _permit = PIECES_IN_HAND.acquire().await;
    match read_piece(&t, index).await {
        Ok(data) => data.into_response(),
        Err(why) => Refused(StatusCode::UNPROCESSABLE_ENTITY, why).into_response(),
    }
}

/// A piece of a copy here, checked against the .torrent as it is read.
pub async fn read_piece(t: &TorrentState, index: u32) -> Result<Vec<u8>, String> {
    use typhon_engine::disk::PieceRead;
    typhon_engine::disk::read_verified_piece(t, index)
        .await
        .map_err(|e| match e {
            PieceRead::Checked(_) => {
                format!("piece {index} is damaged on the node that has it: verify the torrent there")
            }
            PieceRead::Absent => format!(
                "the files of piece {index} are missing on the node that has it: verify the torrent there"
            ),
            PieceRead::Unreadable(why) => format!("piece {index} cannot be read: {why}"),
        })
}

/// `POST /api/transfer-source/:info_hash/:what?engine=&id=`: `freeze` the copy
/// and give its last record, `thaw` it, or `release` it once taken over.
async fn post_source(
    State(state): State<AppState>,
    Path((hash, what)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let id = crate::api::query_param(&query, "id").unwrap_or_default();
    if !valid_id(&id) {
        return Refused::bad("the transfer id must be 32 hex digits").into_response();
    }
    answer(match what.as_str() {
        "freeze" => match source(&state, &hash, &query) {
            Ok((engine, hash, _)) => freeze(&state, &id, &engine, &hash, None)
                .await
                .map(|record| json!({"version": VERSION, "record": record})),
            Err(e) => Err(e),
        },
        "thaw" => thaw(&state, &id)
            .await
            .map(|()| json!({"status": "ok"}))
            .map_err(Refused::inside),
        "release" => {
            let keep = crate::api::query_param(&query, "keep_files").as_deref() == Some("1");
            release(&state, &id, keep)
                .await
                .map(|released| json!({"status": "ok", "released": released}))
                .map_err(Refused::inside)
        }
        _ => Err(Refused(
            StatusCode::NOT_FOUND,
            "freeze, thaw or release".into(),
        )),
    })
}

pub fn routes() -> axum::Router<AppState> {
    use axum::extract::DefaultBodyLimit;
    use axum::routing::{get, post, put};
    axum::Router::new()
        .route(
            "/api/transfers",
            get(list)
                .post(post_prepare)
                .layer(DefaultBodyLimit::max(crate::api::ADD_BODY_LIMIT)),
        )
        .route("/api/transfers/:id", get(get_status).delete(delete_one))
        .route("/api/transfers/:id/pieces/:index", put(put_piece))
        // The list of pieces alone is past axum's 2 MB at 8 million of them.
        .route(
            "/api/transfers/:id/commit",
            post(post_commit).layer(DefaultBodyLimit::max(16 << 20)),
        )
        .route(
            "/api/transfers/:id/history",
            post(post_past).layer(DefaultBodyLimit::max(16 << 20)),
        )
        .route("/api/transfer-source/:info_hash", get(get_source))
        .route(
            "/api/transfer-source/:info_hash/pieces/:index",
            get(get_source_piece),
        )
        .route("/api/transfer-source/:info_hash/:what", post(post_source))
}
