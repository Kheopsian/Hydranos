//! Magnet links: read, resolve in the background, add when the metadata is in.
//!
//! The engine already knows how to resolve one (`typhon_engine::magnet`:
//! peers from the magnet's trackers and the DHT, then BEP 9 for the info
//! dict). What this module adds is everything around it that an operator
//! relies on:
//!
//! - **The request is kept in the store.** Resolution takes seconds to
//!   minutes; a restart in between must not lose "add this, in that category,
//!   paused". The row is the request, and it goes only once the torrent is
//!   added or the operator gives up on it.
//! - **A failure is shown, not dropped.** A magnet nobody seeds finds no peer.
//!   It is retried a few times with a growing pause, then left as `failed`
//!   with the reason, where the UI lists it until someone retries or removes
//!   it.
//! - **The add is the add everything else uses.** Once the info dict arrives
//!   it becomes a `.torrent` -- the dict byte for byte, so the info hash is the
//!   magnet's, with the magnet's trackers -- and goes through
//!   `api::add_torrent_bytes`: placement, dedup, the store row, workflows.

use std::time::Duration;

use sha1::{Digest, Sha1};

use crate::api::AppState;

pub use typhon_engine::magnet_uri::parse;

/// How many times a resolution is started before the request is left failed.
pub const MAX_ATTEMPTS: i64 = 4;

/// Wait before attempt `n` (1-based): nothing, then 1, 5 and 15 minutes. A
/// magnet that found no peer at 20:00 may well find one at 20:15; one that
/// found none for half an hour is waiting for an operator.
fn backoff(attempts: i64) -> i64 {
    match attempts {
        0 => 0,
        1 => 60,
        2 => 300,
        _ => 900,
    }
}

/// A `.torrent` around a resolved info dict.
///
/// The dict is written back byte for byte -- re-encoding it could reorder or
/// normalise a key, and the info hash is the SHA-1 of exactly these bytes. The
/// magnet's trackers become one tier each, as libtorrent does with `tr`.
pub fn torrent_from_dict(dict: &[u8], trackers: &[String]) -> Vec<u8> {
    let s = |x: &str| format!("{}:{}", x.len(), x).into_bytes();
    let mut out = b"d".to_vec();
    if let Some(first) = trackers.first() {
        out.extend(s("announce"));
        out.extend(s(first));
        out.extend(s("announce-list"));
        out.push(b'l');
        for t in trackers {
            out.push(b'l');
            out.extend(s(t));
            out.push(b'e');
        }
        out.push(b'e');
    }
    out.extend(s("info"));
    out.extend_from_slice(dict);
    out.push(b'e');
    out
}

pub fn hex(b: &[u8]) -> String {
    typhon_engine::torrent::hex_encode_bytes(b)
}

/// Ask for a magnet to be added. Returns its info hash.
///
/// Everything that can be refused now is refused now -- a link that does not
/// parse, a category with no save path, an engine that does not exist, a
/// torrent already here -- so the only failure left for later is the one
/// nobody can predict: whether the swarm answers.
pub fn request(
    state: &AppState,
    uri: &str,
    category: &str,
    save_path: &str,
    tags: &str,
    paused: bool,
    engine_override: &str,
) -> Result<String, String> {
    request_with(
        state,
        uri,
        category,
        save_path,
        tags,
        paused,
        false,
        engine_override,
    )
}

/// What a qBittorrent add asks of the torrent beyond where it goes: kept with
/// the request and applied once the metadata is in, as for a `.torrent`.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AddOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dl_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sequential: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub first_last: bool,
    /// `contentLayout` Subfolder: a single file gets a folder of its name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subfolder: bool,
    /// `contentLayout` NoSubfolder: refused on a multi-file torrent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_subfolder: bool,
    /// The add asked for a torrent born seed-only (metadata is still fetched:
    /// only piece data is barred).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub seed_only: bool,
    /// One per file, known once the metadata is in; see `skipfiles::Choice`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_priorities: Vec<u8>,
    /// Rules of what adds it, besides those of the category.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skip_files: Vec<String>,
}

impl AddOptions {
    fn encode(&self) -> String {
        if *self == AddOptions::default() {
            String::new()
        } else {
            serde_json::to_string(self).unwrap_or_default()
        }
    }

    fn decode(s: &str) -> AddOptions {
        serde_json::from_str(s).unwrap_or_default()
    }
}

/// `request`, with `seed_mode`: once the metadata is in, the data at the save
/// path is trusted rather than hash-checked.
#[allow(clippy::too_many_arguments)]
pub fn request_with(
    state: &AppState,
    uri: &str,
    category: &str,
    save_path: &str,
    tags: &str,
    paused: bool,
    seed_mode: bool,
    engine_override: &str,
) -> Result<String, String> {
    request_with_options(
        state,
        uri,
        category,
        save_path,
        tags,
        paused,
        seed_mode,
        engine_override,
        &AddOptions::default(),
    )
}

/// `request_with`, and what the add asked of the torrent (`AddOptions`).
#[allow(clippy::too_many_arguments)]
pub fn request_with_options(
    state: &AppState,
    uri: &str,
    category: &str,
    save_path: &str,
    tags: &str,
    paused: bool,
    seed_mode: bool,
    engine_override: &str,
    options: &AddOptions,
) -> Result<String, String> {
    let m = parse(uri)?;
    let hash = hex(&m.info_hash);
    let admission = crate::engines::swarm_admission(&state.engines, &m.info_hash);
    let _network_admission = admission
        .as_ref()
        .map(|gate| gate.lock().unwrap_or_else(|e| e.into_inner()));
    // The category's spread, decided once (see `api::add_torrent_bytes`). A
    // magnet's size is not known yet, so the byte and space figures it moves
    // are the ones measured, not its own.
    let spread = if engine_override.is_empty() && !category.is_empty() {
        crate::spread::resolve_local(state, category, 0, Some(&m.info_hash))?
    } else {
        None
    };
    let engine_override = spread.as_deref().unwrap_or(engine_override);
    let (engine_id, category_path) = crate::api::placement(state, category, engine_override);
    if save_path.is_empty() && category_path.is_empty() {
        return Err(format!(
            "no save path: category {category:?} is unknown and no savepath was given"
        ));
    }
    let engine = state
        .engines
        .get(&engine_id)
        .ok_or_else(|| format!("no engine {engine_id}"))?;
    validate_magnet_network(state, engine, &m.info_hash, &m.trackers)?;
    // Now, not once the metadata is in and nobody is looking any more.
    if engine.role == "race"
        && options
            .file_priorities
            .contains(&typhon_engine::torrent::piece_picker::PRIO_SKIP)
    {
        return Err(crate::engines::RACE_SKIPS_NO_FILE.into());
    }
    if engine.manager.get(&m.info_hash).is_some() {
        return Err(format!("{hash}: already added"));
    }
    let row = crate::store::MagnetRow {
        info_hash: hash.clone(),
        uri: uri.trim().to_string(),
        name: m.name.clone(),
        engine: engine_id,
        category: category.to_string(),
        save_path: save_path.to_string(),
        tags: tags.to_string(),
        paused,
        seed_mode,
        options: options.encode(),
        added_at: crate::store::now_secs(),
        attempts: 0,
        next_try: 0,
        state: "resolving".into(),
        error: String::new(),
    };
    {
        let store = state.store.lock().map_err(|_| "store lock")?;
        store.put_magnet(&row).map_err(|e| e.to_string())?;
    }
    // Started now rather than at the next tick: a magnet pasted by hand
    // should not sit two seconds doing nothing.
    let _ = kick(state, &row);
    Ok(hash)
}

pub(crate) fn validate_magnet_network(
    state: &AppState,
    engine: &crate::engines::Engine,
    hash: &[u8; 20],
    _trackers: &[String],
) -> Result<(), String> {
    crate::engines::check_swarm_add(state, engine, hash)?;
    if engine.swarm_network_i2p {
        return Err("I2P magnets are unsupported; add a .torrent file".into());
    }
    Ok(())
}

/// Start a resolution in the engine the request is for.
fn kick(state: &AppState, row: &crate::store::MagnetRow) -> Result<(), String> {
    let m = parse(&row.uri)?;
    let engine = state
        .engines
        .get(&row.engine)
        .ok_or_else(|| format!("no engine {}", row.engine))?;
    validate_magnet_network(state, engine, &m.info_hash, &m.trackers)?;
    resolve_on(state, engine, m)
}

/// Resolve a magnet in one engine, whose network the caller has checked.
pub(crate) fn resolve_on(
    state: &AppState,
    engine: &crate::engines::Engine,
    m: typhon_engine::magnet_uri::Magnet,
) -> Result<(), String> {
    // The binding the peers are dialled from. An engine that is not on the
    // network has none, and resolving from the default route would show the
    // swarm this host's own address.
    let cfg = engine
        .engine_config
        .get()
        .ok_or_else(|| format!("engine {} is not on the network", engine.id))?;
    // The announce option as it is now, not as the engine started with it.
    let mut cfg = cfg.clone();
    cfg.announce_cleartext_passkey = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .announce_cleartext_passkey
        .clone();
    cfg.tracker_refuse_internal = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .tracker_refuse_internal;
    engine.manager.magnet().start(
        m.info_hash,
        m.trackers,
        m.peers,
        &cfg,
        None,
        engine.manager.dht().map(|d| d.handle()),
    );
    Ok(())
}

/// One pass over the waiting requests. Returns how many were added.
pub fn drive(state: &AppState) -> usize {
    use typhon_engine::magnet::JobState;
    let rows = match state.store.lock() {
        Ok(s) => s.magnets_resolving().unwrap_or_default(),
        Err(_) => return 0,
    };
    let now = crate::store::now_secs();
    let mut added = 0;
    for mut row in rows {
        let Some(engine) = state.engines.get(&row.engine) else {
            let why = format!("no engine {}", row.engine);
            fail(state, &mut row, &why);
            continue;
        };
        let Some(ih) = crate::store::hex20(&row.info_hash) else {
            continue;
        };
        match engine.manager.magnet().state_of(&ih) {
            // Nothing running: first try after a restart, or the pause after
            // a failure is over.
            None => {
                if now >= row.next_try {
                    if let Err(e) = kick(state, &row) {
                        // Not on the network YET is the normal state for the
                        // first seconds after a start. Only give up once the
                        // request has waited long enough to know.
                        if now - row.added_at > 600 {
                            fail(state, &mut row, &e);
                        }
                    }
                }
            }
            Some(JobState::Resolving) => {}
            Some(JobState::Failed(e)) => {
                engine.manager.magnet().forget(&ih);
                row.attempts += 1;
                if row.attempts >= MAX_ATTEMPTS {
                    fail(state, &mut row, &e);
                } else {
                    row.next_try = now + backoff(row.attempts);
                    row.error = e;
                    save(state, &row);
                }
            }
            Some(JobState::Done(dict)) => {
                engine.manager.magnet().forget(&ih);
                if complete(state, &mut row, &dict, now) {
                    added += 1;
                }
            }
        }
    }
    added
}

/// The metadata is in: check it, build the .torrent, add it. True if added.
pub(crate) fn complete(
    state: &AppState,
    row: &mut crate::store::MagnetRow,
    dict: &[u8],
    now: i64,
) -> bool {
    let Some(ih) = crate::store::hex20(&row.info_hash) else {
        return false;
    };
    // BEP 9 peers are strangers: the dict is only the torrent if it hashes
    // to the magnet's info hash.
    let got: [u8; 20] = Sha1::digest(dict).into();
    if got != ih {
        row.attempts += 1;
        row.next_try = now + backoff(row.attempts);
        row.error = "a peer sent metadata that does not match the info hash".into();
        if row.attempts >= MAX_ATTEMPTS {
            let e = row.error.clone();
            fail(state, row, &e);
        } else {
            save(state, row);
        }
        return false;
    }
    let trackers = parse(&row.uri).map(|m| m.trackers).unwrap_or_default();
    let bytes = torrent_from_dict(dict, &trackers);
    let opts = AddOptions::decode(&row.options);
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes);
    // A v2-only torrent is known by its SHA-256, not by the SHA-1 checked
    // above: added, it would be another torrent than the one asked for.
    if meta.as_ref().is_ok_and(|m| m.info_hash != ih) {
        fail(
            state,
            row,
            "the metadata is a v2-only torrent, which a btih magnet cannot name; add the .torrent file instead",
        );
        return false;
    }
    // The layout is only knowable now: whether the torrent is one file.
    if opts.no_subfolder && meta.is_ok_and(|m| m.multi_file) {
        fail(
            state,
            row,
            "contentLayout NoSubfolder on a multi-file torrent is not supported",
        );
        return false;
    }
    let save_path = match crate::api::add_save_path(
        state,
        &bytes,
        &row.category,
        &row.engine,
        &row.save_path,
        opts.subfolder,
    ) {
        Ok(p) => p,
        Err(e) => {
            fail(state, row, &e);
            return false;
        }
    };
    match crate::api::add_torrent_bytes_flagged(
        state,
        &bytes,
        &row.category,
        &save_path,
        &row.tags,
        row.paused,
        row.seed_mode,
        &row.engine,
        opts.seed_only,
        &crate::skipfiles::Choice {
            priorities: opts.file_priorities,
            rules: opts.skip_files,
        },
    ) {
        Ok((hash, _)) => {
            crate::api::apply_add_options(
                state,
                &hash,
                opts.up_limit,
                opts.dl_limit,
                opts.sequential,
                opts.first_last,
            );
            tracing::info!(info_hash = %row.info_hash, name = %row.name, "magnet resolved and added");
            forget(state, &row.info_hash);
            true
        }
        Err(e) if e.contains("already added") => {
            forget(state, &row.info_hash);
            false
        }
        Err(e) => {
            fail(state, row, &e);
            false
        }
    }
}

fn save(state: &AppState, row: &crate::store::MagnetRow) {
    if let Ok(s) = state.store.lock() {
        crate::store::log_store("put_magnet", s.put_magnet(row));
    }
}

fn fail(state: &AppState, row: &mut crate::store::MagnetRow, why: &str) {
    tracing::warn!(info_hash = %row.info_hash, error = %why, "magnet given up");
    row.state = "failed".into();
    row.error = why.to_string();
    save(state, row);
}

/// Drop a request, and whatever resolution is running for it.
pub fn forget(state: &AppState, info_hash: &str) -> bool {
    let row = state
        .store
        .lock()
        .ok()
        .and_then(|s| s.magnet(info_hash).ok().flatten());
    if let (Some(row), Some(ih)) = (&row, crate::store::hex20(info_hash)) {
        if let Some(engine) = state.engines.get(&row.engine) {
            engine.manager.magnet().discard(&ih);
        }
    }
    state
        .store
        .lock()
        .map(|s| s.delete_magnet(info_hash).unwrap_or(false))
        .unwrap_or(false)
}

/// Put a failed request back in line, from the first attempt.
pub fn retry(state: &AppState, info_hash: &str) -> bool {
    let Some(mut row) = state
        .store
        .lock()
        .ok()
        .and_then(|s| s.magnet(info_hash).ok().flatten())
    else {
        return false;
    };
    // A failed row no longer reserves its hash. Recheck before making it
    // active again, under the same per-hash gate as torrent admission.
    let admission = if crate::engines::has_i2p(&state.engines) {
        let Some(hash) = crate::store::hex20(&row.info_hash) else {
            return false;
        };
        crate::engines::swarm_admission(&state.engines, &hash)
    } else {
        None
    };
    let _admission = admission
        .as_ref()
        .map(|gate| gate.lock().unwrap_or_else(|e| e.into_inner()));
    if crate::engines::has_i2p(&state.engines) {
        let Ok(m) = parse(&row.uri) else {
            return false;
        };
        let Some(engine) = state.engines.get(&row.engine) else {
            return false;
        };
        if validate_magnet_network(state, engine, &m.info_hash, &m.trackers).is_err() {
            return false;
        }
    }
    row.state = "resolving".into();
    row.attempts = 0;
    row.next_try = 0;
    row.error.clear();
    save(state, &row);
    true
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;

fn unauthorised() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({"error": "Invalid or missing API key"})),
    )
        .into_response()
}

/// The magnets waiting for metadata, and the ones that gave up.
async fn list(
    State(state): State<AppState>,
    RawQuery(q): RawQuery,
    headers: HeaderMap,
) -> Response {
    if !crate::api::authorised(&state, &headers, &q.unwrap_or_default()) {
        return unauthorised();
    }
    let rows = state
        .store
        .lock()
        .ok()
        .and_then(|s| s.magnets().ok())
        .unwrap_or_default();
    let out: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "info_hash": r.info_hash,
                "name": if r.name.is_empty() { &r.info_hash } else { &r.name },
                "engine": r.engine,
                "category": r.category,
                "added_at": r.added_at,
                "attempts": r.attempts,
                "next_try": r.next_try,
                "state": r.state,
                "error": r.error,
            })
        })
        .collect();
    Json(serde_json::json!({"magnets": out})).into_response()
}

async fn remove(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    RawQuery(q): RawQuery,
    headers: HeaderMap,
) -> Response {
    if !crate::api::authorised(&state, &headers, &q.unwrap_or_default()) {
        return unauthorised();
    }
    if forget(&state, &hash.to_ascii_lowercase()) {
        Json(serde_json::json!({"status": "ok"})).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no such magnet"})),
        )
            .into_response()
    }
}

async fn retry_route(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    RawQuery(q): RawQuery,
    headers: HeaderMap,
) -> Response {
    if !crate::api::authorised(&state, &headers, &q.unwrap_or_default()) {
        return unauthorised();
    }
    if retry(&state, &hash.to_ascii_lowercase()) {
        Json(serde_json::json!({"status": "resolving"})).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no such magnet"})),
        )
            .into_response()
    }
}

pub fn routes() -> axum::Router<AppState> {
    use axum::routing::{delete, get, post};
    axum::Router::new()
        .route("/api/magnets", get(list))
        .route("/api/magnets/:hash", delete(remove))
        .route("/api/magnets/:hash/retry", post(retry_route))
}

/// The driver. Every two seconds: cheap when nothing waits (one indexed read
/// of an empty table), and a resolved magnet is added within two seconds.
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        loop {
            if !crate::shutdown::sleep(Duration::from_secs(2)).await {
                return;
            }
            let st = state.clone();
            let _ = tokio::task::spawn_blocking(move || {
                drive(&st);
                crate::magnet_preview::sweep(&st);
            })
            .await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⭐ The rebuilt .torrent has the magnet's info hash: the dict is kept
    /// byte for byte, and the file parses with the trackers as tiers.
    #[test]
    fn the_rebuilt_torrent_has_the_magnets_info_hash() {
        let dict =
            b"d6:lengthi16384e4:name4:book12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAAe"
                .to_vec();
        let want: [u8; 20] = Sha1::digest(&dict).into();
        let bytes = torrent_from_dict(
            &dict,
            &[
                "udp://t.example:1337/announce".into(),
                "https://t2.example/a".into(),
            ],
        );
        let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes).expect("parses");
        assert_eq!(meta.info_hash, want);
        assert_eq!(meta.name, "book");
        let no_trackers = torrent_from_dict(&dict, &[]);
        assert_eq!(
            typhon_engine::torrent::metainfo::parse_torrent_bytes(&no_trackers)
                .unwrap()
                .info_hash,
            want
        );
    }

    #[test]
    fn the_pause_between_attempts_grows_and_stops_growing() {
        assert_eq!(
            (backoff(0), backoff(1), backoff(2), backoff(3), backoff(9)),
            (0, 60, 300, 900, 900)
        );
    }
}

#[cfg(test)]
mod flow_tests {
    use super::*;
    use crate::api::testing::{body_json, keyed, state_from, TestState};

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn st(tag: &str) -> TestState {
        state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"))
    }

    /// An info dict, and the magnet that names it.
    fn dict_and_magnet(name: &str) -> (Vec<u8>, String) {
        let dict = format!(
            "d6:lengthi16384e4:name{}:{name}12:piece lengthi16384e6:pieces20:BBBBBBBBBBBBBBBBBBBBe",
            name.len()
        )
        .into_bytes();
        let ih: [u8; 20] = Sha1::digest(&dict).into();
        let uri = format!(
            "magnet:?xt=urn:btih:{}&dn={name}&tr=udp%3A%2F%2Ft.example%3A1337%2Fannounce",
            hex(&ih)
        );
        (dict, uri)
    }

    fn row(s: &TestState, hash: &str) -> Option<crate::store::MagnetRow> {
        s.state.store.lock().unwrap().magnet(hash).unwrap()
    }

    /// The turn that runs every two seconds reads the requests it has to
    /// drive, not every one that ever failed; those stay listed.
    #[test]
    fn a_turn_does_not_read_the_requests_already_given_up() {
        let s = st("mag-turn");
        for i in 0..50 {
            let failed = crate::store::MagnetRow {
                info_hash: format!("{i:040x}"),
                uri: format!("magnet:?xt=urn:btih:{i:040x}"),
                name: String::new(),
                engine: "hoard".into(),
                category: String::new(),
                save_path: "/tmp".into(),
                tags: String::new(),
                paused: false,
                seed_mode: false,
                options: String::new(),
                added_at: i,
                attempts: MAX_ATTEMPTS,
                next_try: 0,
                state: "failed".into(),
                error: "no peer".into(),
            };
            s.state.store.lock().unwrap().put_magnet(&failed).unwrap();
        }
        let read = || crate::store::MAGNET_ROWS_READ.with(|c| c.get());
        let before = read();
        assert_eq!(drive(&s.state), 0);
        assert_eq!(read() - before, 0, "failed requests read on every turn");
        assert_eq!(s.state.store.lock().unwrap().magnets().unwrap().len(), 50);
    }

    /// Refused now, whatever can be refused now: a link that is not one, a
    /// request with nowhere to put the data, a torrent already here.
    #[test]
    fn what_can_be_refused_up_front_is() {
        let s = st("mag-refuse");
        assert!(
            request(&s.state, "not a magnet", "", "/tmp", "", false, "hoard")
                .unwrap_err()
                .contains("not a magnet")
        );
        let (_, uri) = dict_and_magnet("nowhere");
        assert!(
            request(&s.state, &uri, "no-such-category", "", "", false, "hoard")
                .unwrap_err()
                .contains("no save path")
        );
        assert!(
            s.state.store.lock().unwrap().magnets().unwrap().is_empty(),
            "nothing kept for a refusal"
        );
    }

    /// ⭐ The whole path once the metadata is in: the rebuilt torrent is
    /// added with what was asked -- engine, save path, tags, paused -- under
    /// the magnet's info hash, with the magnet's tracker, and the request
    /// is gone.
    #[test]
    fn resolved_metadata_is_added_as_asked_and_the_request_goes() {
        let s = st("mag-done");
        let (dict, uri) = dict_and_magnet("resolved-book");
        let hash =
            request(&s.state, &uri, "", "/tmp", "books,new", true, "hoard").expect("accepted");
        let mut r = row(&s, &hash).expect("kept in the store");
        assert_eq!(r.state, "resolving");

        assert!(complete(&s.state, &mut r, &dict, crate::store::now_secs()));
        assert!(row(&s, &hash).is_none(), "the request is done with");
        let (engine, t) = crate::api::find_torrent(&s.state, &hash).expect("the torrent is here");
        assert_eq!(engine, "hoard");
        assert_eq!(t.meta.name, "resolved-book");
        assert!(
            t.is_paused.load(std::sync::atomic::Ordering::Relaxed),
            "added paused, as asked"
        );
        assert_eq!(
            t.live_trackers.read().concat(),
            vec!["udp://t.example:1337/announce".to_string()]
        );
        let tags = s.state.store.lock().unwrap().tags_of(&hash);
        assert_eq!(tags, vec!["books".to_string(), "new".to_string()]);
        // And a second request for it is refused: it is here now.
        assert!(request(&s.state, &uri, "", "/tmp", "", false, "hoard")
            .unwrap_err()
            .contains("already added"));
    }

    /// ⭐ What a qBittorrent add asked -- caps, download order, a folder for
    /// a single file -- survives the wait for the metadata, a restart
    /// included (it is in the store), and lands on the torrent.
    #[test]
    fn a_magnets_add_options_wait_for_it_and_land_on_the_torrent() {
        let s = st("mag-opts");
        let (dict, uri) = dict_and_magnet("opts-book");
        let opts = AddOptions {
            up_limit: Some(51_200),
            dl_limit: None,
            sequential: true,
            first_last: false,
            subfolder: true,
            no_subfolder: false,
            seed_only: false,
            file_priorities: vec![6],
            skip_files: vec!["*.nfo".into()],
        };
        let hash =
            request_with_options(&s.state, &uri, "", "/tmp", "", true, false, "hoard", &opts)
                .expect("accepted");
        let mut r = row(&s, &hash).expect("kept");
        assert_eq!(
            AddOptions::decode(&r.options),
            opts,
            "kept with the request"
        );
        assert!(complete(&s.state, &mut r, &dict, crate::store::now_secs()));
        let (_, t) = crate::api::find_torrent(&s.state, &hash).expect("added");
        assert_eq!(t.rate_limits().0, 51_200, "upLimit");
        assert!(t.download_order().sequential, "sequentialDownload");
        assert_eq!(
            *t.save_path.read(),
            std::path::PathBuf::from("/tmp/opts-book"),
            "Subfolder on a single file"
        );
    }

    /// ⭐ A magnet asked seed-only is kept so with its request and the torrent
    /// it becomes is born seed-only (started, no `skip_checking` involved).
    /// The metadata itself was fetched: only piece data is barred.
    #[test]
    fn a_seed_only_magnet_becomes_a_seed_only_torrent() {
        let s = st("mag-seedonly");
        let (dict, uri) = dict_and_magnet("so-book");
        let opts = AddOptions {
            seed_only: true,
            ..Default::default()
        };
        let hash =
            request_with_options(&s.state, &uri, "", "/tmp", "", false, true, "hoard", &opts)
                .expect("accepted");
        let mut r = row(&s, &hash).expect("kept");
        assert!(AddOptions::decode(&r.options).seed_only, "kept");
        assert!(complete(&s.state, &mut r, &dict, crate::store::now_secs()));
        let (_, t) = crate::api::find_torrent(&s.state, &hash).expect("added");
        assert!(t.is_seed_only(), "born seed-only");
        assert!(!t.seed_mode, "and checked, whatever skip_checking said");
        assert_eq!(
            t.total_downloaded
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }

    /// NoSubfolder on a multi-file torrent is refused, as for a `.torrent`,
    /// and the request says why instead of resolving forever.
    #[test]
    fn no_subfolder_on_a_multi_file_magnet_fails_with_the_reason() {
        let s = st("mag-nosub");
        let dict = b"d5:filesld6:lengthi16384e4:pathl1:aeee4:name5:multi12:piece lengthi16384e6:pieces20:CCCCCCCCCCCCCCCCCCCCe".to_vec();
        let ih: [u8; 20] = Sha1::digest(&dict).into();
        let uri = format!("magnet:?xt=urn:btih:{}&dn=multi", hex(&ih));
        let opts = AddOptions {
            no_subfolder: true,
            ..Default::default()
        };
        let hash =
            request_with_options(&s.state, &uri, "", "/tmp", "", true, false, "hoard", &opts)
                .unwrap();
        let mut r = row(&s, &hash).unwrap();
        assert!(!complete(&s.state, &mut r, &dict, crate::store::now_secs()));
        assert!(crate::api::find_torrent(&s.state, &hash).is_none());
        let r = row(&s, &hash).unwrap();
        assert_eq!(r.state, "failed");
        assert!(r.error.contains("NoSubfolder"), "{}", r.error);
    }

    /// No options: nothing stored, the column stays empty.
    #[test]
    fn default_options_are_not_stored() {
        assert_eq!(AddOptions::default().encode(), "");
        assert_eq!(AddOptions::decode(""), AddOptions::default());
    }

    /// Metadata that does not hash to the magnet is a stranger's: not added,
    /// counted as a failed attempt, retried later.
    #[test]
    fn metadata_that_does_not_match_is_never_added() {
        let s = st("mag-forged");
        let (_, uri) = dict_and_magnet("genuine");
        let (other, _) = dict_and_magnet("forged");
        let hash = request(&s.state, &uri, "", "/tmp", "", false, "hoard").unwrap();
        let mut r = row(&s, &hash).unwrap();
        let now = crate::store::now_secs();
        assert!(!complete(&s.state, &mut r, &other, now));
        assert!(crate::api::find_torrent(&s.state, &hash).is_none());
        let r = row(&s, &hash).unwrap();
        assert_eq!((r.state.as_str(), r.attempts), ("resolving", 1));
        assert!(r.next_try > now, "and waits before the next try");
        assert!(r.error.contains("does not match"));
    }

    /// A v2-only info dict whose SHA-1 is the magnet's btih parses under its
    /// SHA-256: refused, not added under a hash nobody asked for.
    #[test]
    fn a_v2_only_dict_behind_a_btih_magnet_is_never_added() {
        let s = st("mag-v2only");
        let mut dict = b"d9:file treed4:bookd0:d6:lengthi16384e11:pieces root32:".to_vec();
        dict.extend_from_slice(&[b'R'; 32]);
        dict.extend_from_slice(b"eee12:meta versioni2e4:name4:book12:piece lengthi16384ee");
        let ih: [u8; 20] = Sha1::digest(&dict).into();
        let parsed =
            typhon_engine::torrent::metainfo::parse_torrent_bytes(&torrent_from_dict(&dict, &[]))
                .expect("a well-formed v2 torrent");
        assert_ne!(parsed.info_hash, ih);

        let uri = format!("magnet:?xt=urn:btih:{}", hex(&ih));
        let hash = request(&s.state, &uri, "", "/tmp", "", true, "hoard").unwrap();
        let mut r = row(&s, &hash).unwrap();
        assert!(!complete(&s.state, &mut r, &dict, crate::store::now_secs()));
        assert!(crate::api::find_torrent(&s.state, &hex(&parsed.info_hash)).is_none());
        let r = row(&s, &hash).expect("the request stays, with the reason");
        assert_eq!(r.state, "failed");
        assert!(r.error.contains("v2-only"), "{}", r.error);
    }

    /// An engine that never gets on the network cannot resolve: the request
    /// waits a while (the first seconds after a start are normal), then is
    /// shown as failed with the reason rather than waiting forever.
    #[test]
    fn a_request_no_engine_can_serve_ends_up_failed_with_the_reason() {
        let s = st("mag-offline");
        let (_, uri) = dict_and_magnet("stuck");
        let hash = request(&s.state, &uri, "", "/tmp", "", false, "hoard").unwrap();
        drive(&s.state);
        assert_eq!(
            row(&s, &hash).unwrap().state,
            "resolving",
            "young: still waiting"
        );
        let mut r = row(&s, &hash).unwrap();
        r.added_at -= 3600;
        s.state.store.lock().unwrap().put_magnet(&r).unwrap();
        drive(&s.state);
        let r = row(&s, &hash).unwrap();
        assert_eq!(r.state, "failed");
        assert!(r.error.contains("not on the network"), "{}", r.error);
        assert!(retry(&s.state, &hash));
        assert_eq!(row(&s, &hash).unwrap().state, "resolving");
        assert!(forget(&s.state, &hash));
        assert!(row(&s, &hash).is_none());
    }

    /// The native add answers 202 for a magnet and lists it; the routes
    /// remove it.
    #[tokio::test]
    async fn the_api_accepts_a_magnet_lists_it_and_removes_it() {
        let s = st("mag-api");
        let (_, uri) = dict_and_magnet("apibook");
        let body = serde_json::json!({"magnet_uri": uri, "save_path": "/tmp", "engine": "hoard"})
            .to_string();
        let r =
            crate::api::post_torrent_add(State(s.state.clone()), RawQuery(None), keyed(KEY), body)
                .await;
        assert_eq!(r.status(), axum::http::StatusCode::ACCEPTED);
        let v = body_json(r).await;
        let hash = v["info_hash"].as_str().unwrap().to_string();
        assert_eq!(v["status"], "resolving");

        let listed =
            body_json(list(State(s.state.clone()), RawQuery(None), keyed(KEY)).await).await;
        assert_eq!(listed["magnets"][0]["info_hash"], hash);
        assert_eq!(listed["magnets"][0]["name"], "apibook");
        let gone = remove(
            State(s.state.clone()),
            Path(hash.clone()),
            RawQuery(None),
            keyed(KEY),
        )
        .await;
        assert!(gone.status().is_success());
        let again = remove(
            State(s.state.clone()),
            Path(hash),
            RawQuery(None),
            keyed(KEY),
        )
        .await;
        assert_eq!(again.status(), axum::http::StatusCode::NOT_FOUND);
        assert_eq!(
            list(
                State(s.state.clone()),
                RawQuery(None),
                axum::http::HeaderMap::new()
            )
            .await
            .status(),
            axum::http::StatusCode::UNAUTHORIZED
        );
    }
}
