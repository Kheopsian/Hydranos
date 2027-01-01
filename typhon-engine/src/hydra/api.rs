//! The HTTP surface of the unified daemon.
//!
//! This is the half that used to be a separate Go process. The point of moving
//! it here is not that Rust is faster at serving JSON: it is that a handler in
//! this file can read engine state directly, where the Go one had to ask for it
//! over a socket and keep its own copy of the answer. That copy -- 313 call
//! sites across the Go tree, and roughly 6.6 KB of live heap per torrent -- is
//! what this port deletes.
//!
//! Routes are ported in slices, and each slice is checked against the Go binary
//! by tools/paritydiff before the next one starts.

#[path = "api_qbit.rs"]
mod api_qbit;
#[cfg(test)]
pub(crate) use api_qbit::engine_qbit_rows;
#[cfg(test)]
pub(crate) use api_qbit::qbit_default_save_path;
use api_qbit::*;

use axum::{
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use std::net::ToSocketAddrs;
use std::sync::Arc;

use crate::config::Config;

/// The version string this build reports.
///
/// It must stay in lockstep with internal/version/version.go for as long as the
/// two binaries coexist: /api/update-check publishes it, and the release
/// pipeline compares it against the changelog.
pub const HYDRANOS_VERSION: &str = "4.15.1";

type UpdateCheckCache = Option<(std::time::Instant, String, String)>;

/// The process's own public addresses, (v4, v6).
pub type PublicIp = Arc<tokio::sync::Mutex<(String, String)>>;

/// The Records card's answer, and when it was computed.
///
/// Computing it reads every row of `bench_samples` -- 1.7M of them, some six
/// seconds. 3.x served a cached copy and refreshed it in the background; the
/// port did the computation on every request instead, and the overview header
/// does not paint until this answers. Hence: same cache, same 30 minute TTL.
#[derive(Default)]
pub struct RecordsCache {
    pub value: Option<serde_json::Value>,
    pub at: Option<std::time::Instant>,
    pub computing: bool,
}

pub type Records = Arc<std::sync::Mutex<RecordsCache>>;

/// How long a computed answer stays good. All-time records do not move often,
/// and a stale figure here is invisible next to a six second stall.
const RECORDS_TTL: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Recompute the records off the request path, on a read-only connection.
///
/// Returns immediately if another refresh is already running: two concurrent
/// scans of the same 1.7M rows would only make each other slower.
pub fn refresh_records(path: std::path::PathBuf, cache: Records) {
    {
        let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
        if c.computing {
            return;
        }
        c.computing = true;
    }
    tokio::task::spawn_blocking(move || {
        // `computing` is cleared through a guard, not at the end of the happy
        // path: a panic here would otherwise leave the flag set and every later
        // refresh would return early, so the card would stay empty forever with
        // nothing in the log to say why.
        struct Clear(Records);
        impl Drop for Clear {
            fn drop(&mut self) {
                self.0.lock().unwrap_or_else(|e| e.into_inner()).computing = false;
            }
        }
        let _clear = Clear(cache.clone());

        let computed =
            crate::benchdb::BenchDb::open_read_only(&path).and_then(|db| db.records_payload());
        match computed {
            Ok(value) => {
                let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
                c.value = Some(value);
                c.at = Some(std::time::Instant::now());
                tracing::info!("records refreshed");
            }
            // Keep the previous answer: an empty Records card is worse than one
            // that is half an hour old. But say so -- a silent failure here is
            // what made the card look merely slow instead of broken.
            Err(e) => tracing::warn!(path = %path.display(), "records refresh failed: {e:#}"),
        }
    });
}

/// Where "today" starts, including bytes checkpointed by earlier processes.
///
/// "This session" needs no mark of its own. Each engine counts the bytes it
/// moves from zero at boot (`TorrentManager::moved`), so it is never a lifetime
/// total minus an offset. That model -- lifetime counters summed over the
/// LOADED torrents, minus a boot mark, with every delete and every fall of the
/// sum compensated by hand -- is what made `day_uploaded` read 321 TB once
/// (no mark), erase 7 TB in a day (no compensation), and on 01/10/2026 jump by
/// the lifetime bytes of 1,813 deleted torrents (compensated twice, because the
/// sum it read was a cache one tick behind the delete). A counter that only
/// ever adds what moved cannot be moved by a delete.
#[derive(Default)]
pub struct Odometer {
    /// Session totals at midnight, or negative carried totals after a restart.
    pub day_baseline: (i64, i64),
    /// The date that baseline belongs to, `YYYY-MM-DD` in Europe/Paris. Empty
    /// until the first read, which then opens the day where the session is.
    pub day_date: String,
}

impl Odometer {
    /// Restore today's bytes before sampling the new process's counters.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed JSON or negative saved totals.
    pub fn restore(&mut self, saved: &str) -> anyhow::Result<()> {
        let (date, up, down): (String, i64, i64) = serde_json::from_str(saved)?;
        anyhow::ensure!(up >= 0 && down >= 0, "negative daily traffic totals");
        if date == self.day_date {
            self.day_baseline = (-up, -down);
        }
        Ok(())
    }

    fn checkpoint(&mut self, session: (i64, i64), today: &str) -> String {
        let (up, down) = self.day(session, today);
        serde_json::to_string(&(today, up, down)).expect("daily traffic tuple serializes")
    }

    /// The odometer of a process that has moved nothing yet: today starts at
    /// zero, on today's date.
    pub fn at_boot() -> Self {
        Self {
            day_baseline: (0, 0),
            day_date: local_date(),
        }
    }

    /// Today's bytes, given the session total and today's local date. Rolls
    /// the baseline when the date changes.
    ///
    /// A restored baseline can be negative, carrying earlier processes' bytes.
    pub fn day(&mut self, session: (i64, i64), today: &str) -> (i64, i64) {
        if self.day_date != today {
            self.day_date = today.to_string();
            self.day_baseline = session;
        }
        (
            session.0.saturating_sub(self.day_baseline.0),
            session.1.saturating_sub(self.day_baseline.1),
        )
    }
}

pub type Odo = Arc<std::sync::Mutex<Odometer>>;

/// Database setting holding the last daily traffic checkpoint.
pub(crate) const DAILY_TRAFFIC_KEY: &str = "daily_traffic";

/// Persist a checkpoint without blocking a Tokio worker or dashboard reads.
///
/// # Errors
///
/// Returns an error if the blocking task fails or the database write fails.
///
/// # Cancellation
///
/// Once started, the blocking write may finish even if the caller stops waiting.
pub(crate) async fn save_daily_traffic(state: AppState) -> anyhow::Result<()> {
    save_daily_traffic_on(state, local_date).await
}

/// [`save_daily_traffic`] with the date read from `today`, so a test can pin
/// the day instead of depending on the clock.
async fn save_daily_traffic_on(state: AppState, today: fn() -> String) -> anyhow::Result<()> {
    use anyhow::Context as _;

    tokio::task::spawn_blocking(move || {
        // Serialize saves before sampling, so an older snapshot cannot win.
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        let saved = {
            let mut odo = state.odometer.lock().unwrap_or_else(|e| e.into_inner());
            odo.checkpoint(state.engines.moved_totals(), &today())
        };
        store.put_setting(DAILY_TRAFFIC_KEY, &saved)
    })
    .await
    .context("daily traffic checkpoint task failed")?
}

/// Today's date in the daemon's local zone, `YYYY-MM-DD`.
///
/// Local, not UTC: the operator's day ends at midnight where they are, and the
/// container is given TZ=Europe/Paris for exactly this.
fn local_date() -> String {
    crate::platform::local_date()
}

/// (lifetime, session, day) bytes, each as (up, down).
///
/// Rolls the day baseline when the local date changes, so calling it on a timer
/// is what keeps the figure honest on a node nobody is looking at -- 3.x reset
/// only on the first request of the new day, and the counter sat on yesterday's
/// baseline until someone opened the page.
pub fn session_and_day(state: &AppState) -> ((i64, i64), (i64, i64), (i64, i64)) {
    // Lifetime totals returned too: every caller needs them alongside, and
    // summing 300k counters twice per frame is the kind of waste that only
    // shows up as a warm CPU.
    let lifetime = state.engines.session_totals();
    let mut odo = state.odometer.lock().unwrap_or_else(|e| e.into_inner());
    // Sample under the same lock as checkpoints and midnight rollover.
    let session = state.engines.moved_totals();
    let day = odo.day(session, &local_date());
    (lifetime, session, day)
}

/// One engine's "since this process started" totals: what that engine has
/// moved, counted by the engine itself.
pub fn engine_session(state: &AppState, engine_id: &str) -> (i64, i64) {
    state.engines.moved_of(engine_id)
}

#[derive(Clone)]
pub struct AppState {
    /// Imports in flight, by job id. An import outlives the request that
    /// started it, so its progress lives where the later polls can find it.
    pub imports:
        Arc<std::sync::Mutex<std::collections::HashMap<String, Arc<crate::importer::Progress>>>>,
    /// The folders the agent endpoint may read a `.torrent` from, as the config
    /// FILE said at startup. Never the live configuration: a settings edit
    /// that changes `data_dir` must not move what a caller may read.
    pub boot_roots: Arc<crate::pathroots::BootRoots>,
    /// Places for folder listings (`fslist`): at most a few read at once, and
    /// a caller that cannot get one in time is told so.
    pub listing_slots: Arc<tokio::sync::Semaphore>,
    /// The live configuration.
    ///
    /// Swappable because the settings endpoints edit default.toml and the
    /// change has to be visible to the very next GET: a UI that writes a value
    /// and reads back the old one is indistinguishable from a write that failed.
    pub config: Arc<std::sync::RwLock<Arc<Config>>>,
    /// Path the config was loaded from. /api/settings re-reads this file rather
    /// than serialising the parsed struct, exactly as the Go handler does: the
    /// UI edits the file, and a struct round trip would silently drop any key
    /// the daemon does not model yet.
    pub config_path: std::path::PathBuf,
    /// Cached answer of the GitHub tag lookup, with the instant it was taken.
    pub update_check: Arc<tokio::sync::Mutex<UpdateCheckCache>>,
    /// The engines, in this process. Handlers read their state directly.
    pub engines: Arc<crate::engines::EngineHost>,
    /// The durable store, shared with 3.x and opened on the same file.
    pub store: Arc<crate::store::StoreLock>,
    /// Last known public addresses, (v4, v6). Empty until a lookup succeeds.
    pub public_ip: PublicIp,
    /// Last per-engine exit measurement, and when it was taken.
    pub net_engines: crate::netprobe::Snapshot,
    /// When `?refresh=1` last measured them.
    pub exit_refresh: crate::netprobe::LastRefresh,
    /// The magnets looked into without being added.
    pub magnet_previews: crate::magnet_preview::Previews,
    /// Marks that turn the engines' lifetime counters into session and day.
    pub odometer: Odo,
    /// Cached Records card, refreshed off the request path.
    pub records: Records,
    /// Where bench.db lives, so a refresh can open its own read-only handle.
    pub bench_path: std::path::PathBuf,
    /// Unix time this process started, for the uptime figure.
    pub started_at: i64,
    /// Recent log lines, for the Logs tab and its stream.
    pub logs: crate::logbuf::LogBuffer,
    /// Changes a returning client can be told about without re-streaming the
    /// whole library. See `reconnect`.
    pub reconnect: Arc<crate::reconnect::Ring>,
    /// The measurement database, when one could be opened.
    ///
    /// `None` is a normal state and not a failure: the timeline is
    /// observability, and losing it must never cost the seedbox. Every route
    /// that reads it then answers empty, exactly as 3.x does.
    pub bench: Option<crate::benchdb::Shared>,
    /// Live cookie sessions for the qBittorrent shim.
    ///
    /// The *arr stack has a username and a password and no way to set a
    /// header, so it logs in and rides a cookie. See `crate::session`.
    pub sessions: crate::session::Sessions,
    /// What the engines and nodes a category spreads over measured a moment
    /// ago (`spread`).
    pub spread: Arc<crate::spread::SpreadCache>,
    /// The Hoard chips, counted once for every connected page.
    pub chips: Arc<ChipFeed>,
    /// Tells the open pages that the interface settings changed.
    pub ui_settings: Arc<crate::uisettings::Changed>,
    /// What was saved and waits for a restart.
    pub restart_wait: Arc<crate::restartwait::RestartWait>,
}

/// The library-wide chips, counted by ONE loop and handed to every stream.
///
/// Each stream used to run its own count, and a count walks the whole library
/// (remote nodes included) under the store lock: N open tabs were N continuous
/// scans. Now there is one, it runs only while a page is looking at Hoard, and
/// the streams just listen.
pub struct ChipFeed {
    latest: tokio::sync::watch::Sender<Option<serde_json::Value>>,
    /// Unix seconds of the last time a page showed Hoard.
    seen: std::sync::atomic::AtomicI64,
    running: std::sync::atomic::AtomicBool,
}

impl Default for ChipFeed {
    fn default() -> Self {
        Self {
            latest: tokio::sync::watch::channel(None).0,
            seen: Default::default(),
            running: Default::default(),
        }
    }
}

/// A page that has not asked for Hoard in this long is not looking at it.
const CHIPS_IDLE_SECS: i64 = 60;

impl ChipFeed {
    pub fn listen(&self) -> tokio::sync::watch::Receiver<Option<serde_json::Value>> {
        self.latest.subscribe()
    }
}

/// A page is showing Hoard: start the shared count if it is not running.
pub(crate) fn chips_wanted(state: &AppState) {
    use std::sync::atomic::Ordering;
    state.chips.seen.store(now_secs(), Ordering::Relaxed);
    if state.chips.running.swap(true, Ordering::AcqRel) {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let mut wait = std::time::Duration::from_secs(1);
        loop {
            tokio::time::sleep(wait).await;
            let idle = now_secs() - state.chips.seen.load(Ordering::Relaxed);
            if idle > CHIPS_IDLE_SECS || state.chips.latest.receiver_count() == 0 {
                state.chips.running.store(false, Ordering::Release);
                // A page may have asked between the check and the store.
                let again = now_secs() - state.chips.seen.load(Ordering::Relaxed)
                    <= CHIPS_IDLE_SECS
                    && state.chips.latest.receiver_count() > 0;
                if again && !state.chips.running.swap(true, Ordering::AcqRel) {
                    continue;
                }
                return;
            }
            let started = std::time::Instant::now();
            let page = fleet_page(&state, "hoard", "limit=1&facets=1").await;
            // Never under a second, and at least ten times what it cost.
            wait = (started.elapsed() * 10).max(std::time::Duration::from_secs(1));
            let Some(facets) = page.get("facets").filter(|f| !f.is_null()) else {
                continue;
            };
            state.chips.latest.send_if_modified(|cur| {
                if cur.as_ref() == Some(facets) {
                    false
                } else {
                    *cur = Some(facets.clone());
                    true
                }
            });
        }
    });
}

impl AppState {
    /// Snapshot of the live configuration.
    ///
    /// The read lock is taken and released here, never held across an await: a
    /// handler that kept it would block every settings write for as long as it
    /// ran.
    pub fn cfg(&self) -> Arc<Config> {
        self.config.read().unwrap().clone()
    }

    /// The live configuration handle, for a worker that must not freeze its
    /// copy at boot.
    ///
    /// The announce policy was captured by value once per engine and an
    /// override edited in the UI never reached the runner -- nothing
    /// contradicted itself, the tab showed the new value while the announcer
    /// used the old. A drain holding a stale obligation would fail the same
    /// way, except the symptom is a deleted torrent.
    pub fn config_handle(&self) -> Arc<std::sync::RwLock<Arc<Config>>> {
        self.config.clone()
    }

    /// Replace the live configuration after the file has been edited.
    pub fn set_cfg(&self, config: Config) {
        // The daemon's own way out follows the file at once (`killswitch`).
        crate::killswitch::apply(&config);
        *self.config.write().unwrap() = Arc::new(config);
    }
}

/// The placeholder key shipped in the default config.
///
/// The placeholder key shipped in the default config.
///
/// Known to everyone who has read the repository, so it is a key in name only.
/// `ensure_api_key` replaces it at boot on any install that still carries it.
#[cfg(test)]
const DEFAULT_API_KEY: &str = "change-me-in-production";

/// Decide whether a request may proceed.
///
/// Two rules, and one deliberate departure from the Go middleware this was
/// ported from:
///
///  1. **An instance with no key authorises nobody.** The Go side had an
///     escape hatch -- placeholder key plus an admin password meant no key was
///     checked at all -- and the port inherited it while losing the first-boot
///     key generation that kept `api_key` from being empty. The two together
///     were a hole: `provided == expected` made *sending nothing* match
///     *having nothing*, so a fresh Docker install served its whole API, and
///     its whole configuration, to any caller who simply omitted the header.
///     Sending a wrong key was refused; sending none succeeded. Failing closed
///     here is what makes the absence of a key a refusal instead of a pass.
///  2. The key arrives in the X-Api-Key header, or as an `apikey` query
///     parameter when `[daemon] api_key_in_query` is on (off by default: an
///     address is logged by proxies and kept in browser history). A caller
///     that cannot set headers turns the option on.
///
/// The comparison is constant-time: the key is a bearer secret, and a plain
/// `==` returns as soon as two bytes differ, which leaks its prefix to anyone
/// willing to time enough requests.
pub fn authorised(state: &AppState, headers: &HeaderMap, query: &str) -> bool {
    // No key, no instance: a cookie cannot open what has no owner either.
    if state.cfg().daemon.api_key.is_empty() {
        return false;
    }
    if key_authorised(state, headers, query) {
        return true;
    }

    // A caller that logged in carries a cookie instead. This is the only path
    // the *arr stack has: its qBittorrent form holds a username and a password
    // and has nowhere to put a key.
    state.sessions.validate_any(sessions_of(headers))
}

/// Whether the request carries the API key, in the header or the query.
pub(crate) fn key_authorised(state: &AppState, headers: &HeaderMap, query: &str) -> bool {
    let cfg = state.cfg();
    let expected = cfg.daemon.api_key.as_str();

    if !crate::config::api_key_usable(expected) {
        if !expected.is_empty() {
            crate::config::warn_placeholder_key_refused();
        }
        return false;
    }

    let provided = headers
        .get("X-Api-Key")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .map(|v| v.to_string())
        .or_else(|| {
            // Off unless `[daemon] api_key_in_query`: an address is logged.
            if cfg.daemon.api_key_in_query {
                query_param(query, "apikey")
            } else {
                None
            }
        })
        .unwrap_or_default();

    !provided.is_empty() && constant_time_eq(provided.as_bytes(), expected.as_bytes())
}

/// How many `SID` cookies of one request are tried. A client that logs in
/// again may send stale ones next to the live one; this bounds what a request
/// full of them costs.
const MAX_SESSION_COOKIES: usize = 16;

/// The session ids this request carries, over all its `Cookie` headers.
fn sessions_of(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| crate::session::cookie_values(v, crate::session::COOKIE_NAME))
        .filter(|v| !v.is_empty())
        .take(MAX_SESSION_COOKIES)
}

/// Compare two secrets without returning early on the first difference.
///
/// The length is not itself secret -- the generated key has a fixed one -- so
/// an early return on a length mismatch is fine; what must not vary with the
/// input is the time taken to reject a key of the *right* length.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Pull one parameter out of a raw query string.
pub(crate) fn query_param(query: &str, name: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((key, value)) = pair.split_once('=') {
            if key == name {
                return Some(percent_decode(value));
            }
        }
    }
    None
}

/// One qBittorrent parameter, from the query string or the form body.
///
/// qBittorrent reads both, and clients pick either: cross-seed sends every
/// call as a POST form. A shim route that only looked at the query got an
/// empty `hash` from it, answered 404, and cross-seed saw a client with no
/// torrents at all. An empty value counts as absent, so `?hash=` on the URL
/// does not shadow the real one in the body.
pub(crate) fn shim_param(query: &str, body: &str, name: &str) -> Option<String> {
    query_param(query, name)
        .filter(|v| !v.is_empty())
        .or_else(|| query_param(body, name).filter(|v| !v.is_empty()))
}

/// 400 with a message, the shape every other refusal in this file uses.
fn bad_request(msg: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({"error": msg})),
    )
        .into_response()
}

pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.replace('+', " ").into_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    out.push(byte);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The refusal body is copied verbatim from the Go handler: clients match on it.
pub(crate) fn unauthorised() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({"error": "Invalid or missing API key"})),
    )
        .into_response()
}

macro_rules! guard {
    ($state:expr, $headers:expr, $query:expr) => {
        if !authorised(&$state, &$headers, &$query) {
            return unauthorised();
        }
    };
}
pub(crate) use guard;

// ---------------------------------------------------------------------------
// The fleet
// ---------------------------------------------------------------------------
//
// A node is another Hydra, addressed by URL and its own API key, both kept in
// the store rather than in default.toml. Declaring one used to mean editing a
// TOML over SSH, which is the single reason the agent model went unused.

/// Every node, each probed live.
///
/// Probed concurrently: six unreachable nodes must cost one timeout, not six.
/// The local instance is NOT in this list -- it is not something the operator
/// can add or remove, and folding it in would invite a "delete" that cannot work.
async fn get_nodes(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    // The lock is released before any await: holding it across the network
    // would serialise every other store reader behind the slowest node.
    let nodes = {
        let store = state.store.lock().unwrap();
        store.nodes().unwrap_or_default()
    };

    let probes = nodes.iter().map(|n| {
        let (url, key) = (n.url.clone(), n.api_key.clone());
        async move { crate::nodes::probe(&url, &key).await }
    });
    let healths = futures::future::join_all(probes).await;

    let out: Vec<serde_json::Value> = nodes
        .iter()
        .zip(healths)
        .map(|(n, h)| {
            serde_json::json!({
                "name": n.name,
                "url": n.url,
                "enabled": n.enabled,
                "added_at": n.added_at,
                "fingerprint": n.fingerprint,
                "health": h,
            })
        })
        .collect();
    Json(out).into_response()
}

/// Probe a node without saving it.
///
/// Separate from the add on purpose: the operator gets to see "key refused"
/// before committing a row, instead of adding an entry that shows up broken.
async fn post_node_test(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let url = v.get("url").and_then(|x| x.as_str()).unwrap_or_default();
    if url.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "url is required"})),
        )
            .into_response();
    }
    let key = v
        .get("api_key")
        .and_then(|x| x.as_str())
        .unwrap_or_default();
    // The same refusal as `post_node`: a probe that cannot be saved is not
    // worth sending, and a loopback address would make this route a window on
    // the host's own services.
    let host = url_host(url);
    if is_loopback_host(&host) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!(
                    "{host} is this machine's own loopback: use the address other machines use."
                )
            })),
        )
            .into_response();
    }
    let fingerprint =
        match node_pin_decision(url, v.get("fingerprint").and_then(|x| x.as_str()), "") {
            Ok(f) => f,
            Err(why) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": why})),
                )
                    .into_response()
            }
        };
    let pin = (!fingerprint.is_empty()).then_some(fingerprint.as_str());
    Json(crate::nodes::probe_pinned(url, key, pin).await).into_response()
}

/// Add or update a node.
///
/// The probe runs FIRST and a failure is a 400: a node that was never reachable
/// has nothing to offer the fleet, and storing it would only produce a row that
/// is permanently red with no way to tell a typo from an outage.
async fn post_node(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let name = v
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    let url = v
        .get("url")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .trim()
        .trim_end_matches('/')
        .to_string();
    let api_key = v
        .get("api_key")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    if name.is_empty() || url.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "name and url are required"})),
        )
            .into_response();
    }
    // A node URL is used for two different things: this process probes it, and
    // the operator's BROWSER is redirected to it by /node/<name>/open. A
    // loopback address satisfies the first and can never satisfy the second --
    // it would send the browser to its own machine. Reported from the bench,
    // where `http://127.0.0.1:8499` probed green and opened nothing.
    //
    // Refused rather than papered over: a second Hydra on this very host is
    // still reachable at the address other machines use, and that is the one
    // that works for both jobs.
    let host = url_host(&url);
    if is_loopback_host(&host) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!(
                    "{host} is this machine's own loopback: the browser could never reach the node there. Use the address other machines use."
                )
            })),
        )
            .into_response();
    }

    // A name is a path segment in /node/<name>/open, so it may not carry one.
    if name.contains('/') || name.contains("..") {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "name cannot contain / or .."})),
        )
            .into_response();
    }

    let known = state.store.lock().unwrap().node(&name).ok().flatten();
    let is_new = known.is_none();
    let kept = known.map(|n| n.fingerprint).unwrap_or_default();
    let fingerprint =
        match node_pin_decision(&url, v.get("fingerprint").and_then(|x| x.as_str()), &kept) {
            Ok(f) => f,
            Err(why) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": why})),
                )
                    .into_response()
            }
        };
    // A new name only: a node already declared is given its new certificate
    // through here, shared address or not.
    if is_new {
        if let Some(owner) = address_taken(&state, &url, &fingerprint) {
            return address_taken_refusal(&owner);
        }
    }
    let pin = (!fingerprint.is_empty()).then_some(fingerprint.as_str());
    let health = crate::nodes::probe_pinned(&url, &api_key, pin).await;
    if !health.online {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": health.error, "health": health})),
        )
            .into_response();
    }

    let node = crate::store::Node {
        name: name.clone(),
        url,
        api_key,
        enabled: true,
        added_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
        fingerprint,
    };
    {
        let store = state.store.lock().unwrap();
        if let Err(e) = store.put_node(&node) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": e.to_string()})),
            )
                .into_response();
        }
    }
    Json(serde_json::json!({"status": "ok", "name": name, "health": health})).into_response()
}

/// Remove a node, and say so only if one went.
///
/// The route this replaces, `delete_agent`, answered `{"status":"ok"}` without
/// touching anything: the row vanished from the table and came back on reload,
/// with nothing anywhere to explain it.
async fn delete_node(
    State(state): State<AppState>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let removed = {
        let store = state.store.lock().unwrap();
        store.delete_node(&name).unwrap_or(false)
    };
    if !removed {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "unknown node"})),
        )
            .into_response();
    }
    Json(serde_json::json!({"status": "ok"})).into_response()
}

/// What a node declaration says about the pinned certificate, as the
/// fingerprint to store. `given` is what the request carried, `kept` what the
/// node already has.
///
/// A fingerprint goes with an https:// address and nothing else; a node that
/// is pinned never goes back to http://, and one declared again over https://
/// without a fingerprint keeps the one it has. Replacing the fingerprint is
/// done by sending the new one, which needs the API key.
fn node_pin_decision(url: &str, given: Option<&str>, kept: &str) -> Result<String, String> {
    let https = crate::nodes::is_https(url);
    match given.map(str::trim).filter(|g| !g.is_empty()) {
        Some(g) => {
            let Some(fp) = crate::nodes::normalize_fingerprint(g) else {
                return Err("the fingerprint is the SHA-256 of the node's certificate: 64 hexadecimal digits".into());
            };
            if !https {
                return Err("a fingerprint goes with an https:// address".into());
            }
            Ok(fp)
        }
        None if kept.is_empty() => Ok(String::new()),
        None if https => Ok(kept.to_string()),
        None => Err("this node is enrolled over https with a pinned certificate: it is not moved back to http://. Remove it and declare it again to do that".into()),
    }
}

/// The host part of a URL, however it was written.
///
/// Read by the parser of the HTTP client, so that the host judged is the one
/// called: credentials before it, or a missing slash, are not part of it. Only
/// what that parser takes for no URL with a host (`nas:8199`) is cut by hand.
fn url_host(url: &str) -> String {
    if let Some(host) = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
    {
        return host.trim_matches(|c| c == '[' || c == ']').to_string();
    }
    let authority = url
        .split("//")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or_default();

    // A bracketed IPv6 literal keeps its colons: the brackets are what
    // separate the address from the port, not the last colon. Splitting on
    // colons instead returned "2001" for `[2001:db8::1]:8199` and "" for
    // `[::1]:8199` -- which made `is_loopback_host` answer false for the one
    // address the enrolment guard exists to refuse.
    if let Some(rest) = authority.strip_prefix('[') {
        return match rest.split_once(']') {
            Some((addr, _)) => addr.to_string(),
            None => rest.to_string(),
        };
    }
    match authority.rsplit_once(':') {
        Some((host, _port)) => host.to_string(),
        None => authority.to_string(),
    }
}

fn is_loopback_host(host: &str) -> bool {
    let h = host
        .trim_matches(|c| c == '[' || c == ']')
        .trim_end_matches('.');
    if h.eq_ignore_ascii_case("localhost") || h.starts_with("127.") {
        return true;
    }
    // Read as the HTTP client reads it (a URL host: decimal, hex or short
    // IPv4 forms are addresses too), then in canonical form: an IPv6 spelling
    // of an IPv4 address is that IPv4 address.
    let bracketed = if h.contains(':') {
        format!("[{h}]")
    } else {
        h.to_string()
    };
    let ip = match reqwest::Url::parse(&format!("http://{bracketed}/"))
        .ok()
        .and_then(|u| u.host().map(|h| h.to_owned()))
    {
        Some(url::Host::Ipv4(v4)) => std::net::IpAddr::V4(v4),
        Some(url::Host::Ipv6(v6)) => std::net::IpAddr::V6(v6),
        Some(url::Host::Domain(d)) => return d.eq_ignore_ascii_case("localhost"),
        None => return false,
    };
    let ip = ip.to_canonical();
    ip.is_loopback() || ip.is_unspecified()
}

/// Mint a one-time enrolment token and the command that spends it.
///
/// This is how a node joins, and the direction matters: the new machine
/// registers ITSELF. This Hydra never opens a session anywhere and never holds
/// a credential for another host, so compromising its API cannot become code
/// execution on the fleet. The operator pastes one line into the shell they
/// already have open.
///
/// The command points back at the address the CALLER used to reach here, taken
/// from the Host header: this process cannot otherwise know which of its
/// addresses a third machine can resolve, and a guess would produce a command
/// that installs a node and then fails to register it.
async fn post_node_enrol(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let (token, expires) = {
        let store = state.store.lock().unwrap();
        // Thirty minutes: long enough to paste into a shell and watch an
        // install, short enough that a token left in a scrollback is stale.
        match store.create_enrol_token(1800) {
            Ok(v) => v,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": e.to_string()})),
                )
                    .into_response()
            }
        }
    };
    // `[daemon] public_url`, when set, is the address a new machine is told to
    // come back on; empty, it is the one the caller used (its `Host` header).
    let configured = state
        .cfg()
        .daemon
        .public_url
        .trim()
        .trim_end_matches('/')
        .to_string();
    let base = if configured.is_empty() {
        let host = headers
            .get(axum::http::header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("this-hydra:8199");
        format!("http://{host}")
    } else if configured.starts_with("http://") || configured.starts_with("https://") {
        configured
    } else {
        format!("http://{configured}")
    };
    // The script travels over the same plain link as the command's address,
    // so the command carries its hash: a script altered on the way fails the
    // check and is never run.
    let sha: String = {
        use sha2::{Digest, Sha256};
        typhon_engine::torrent::hex_encode_bytes(&Sha256::digest(INSTALL_SCRIPT.as_bytes()))
    };
    // The release to install travels in the command too, beside that hash: the
    // version the script would otherwise read from /health is unauthenticated,
    // and an old release is a genuine archive with a valid checksum.
    Json(serde_json::json!({
        "token": token,
        "expires_at": expires,
        "command": format!(
            "curl -fsSL {base}/install.sh -o hydranos-enrol.sh && echo '{sha}  hydranos-enrol.sh' | sha256sum -c - && HYDRANOS_VERSION_PIN=v{HYDRANOS_VERSION} HYDRANOS_ENROL_TOKEN={token} sh hydranos-enrol.sh --register-to {base}"
        ),
    }))
    .into_response()
}

/// The declared node that already answers at the host and port of `url` with
/// another certificate than `fingerprint` (or with one, when it is empty).
///
/// A certificate is pinned to an address, so a second node there is a second
/// say on which one the first is called with. Nodes behind one proxy share its
/// address and its certificate, and are not concerned. Two registrations at
/// once are settled by the store: the node declared first keeps its pin.
fn address_taken(state: &AppState, url: &str, fingerprint: &str) -> Option<String> {
    let origin = crate::nodes::origin_of(url)?;
    let nodes = state.store.lock().unwrap().nodes().unwrap_or_default();
    nodes
        .into_iter()
        .find(|n| {
            n.fingerprint != fingerprint
                && crate::nodes::origin_of(&n.url).as_deref() == Some(origin.as_str())
        })
        .map(|n| n.name)
}

fn address_taken_refusal(owner: &str) -> Response {
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({"error": format!(
            "the node {owner} is already declared at this address with another certificate: remove it, or give it the new fingerprint, then run this again"
        )})),
    )
        .into_response()
}

/// A node registering itself, at the end of its own install.
///
/// Authenticated by the enrolment token ALONE, which is deliberate: the new
/// machine has no API key of this one, and giving it one would be handing out
/// exactly the credential this design exists to avoid moving around. The token
/// is single use and expiring, and spending it is one conditional UPDATE so two
/// machines racing on the same token cannot both win.
async fn post_node_register(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let token = v
        .get("token")
        .and_then(|x| x.as_str())
        .map(String::from)
        .or_else(|| {
            headers
                .get("X-Enrol-Token")
                .and_then(|h| h.to_str().ok())
                .map(String::from)
        })
        .unwrap_or_default();
    let name = v
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    let url = v
        .get("url")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .trim()
        .trim_end_matches('/')
        .to_string();
    let api_key = v
        .get("api_key")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();

    let bad = |m: &str| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": m})),
        )
            .into_response()
    };
    if token.is_empty() || name.is_empty() || url.is_empty() {
        return bad("token, name and url are required");
    }
    if name.contains('/') || name.contains("..") {
        return bad("name cannot contain / or ..");
    }
    if is_loopback_host(&url_host(&url)) {
        return bad("a node cannot register itself at a loopback address");
    }
    // An https:// node enrols with the fingerprint of its certificate: that is
    // what it is called with from then on. Without one, or with one that is no
    // fingerprint, nothing is stored and no token is spent: never a silent
    // fall back to a certificate anyone could have issued.
    let fingerprint = if crate::nodes::is_https(&url) {
        match v
            .get("fingerprint")
            .and_then(|x| x.as_str())
            .and_then(crate::nodes::normalize_fingerprint)
        {
            Some(f) => f,
            None => {
                return bad("an https:// node registers with the SHA-256 fingerprint of its certificate (64 hexadecimal digits), and none was given or it is malformed")
            }
        }
    } else if v
        .get("fingerprint")
        .and_then(|x| x.as_str())
        .is_some_and(|f| !f.trim().is_empty())
    {
        return bad("a fingerprint goes with an https:// address");
    } else {
        String::new()
    };

    // A name already taken is refused BEFORE the token is spent: 4.3 burned
    // it first, so a node whose hostname matched an existing one could never
    // enrol with that token, and the operator had to issue a new one to try
    // `--name`. The token still enrols one node at most -- spending it is
    // atomic -- and the name is checked again after, against a race.
    //
    // The name is only discussed with the holder of a live token: without one,
    // the answer is the same whatever the name, so the route does not list
    // which nodes exist.
    let (live, taken_before) = {
        let store = state.store.lock().unwrap();
        (
            store.enrol_token_is_live(&token).unwrap_or(false),
            store.node(&name).ok().flatten().is_some(),
        )
    };
    if !live {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "enrolment token unknown, already used, or expired"})),
        )
            .into_response();
    }
    // A node that would be refused at every use is not stored, and the token
    // that would have enrolled it is not spent: the operator fixes the address
    // and runs the same command again.
    if let Some(why) = crate::nodes::refusal_for(&url) {
        return bad(&why);
    }
    if taken_before {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": format!("a node named {name} already exists; the token is still valid, try --name")})),
        )
            .into_response();
    }
    if let Some(owner) = address_taken(&state, &url, &fingerprint) {
        return address_taken_refusal(&owner);
    }

    let spent = {
        let store = state.store.lock().unwrap();
        store.consume_enrol_token(&token).unwrap_or(false)
    };
    if !spent {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "enrolment token unknown, already used, or expired"})),
        )
            .into_response();
    }

    // An existing name is refused rather than overwritten: a token holder must
    // not be able to repoint a node the operator already trusts.
    let taken = {
        let store = state.store.lock().unwrap();
        store.node(&name).ok().flatten().is_some()
    };
    if taken {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": format!("a node named {name} already exists")})),
        )
            .into_response();
    }

    let node = crate::store::Node {
        name: name.clone(),
        url,
        api_key,
        enabled: true,
        added_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
        fingerprint: fingerprint.clone(),
    };
    {
        let store = state.store.lock().unwrap();
        if let Err(e) = store.put_node(&node) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": e.to_string()})),
            )
                .into_response();
        }
    }
    Json(serde_json::json!({"status": "ok", "name": name, "fingerprint": fingerprint}))
        .into_response()
}

/// The enrolment script, served so the command is one line.
/// The node enrolment script, served at /install.sh and pinned by the command
/// `post_node_enrol` hands out.
const INSTALL_SCRIPT: &str = include_str!("../../../install.sh");

async fn get_install_script() -> Response {
    (
        [(axum::http::header::CONTENT_TYPE, "text/x-shellscript")],
        INSTALL_SCRIPT,
    )
        .into_response()
}

/// Hand one torrent to a node.
///
/// Sends the metainfo, then tells the far side where to fetch the data from.
/// This node keeps its copy: a handoff is a seed, and dropping the source is a
/// separate decision the operator makes once the target reports complete.
async fn post_node_handoff(
    State(state): State<AppState>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let info_hash = v
        .get("info_hash")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_lowercase();
    let from = v
        .get("from")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    let category = v
        .get("category")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    // Which engine ON the target. Empty lets its category decide, which is what
    // an operator picking a node rather than an engine is asking for.
    let engine = v
        .get("engine")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();

    if info_hash.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "info_hash is required"})),
        )
            .into_response();
    }

    if find_torrent(&state, &info_hash)
        .is_some_and(|(id, _)| state.engines.get(&id).is_some_and(|e| e.swarm_network_i2p))
    {
        return bad_request("I2P node handoff is unsupported; keep this torrent on its I2P engine");
    }

    // With no `from`, hand the target `auto:<port>` and let IT fill in the
    // address: it is the only side that knows which of ours it can reach. The
    // port is the listening port of the engine that actually holds the torrent,
    // which is not necessarily the first engine on this node.
    let from = if from.is_empty() {
        let Some((engine_id, _)) = find_torrent(&state, &info_hash) else {
            return not_found();
        };
        let port = state
            .engines
            .engines()
            .iter()
            .find(|e| e.id == engine_id)
            .map(|e| e.listen_port)
            .unwrap_or(0);
        if port == 0 {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "this engine has no listening port; pass `from` explicitly"
                })),
            )
                .into_response();
        }
        format!("auto:{port}")
    } else if from.parse::<std::net::SocketAddr>().is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": format!("{from} is not a host:port")})),
        )
            .into_response();
    } else {
        from
    };

    let node = {
        let store = state.store.lock().unwrap();
        store.node(&name).ok().flatten()
    };
    let Some(node) = node else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "unknown node"})),
        )
            .into_response();
    };
    let blob = {
        let store = state.store.lock().unwrap();
        store.torrent_blob(&info_hash).ok().flatten()
    };
    let Some(blob) = blob else {
        return not_found();
    };
    // The node that receives it announces to what this one does now.
    let blob = current_torrent_file(&state, &info_hash.to_lowercase(), blob);

    // "keep" duplicates, "remove" moves. A move cannot delete now: the target
    // has the metainfo and none of the bytes yet. So it waits for the far side
    // to report complete, and only then drops the local copy.
    let then = v
        .get("then")
        .and_then(|x| x.as_str())
        .unwrap_or("keep")
        .to_string();
    if then != "keep" && then != "remove" {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "then must be \"keep\" or \"remove\""})),
        )
            .into_response();
    }
    // One wait per torrent: a second move of the same hash while the first is
    // pending would race it to the deletion.
    if then == "remove"
        && state
            .store
            .lock()
            .unwrap()
            .job_pending_for("handoff", &info_hash)
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "a move of this torrent to a node is already waiting; see Jobs"})),
        )
            .into_response();
    }
    let held = find_torrent(&state, &info_hash);
    let (tname, tsize) = held
        .as_ref()
        .map(|(_, t)| (t.meta.name.clone(), t.meta.total_size as i64))
        .unwrap_or_default();
    if let Some(why) = held
        .as_ref()
        .filter(|_| then == "remove")
        .and_then(|(_, t)| lost_by_moving(t))
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": why})),
        )
            .into_response();
    }
    let original = typhon_engine::torrent::metainfo::parse_torrent_bytes(&blob).ok();
    let carried = match (&held, &original) {
        (Some((engine, t)), Some(original)) => {
            crate::carried::Carried::here(&state, engine, &info_hash, t, original)
        }
        _ => Default::default(),
    };

    match crate::nodes::handoff(
        &node.url,
        &node.api_key,
        &info_hash,
        blob,
        &from,
        &category,
        &engine,
        &carried,
    )
    .await
    {
        Ok(mut v) => {
            if then == "remove" {
                // A job in the store, not a detached task: 4.3 waited in a
                // `tokio::spawn` that a restart forgot, invisible anywhere but
                // the log. The row survives a restart, shows on the Jobs tab
                // and is cancelled from there; `handoff_watcher` polls it.
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let params = serde_json::json!({
                    "name": tname,
                    "target": if engine.is_empty() { name.clone() } else { format!("{name}-{engine}") },
                    "node": name,
                    "engine": engine,
                    "deadline": now + crate::nodes::HANDOFF_WAIT_SECS,
                })
                .to_string();
                let job = state
                    .store
                    .lock()
                    .unwrap()
                    .create_waiting_job("handoff", &info_hash, &params, tsize);
                match job {
                    Ok(id) => {
                        if let Some(o) = v.as_object_mut() {
                            o.insert("job".into(), serde_json::Value::String(id));
                        }
                    }
                    Err(e) => {
                        // The node has it; only the wait could not be recorded.
                        // Nothing local is deleted, which is the safe side.
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": format!("the node took the torrent, but the wait could not be recorded ({e}); the local copy is kept"),
                            })),
                        )
                            .into_response();
                    }
                }
            }
            // A move sets it once the node has everything.
            if carried.seed_only && then == "keep" {
                if let Some(left) = v["left_behind"].as_array_mut() {
                    left.push("seed-only".into());
                }
            }
            if let Some(o) = v.as_object_mut() {
                o.insert("then".into(), serde_json::Value::String(then));
            }
            Json(v).into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({"error": e})),
        )
            .into_response(),
    }
}

/// The persistent half of a move to a node: poll every waiting `handoff` job.
///
/// Every 30 s, the cadence 4.3's detached task used. A restart resumes the
/// wait where it was: the deadline is stored in the job, not in this loop.
pub fn spawn_handoff_watcher(state: AppState) {
    tokio::spawn(async move {
        loop {
            handoff_watch_once(&state).await;
            if !crate::shutdown::sleep(std::time::Duration::from_secs(30)).await {
                return;
            }
        }
    });
}

/// One pass over the waiting handoffs. Returns how many dropped their local
/// copy.
///
/// Fails SAFE at every step: a node that does not answer, or answers without
/// the torrent, is asked again next pass; a node removed or a deadline passed
/// ends the job as failed with the local copy kept. A duplicate to clean up is
/// recoverable, a deletion is not -- and the deletion happens only after the
/// row was settled from `waiting`, so a cancel that landed meanwhile wins.
///
/// Each node's moves are looked at one after the other, the nodes side by
/// side: one that is slow to answer holds up its own moves only.
pub(crate) async fn handoff_watch_once(state: &AppState) -> usize {
    let jobs = state.store.lock().unwrap().waiting_jobs("handoff");
    let mut by_node: std::collections::BTreeMap<String, Vec<HandoffJob>> = Default::default();
    for job in jobs {
        let p: serde_json::Value = serde_json::from_str(&job.params).unwrap_or_default();
        let node = p
            .get("node")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string();
        by_node.entry(node).or_default().push((job, p));
    }
    let passes = by_node
        .into_iter()
        .map(|(node, jobs)| handoff_watch_node(state, node, jobs));
    futures::future::join_all(passes).await.into_iter().sum()
}

/// A waiting handoff and its params, parsed.
type HandoffJob = (crate::store::Job, serde_json::Value);

/// How long one pass goes on asking one node, before its other moves are left
/// to the next pass.
const HANDOFF_NODE_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

/// `handoff_watch_once` for the moves to one node.
async fn handoff_watch_node(
    state: &AppState,
    node_name: String,
    mut jobs: Vec<HandoffJob>,
) -> usize {
    let started = std::time::Instant::now();
    // Not always the same ones first: those a pass has no time for come up on
    // a later one.
    let first = rand::Rng::gen_range(&mut rand::thread_rng(), 0..jobs.len().max(1));
    jobs.rotate_left(first);
    let mut dropped = 0;
    for (job, p) in jobs {
        let engine = p
            .get("engine")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string();
        let deadline = p
            .get("deadline")
            .and_then(|x| x.as_i64())
            .unwrap_or(job.created_at + crate::nodes::HANDOFF_WAIT_SECS);
        let node = state.store.lock().unwrap().node(&node_name).ok().flatten();
        let Some(node) = node else {
            state.store.lock().unwrap().settle_waiting_job(
                &job.id,
                "failed",
                &format!(
                    "the node {node_name} was removed before it confirmed; the local copy is kept"
                ),
            );
            continue;
        };
        if started.elapsed() > HANDOFF_NODE_BUDGET {
            fail_if_past_deadline(state, &job, &node_name, deadline);
            continue;
        }
        // Its files are on their way to another folder: no engine may hold it to
        // check the node's proof against, and the store refuses to let go of
        // it. Asked again once that has ended.
        if local_move_pending(&state.store.lock().unwrap(), &job.info_hash) {
            fail_if_past_deadline(state, &job, &node_name, deadline);
            continue;
        }
        match crate::nodes::remote_progress(&node.url, &node.api_key, &job.info_hash, &engine).await
        {
            Ok(Some(progress)) if progress >= 1.0 => {
                // A report of 100 % is the node's word. The local copy goes
                // only once the node has PROVEN it reads the same bytes.
                // Pieces it could not prove on an earlier pass come first: a
                // fresh sample alone would miss them sooner or later, and the
                // only good copy would go.
                let owed: Vec<u32> = p
                    .get("unproven")
                    .and_then(|x| x.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|i| i.as_u64().and_then(|i| u32::try_from(i).ok()))
                    .collect();
                let mut proof = HandoffProof::Proven;
                if !owed.is_empty() {
                    proof = prove_remote_pieces(state, &node, &job.info_hash, &owed).await;
                }
                if matches!(proof, HandoffProof::Proven) {
                    proof = prove_remote_copy(state, &node, &job.info_hash).await;
                }
                match proof {
                    HandoffProof::Proven => {}
                    HandoffProof::Retry(why, unproven) => {
                        if unproven != owed {
                            remember_unproven(state, &job.id, &unproven);
                        }
                        tracing::warn!(hash = %job.info_hash, node = %node_name, why = %why, "handoff: the node reports a full copy but has not proven it; the local copy is kept, asked again next pass");
                        let _ = state
                            .store
                            .lock()
                            .unwrap()
                            .job_progress(&job.id, job.total_bytes);
                        fail_if_past_deadline(state, &job, &node_name, deadline);
                        continue;
                    }
                    HandoffProof::Refuted(why) => {
                        let settled = state.store.lock().unwrap().settle_waiting_job(
                            &job.id,
                            "failed",
                            &format!("{why}; the local copy is kept"),
                        );
                        if settled {
                            tracing::warn!(hash = %job.info_hash, node = %node_name, why = %why, "handoff: the node's proof failed; the local copy is kept");
                        }
                        continue;
                    }
                }
                // The one setting that could not go with it: the node had
                // everything to download.
                let seed_only =
                    find_torrent(state, &job.info_hash).is_some_and(|(_, t)| t.is_seed_only());
                if seed_only {
                    if let Err(why) = crate::carried::give_seed_only(
                        &node.url,
                        &node.api_key,
                        &engine,
                        &job.info_hash,
                    )
                    .await
                    {
                        tracing::warn!(hash = %job.info_hash, node = %node_name, why = %why, "handoff: the node did not take the seed-only setting; the local copy is kept, asked again next pass");
                        fail_if_past_deadline(state, &job, &node_name, deadline);
                        continue;
                    }
                }
                let settled = {
                    let store = state.store.lock().unwrap();
                    // One queued while the node was answering.
                    !local_move_pending(&store, &job.info_hash)
                        && store.settle_waiting_job(&job.id, "done", "")
                };
                if settled {
                    tracing::info!(hash = %job.info_hash, node = %node_name, "handoff complete, dropping the local copy");
                    crate::store::log_store(
                        "handoff: drop the local copy",
                        remove_torrent_everywhere(state, &job.info_hash, true),
                    );
                    let store = state.store.lock().unwrap();
                    crate::store::log_store(
                        "job_progress",
                        store.job_progress(&job.id, job.total_bytes),
                    );
                    dropped += 1;
                }
                continue;
            }
            Ok(Some(progress)) => {
                let _ = state
                    .store
                    .lock()
                    .unwrap()
                    .job_progress(&job.id, (progress * job.total_bytes as f64) as i64);
            }
            Ok(None) | Err(_) => {}
        }
        fail_if_past_deadline(state, &job, &node_name, deadline);
    }
    dropped
}

/// Whether a move or a graduation of this torrent's files on this node is
/// queued, running or being cancelled.
fn local_move_pending(store: &crate::store::Store, info_hash: &str) -> bool {
    let hash = info_hash.to_lowercase();
    store.job_pending_for("graduate", &hash) || store.job_pending_for("move_data", &hash)
}

/// Keep with a waiting handoff the pieces its node has yet to prove, so that a
/// restart asks for them too. The params are read again under the lock: a
/// rename of the node may have changed them during the pass.
fn remember_unproven(state: &AppState, job: &str, pieces: &[u32]) {
    let store = state.store.lock().unwrap();
    let Some(mut p) = store
        .job(job)
        .and_then(|j| serde_json::from_str::<serde_json::Value>(&j.params).ok())
        .filter(|p| p.is_object())
    else {
        return;
    };
    p["unproven"] = serde_json::json!(pieces);
    crate::store::log_store(
        "handoff: pieces to prove",
        store.set_job_params(job, &p.to_string()),
    );
}

/// A waiting handoff with no verdict this pass: past its deadline, it ends as
/// failed, the local copy kept.
fn fail_if_past_deadline(
    state: &AppState,
    job: &crate::store::Job,
    node_name: &str,
    deadline: i64,
) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if now >= deadline {
        let settled = state.store.lock().unwrap().settle_waiting_job(
            &job.id,
            "failed",
            "the node did not report and prove a full copy within 6 hours; the local copy is kept",
        );
        if settled {
            tracing::warn!(hash = %job.info_hash, node = %node_name, "handoff not confirmed in time; the local copy is kept");
        }
    }
}

/// What a node's proof of possession came to.
#[derive(Debug)]
enum HandoffProof {
    /// Every piece asked for matched the local copy.
    Proven,
    /// No verdict (unreachable, a node without the route, a piece it does
    /// not hold yet, a local read that failed): asked again next pass, these
    /// pieces first.
    Retry(String, Vec<u32>),
    /// A verdict against: a digest that does not match, or a local copy that
    /// cannot serve as the reference. The move ends.
    Refuted(String),
}

/// Ask the node to prove it holds the torrent: a few pieces at random (the
/// last one always), a fresh nonce, `SHA-256(nonce || piece)` from the node
/// compared with the same digest of the LOCAL copy, read from disk.
async fn prove_remote_copy(
    state: &AppState,
    node: &crate::store::Node,
    info_hash: &str,
) -> HandoffProof {
    let Some((_, local)) = find_torrent(state, info_hash) else {
        return HandoffProof::Refuted(
            "the local copy is no longer here to check the node's against".into(),
        );
    };
    if let Some(name) = lost_by_moving(&local) {
        return HandoffProof::Refuted(name);
    }
    // 100 % is of the files the node downloads: it may skip one that is wanted
    // here, which a sample of the pieces can miss.
    let theirs = match crate::nodes::skipped_files(&node.url, &node.api_key, info_hash).await {
        Ok(skipped) => skipped,
        Err(why) => return HandoffProof::Retry(why, Vec::new()),
    };
    let order = local.download_order();
    if let Some(i) = theirs.into_iter().find(|&i| {
        i < local.meta.files.len()
            && order.file_priority(i) != typhon_engine::torrent::piece_picker::PRIO_SKIP
    }) {
        return HandoffProof::Retry(
            format!(
                "the node does not download {}",
                file_folder_and_path(&local.meta, i).1
            ),
            Vec::new(),
        );
    }
    let wanted = local.wanted_pieces();
    let pieces: Vec<u32> = crate::nodes::pick_proof_pieces(
        wanted.len() as u32,
        local.meta.piece_length as u64,
        &mut rand::thread_rng(),
    )
    .into_iter()
    .map(|i| wanted[i as usize])
    .collect();
    if pieces.is_empty() {
        return HandoffProof::Refuted("the local copy has no pieces to check".into());
    }
    prove_remote_pieces(state, node, info_hash, &pieces).await
}

/// Why a move would lose data: a skipped file held here whole, which the node
/// is not going to download.
fn lost_by_moving(t: &typhon_engine::torrent::meta::TorrentState) -> Option<String> {
    let i = t.skipped_but_here()?;
    Some(format!(
        "{} is set not to be downloaded, but it is here: the node would not get it. Set it to be downloaded, or send a copy",
        file_folder_and_path(&t.meta, i).1
    ))
}

/// `prove_remote_copy` for the pieces named, at most a sample of them.
async fn prove_remote_pieces(
    state: &AppState,
    node: &crate::store::Node,
    info_hash: &str,
    pieces: &[u32],
) -> HandoffProof {
    let Some((_, local)) = find_torrent(state, info_hash) else {
        return HandoffProof::Refuted(
            "the local copy is no longer here to check the node's against".into(),
        );
    };
    let nonce: [u8; crate::nodes::PROOF_NONCE_MIN] = rand::random();
    let answer =
        match crate::nodes::prove_pieces(&node.url, &node.api_key, info_hash, pieces, &nonce).await
        {
            Ok(a) => a,
            Err(why) => return HandoffProof::Retry(why, pieces.to_vec()),
        };
    // Every piece is looked at, not only up to the first gap: all those not
    // proven are asked for again.
    let mut unproven = Vec::new();
    let mut first_why = None;
    for &i in pieces {
        let mut retry = |why: String| {
            unproven.push(i);
            first_why.get_or_insert(why);
        };
        let theirs = match answer.get(&i) {
            Some(Ok(d)) => d,
            Some(Err(why)) => {
                retry(format!("the node does not hold piece {i} ({why})"));
                continue;
            }
            None => {
                retry(format!("the node's proof left out piece {i}"));
                continue;
            }
        };
        let ours = match typhon_engine::disk::read_verified_piece(&local, i).await {
            Ok(data) => crate::nodes::proof_digest(&nonce, &data),
            Err(typhon_engine::disk::PieceRead::Unreadable(_)) => {
                retry(format!("piece {i} of the local copy could not be read"));
                continue;
            }
            Err(_) => {
                return HandoffProof::Refuted(format!(
                    "piece {i} of the local copy is missing or damaged, so the node's copy cannot be checked against it"
                ))
            }
        };
        if !theirs.eq_ignore_ascii_case(&ours) {
            return HandoffProof::Refuted(format!(
                "the node's proof for piece {i} does not match the local data"
            ));
        }
    }
    match first_why {
        Some(why) => HandoffProof::Retry(why, unproven),
        None => HandoffProof::Proven,
    }
}

/// Prove this node holds a torrent's data: `POST /api/torrents/:info_hash/proof`
/// with `{"nonce": "<hex>", "pieces": [i, ...]}`.
///
/// Each piece is read from DISK (read cache bypassed), checked against its
/// hash from the metainfo, and answered as `SHA-256(nonce || piece)`; one
/// missing or failing its hash is answered with an `error` and no digest. The
/// nonce is the asker's, fresh each time, so no answer can be reused.
async fn post_torrent_proof(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let bad = |why: &str| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": why })),
        )
            .into_response()
    };
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let nonce = v
        .get("nonce")
        .and_then(|x| x.as_str())
        .and_then(crate::nodes::unhex);
    let Some(nonce) = nonce.filter(|n| {
        (crate::nodes::PROOF_NONCE_MIN..=crate::nodes::PROOF_NONCE_MAX).contains(&n.len())
    }) else {
        return bad("nonce must be 16 to 64 bytes of hex");
    };
    let Some(list) = v.get("pieces").and_then(|x| x.as_array()) else {
        return bad("pieces must be a list of piece indices");
    };
    if list.is_empty() || list.len() > crate::nodes::PROOF_MAX_PIECES {
        return bad("pieces must name 1 to 16 pieces");
    }
    let mut pieces = Vec::with_capacity(list.len());
    for p in list {
        let Some(i) = p.as_u64().and_then(|x| u32::try_from(x).ok()) else {
            return bad("pieces must be a list of piece indices");
        };
        if !pieces.contains(&i) {
            pieces.push(i);
        }
    }
    let Some((_, t)) = find_torrent(&state, &info_hash) else {
        return not_found();
    };
    let n = t.meta.num_pieces();
    if pieces.iter().any(|&i| i >= n) {
        return bad("a piece index is past the end of the torrent");
    }
    let bytes: u64 = pieces.iter().map(|&i| t.meta.piece_size(i) as u64).sum();
    if bytes > crate::nodes::PROOF_MAX_BYTES {
        return bad("too many bytes asked for in one proof");
    }
    let mut rows = Vec::with_capacity(pieces.len());
    for i in pieces {
        // One piece at a time: memory holds one piece, never the whole ask.
        let row = match typhon_engine::disk::read_verified_piece(&t, i).await {
            Ok(data) => serde_json::json!({
                "index": i,
                "sha256": crate::nodes::proof_digest(&nonce, &data),
            }),
            Err(why) => serde_json::json!({
                "index": i,
                "error": match why {
                    typhon_engine::disk::PieceRead::Checked(_) => "mismatch",
                    typhon_engine::disk::PieceRead::Absent => "absent",
                    typhon_engine::disk::PieceRead::Unreadable(_) => "unreadable",
                },
            }),
        };
        rows.push(row);
    }
    Json(serde_json::json!({ "info_hash": info_hash.to_lowercase(), "pieces": rows }))
        .into_response()
}

/// The checks a node name passes, wherever it is set.
fn node_name_refusal(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("name is required");
    }
    // A name is a path segment in /node/<name>/open, so it may not carry one.
    if name.contains('/') || name.contains("..") {
        return Some("name cannot contain / or ..");
    }
    None
}

/// Edit a node: rename it, change its URL, or give it the key it now has.
///
/// Body: any of `{"name", "url", "api_key"}`. 4.3 had no edit: re-adding the
/// same name replaced URL and key, and a rename was a remove and an add that
/// orphaned anything waiting on the old name. A new URL or key is probed
/// FIRST, as on add: a node edited into unreachability is refused, not saved.
async fn patch_node(
    State(state): State<AppState>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let bad = |m: String| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": m})),
        )
            .into_response()
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) else {
        return bad("expected a JSON object".into());
    };
    let node = state.store.lock().unwrap().node(&name).ok().flatten();
    let Some(mut node) = node else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "unknown node"})),
        )
            .into_response();
    };
    let new_name = v
        .get("name")
        .and_then(|x| x.as_str())
        .map(|s| s.trim().to_string());
    let new_url = v
        .get("url")
        .and_then(|x| x.as_str())
        .map(|s| s.trim().trim_end_matches('/').to_string());
    let new_key = v.get("api_key").and_then(|x| x.as_str()).map(String::from);
    // A new certificate fingerprint replaces the pinned one: the way to move a
    // node to a new certificate, and it needs the API key.
    let new_fingerprint = v.get("fingerprint").and_then(|x| x.as_str());
    if new_name.is_none() && new_url.is_none() && new_key.is_none() && new_fingerprint.is_none() {
        return bad("nothing to change: send name, url, api_key and/or fingerprint".into());
    }
    if let Some(n) = &new_name {
        if let Some(why) = node_name_refusal(n) {
            return bad(why.into());
        }
    }
    let mut probed = None;
    if new_url.is_some() || new_key.is_some() || new_fingerprint.is_some() {
        let url = new_url.clone().unwrap_or_else(|| node.url.clone());
        if url.is_empty() {
            return bad("url cannot be empty".into());
        }
        // Only a NEW address is judged: the one already stored passed this
        // when it was declared, and a new key or certificate for it moves
        // nothing.
        let host = url_host(&url);
        if new_url.is_some() && is_loopback_host(&host) {
            return bad(format!(
                "{host} is this machine's own loopback: the browser could never reach the node there. Use the address other machines use."
            ));
        }
        let key = new_key.clone().unwrap_or_else(|| node.api_key.clone());
        let fingerprint = match node_pin_decision(&url, new_fingerprint, &node.fingerprint) {
            Ok(f) => f,
            Err(why) => return bad(why),
        };
        let pin = (!fingerprint.is_empty()).then_some(fingerprint.as_str());
        let health = crate::nodes::probe_pinned(&url, &key, pin).await;
        if !health.online {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": health.error, "health": health})),
            )
                .into_response();
        }
        node.url = url;
        node.api_key = key;
        node.fingerprint = fingerprint;
        probed = Some(health);
    }
    let store = state.store.lock().unwrap();
    if let Err(e) = store.put_node(&node) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response();
    }
    let mut final_name = name.clone();
    if let Some(n) = new_name.filter(|n| *n != name) {
        match store.rename_node(&name, &n) {
            Ok(true) => final_name = n,
            Ok(false) => {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({"error": format!("a node named {n} already exists")})),
                )
                    .into_response()
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": e.to_string()})),
                )
                    .into_response()
            }
        }
    }
    Json(serde_json::json!({"status": "ok", "name": final_name, "health": probed})).into_response()
}

/// Rotate a node's API key, from here.
///
/// The node mints the new key and only adopts it once we present it back (see
/// `nodes::rotate_key`): the old key works until that moment and is refused
/// after it. Stored here as soon as the node confirmed. Other clients of that
/// node holding its old key (its own browser tab, an *arr) must be given the
/// new one: the answer carries it once for that reason.
async fn post_node_rotate_key(
    State(state): State<AppState>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let node = state.store.lock().unwrap().node(&name).ok().flatten();
    let Some(mut node) = node else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "unknown node"})),
        )
            .into_response();
    };
    let new_key = match crate::nodes::rotate_key(&node.url, &node.api_key).await {
        Ok(k) => k,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({"error": e})),
            )
                .into_response()
        }
    };
    node.api_key = new_key.clone();
    if let Err(e) = state.store.lock().unwrap().put_node(&node) {
        // The node already switched: the key must not be lost with the error.
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("the node switched keys but this one could not store it ({e}); declare the node again with the key below"),
                "api_key": new_key,
            })),
        )
            .into_response();
    }
    let health = crate::nodes::probe(&node.url, &new_key).await;
    Json(serde_json::json!({"status": "ok", "name": name, "api_key": new_key, "health": health}))
        .into_response()
}

/// Node side of a rotation, step 1: mint a pending key.
///
/// Authenticated by the current key. The current key keeps working; nothing
/// is written yet. Answered with the pending key, valid for ten minutes.
async fn post_api_key_rotate(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    // The pending key becomes the control-plane key once confirmed: minting
    // one is changing the credentials, which a session cookie does not do.
    if !key_authorised(&state, &headers, &query) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "credentials are changed with the API key"})),
        )
            .into_response();
    }
    let key = crate::nodes::begin_local_rotation();
    Json(serde_json::json!({
        "pending_key": key,
        "expires_in": crate::nodes::PENDING_KEY_TTL.as_secs(),
        "confirm": "POST /api/auth/api-key/confirm with this key in X-Api-Key",
    }))
    .into_response()
}

/// Node side of a rotation, step 2: adopt the pending key.
///
/// Authenticated by the PENDING key alone -- presenting it proves the caller
/// received it. Written to `[daemon] api_key` and live at once; the old key is
/// refused from the next request. Logged-in browser sessions (cookies) are
/// closed with it: a browser signs in again with the account.
async fn post_api_key_confirm(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let presented = headers
        .get("X-Api-Key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let Some(key) = crate::nodes::take_pending_key(&presented) else {
        return unauthorised();
    };
    let quoted = crate::tomledit::quote_toml_key(&key);
    let ok = edit_config(&state, move |doc| {
        crate::tomledit::set_toml_value(doc, "daemon", "api_key", &quoted)
    });
    if !ok {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(
                serde_json::json!({"error": "the config could not be written; the old key stays"}),
            ),
        )
            .into_response();
    }
    // A cookie opened under the old key (and the password beside it) is as
    // suspect as the key: whoever rotated it wanted the old holders out.
    state.sessions.revoke_all();
    tracing::warn!("API key rotated: the previous key and every login session are closed");
    Json(serde_json::json!({"status": "ok"})).into_response()
}

/// Move a torrent between two engines OF A REMOTE node.
///
/// Relayed, not reimplemented: it is that node's own local move, which costs it
/// nothing either -- its two engines share its filesystem exactly as ours do.
/// Doing it from here would mean pulling the payload and pushing it back to the
/// machine it never left.
async fn post_node_move_engine(
    State(state): State<AppState>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let info_hash = v
        .get("info_hash")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_lowercase();
    let engine = v
        .get("engine")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    if info_hash.is_empty() || engine.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "info_hash and engine are required"})),
        )
            .into_response();
    }
    let node = {
        let store = state.store.lock().unwrap();
        store.node(&name).ok().flatten()
    };
    let Some(node) = node else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "unknown node"})),
        )
            .into_response();
    };
    let payload = serde_json::json!({ "engine": engine }).to_string();
    match crate::nodes::forward(
        &node.url,
        &node.api_key,
        reqwest::Method::POST,
        &format!("api/torrents/{info_hash}/engine"),
        payload.into_bytes(),
    )
    .await
    {
        Ok((status, body, _)) => {
            let v: serde_json::Value =
                serde_json::from_slice(&body).unwrap_or(serde_json::json!({"status": "ok"}));
            (
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::OK),
                Json(v),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({"error": e})),
        )
            .into_response(),
    }
}

/// Pull a torrent FROM a node into an engine of this one.
///
/// The mirror of the handoff, and the same mechanism: the metainfo travels over
/// HTTP, the data over BitTorrent. Only the direction of the dial changes -- we
/// add the torrent here and are told that the far side holds it, instead of the
/// other way round.
async fn post_node_fetch(
    State(state): State<AppState>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let info_hash = v
        .get("info_hash")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_lowercase();
    let engine = v
        .get("engine")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    let from_engine = v
        .get("from_engine")
        .and_then(|x| x.as_str())
        .unwrap_or("hoard")
        .to_string();
    let category = v
        .get("category")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();

    let bad = |m: String| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": m})),
        )
            .into_response()
    };
    if info_hash.is_empty() || engine.is_empty() {
        return bad("info_hash and engine are required".into());
    }
    if !state.engines.engines().iter().any(|e| e.id == engine) {
        return bad(format!("no engine named {engine} on this node"));
    }
    if state
        .engines
        .get(&engine)
        .is_some_and(|e| e.swarm_network_i2p)
    {
        return bad_request("I2P node fetch is unsupported");
    }
    if find_torrent(&state, &info_hash).is_some() {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "this node already has that torrent"})),
        )
            .into_response();
    }

    let node = {
        let store = state.store.lock().unwrap();
        store.node(&name).ok().flatten()
    };
    let Some(node) = node else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "unknown node"})),
        )
            .into_response();
    };

    let (blob, port) = match crate::nodes::fetch_metainfo(
        &node.url,
        &node.api_key,
        &info_hash,
        &from_engine,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({"error": e})),
            )
                .into_response()
        }
    };

    let original = match typhon_engine::torrent::metainfo::parse_torrent_bytes(&blob) {
        Ok(m) => m,
        Err(e) => return bad(e),
    };
    let carried = match crate::carried::Carried::of_node(
        &node.url,
        &node.api_key,
        &from_engine,
        &info_hash,
        &original,
    )
    .await
    {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({"error": e})),
            )
                .into_response()
        }
    };
    let after_add = carried.after_add();
    let tags = carried.tags.join(",");
    let every_file = crate::skipfiles::Choice::all(original.files.len());
    let (hash, tname) = match add_torrent_bytes_flagged(
        &state,
        &blob,
        &category,
        "",
        &tags,
        after_add,
        false,
        &engine,
        false,
        &every_file,
    ) {
        Ok(v) => v,
        Err(e) => return bad(e),
    };
    let mut left = Vec::new();
    if after_add {
        let caller = crate::selection::Caller::new(&state);
        let at = crate::carried::At::Here(&caller);
        left = match carried.give(&at, &engine, &hash).await {
            Ok(left) => left,
            Err(e) => return bad(e),
        };
    }
    if carried.seed_only {
        left.push("seed-only");
    }

    // Where to fetch it from. Unlike a push, no `auto:` is needed: the node's
    // own URL is its address, and the engine list gave us the port.
    let host = url_host(&node.url);
    let mut queued = 0usize;
    if let Some((_, torrent)) = find_torrent(&state, &hash) {
        if let Ok(addr) = format!("{host}:{port}").parse::<std::net::SocketAddr>() {
            typhon_engine::tracker::enqueue_explicit_dial(addr, torrent.clone());
            queued = 1;
        } else if let Ok(mut it) = format!("{host}:{port}").to_socket_addrs() {
            // A node declared by hostname still has to resolve to something.
            if let Some(addr) = it.next() {
                typhon_engine::tracker::enqueue_explicit_dial(addr, torrent.clone());
                queued = 1;
            }
        }
    }
    Json(serde_json::json!({
        "status": "ok", "info_hash": hash, "name": tname,
        "engine": engine, "from": format!("{host}:{port}"), "peer_queued": queued,
        "left_behind": left
    }))
    .into_response()
}

/// Open a node's own front, already authenticated.
///
/// A redirect to the node's ORIGIN, with its key in the URL FRAGMENT. Not a
/// path-prefixed proxy: the front asks for absolute paths (`/static/app.js`,
/// `/api/hoard/page`), which under a `/node/<name>/` prefix would be served by
/// this Hydra instead of the remote one.
///
/// The fragment is never sent to any server and never appears in a log or a
/// Referer. app.js consumes it on load, moves it into that origin's
/// localStorage and strips it -- which is the same place, and the same
/// exposure, as a key the operator had typed into the login box by hand.
async fn get_node_open(
    State(state): State<AppState>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let node = {
        let store = state.store.lock().unwrap();
        store.node(&name).ok().flatten()
    };
    let Some(node) = node else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "unknown node"})),
        )
            .into_response();
    };
    if let Some(why) = crate::nodes::refusal_for(&node.url) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": why})),
        )
            .into_response();
    }
    let target = format!("{}/#key={}", node.url.trim_end_matches('/'), node.api_key);
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(axum::http::header::LOCATION, target)],
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Announce identity overrides
// ---------------------------------------------------------------------------
//
// Three read endpoints that answer straight from the config. They are the first
// slice of the port on purpose: they exercise the whole path -- config parsing,
// auth, routing, serialisation -- while having no engine state behind them, so
// a difference against the Go binary can only come from this file.

/// Why each tracker is unhappy, and whether it still hands out our address.
///
/// Two questions the trackers tab could not answer before 4.6.0. "Failed" was
/// one number for the whole engine, so a node being rate limited by one tracker
/// looked exactly like a node announcing deleted torrents to another. And
/// nothing at all reported whether an announce actually put us in the peer list
/// -- the failure that cost three days of upload in September 2026 produced
/// successful announces, correct scrapes, and an address the tracker only ever
/// served to half the swarm.
/// Accept a tracker's faults, or stop accepting them.
///
/// Body: `{"host": "...", "muted": true}`. Persisted next to the ip modes, so
/// it survives a restart: an operator who has decided that archive.org is not
/// coming back should not have to decide it again every morning.
/// Declare how long a tracker requires a torrent to be seeded.
///
/// Body: `{"host": "...", "hours": 48}`, or `{"host": "...", "clear": true}` to
/// remove the declaration. Zero hours is a declaration (the tracker asks for
/// nothing, its torrents may be removed), so hours left out are refused rather
/// than read as zero.
async fn set_announce_min_seed(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    #[derive(serde::Deserialize)]
    struct Req {
        host: String,
        #[serde(default)]
        hours: Option<i64>,
        /// Remove the declaration entirely. NOT the same as zero.
        #[serde(default)]
        clear: bool,
    }
    let Ok(req) = serde_json::from_str::<Req>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid body"})),
        )
            .into_response();
    };
    let host = req.host.trim().to_string();
    if host.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "host is required"})),
        )
            .into_response();
    }
    let hours = match req.hours {
        Some(h) if h < 0 => return bad_request("hours cannot be negative"),
        Some(h) => h,
        None if req.clear => 0,
        None => return bad_request("hours is required, or clear: true to remove the declaration"),
    };
    // ⚠ "0" is STORED, not turned into a blank. Blank means "nothing declared"
    // and the drain treats that as protected; 0 means "this tracker asks for
    // nothing" and releases the torrent. Writing 0 as an empty value made the
    // second state unreachable -- the only way to ever authorise a deletion
    // silently did nothing. Clearing is its own flag.
    let value = if req.clear {
        String::new()
    } else {
        hours.to_string()
    };
    let persisted = set_host_entry(&state, "announce_min_seed_hours", &host, &value);
    Json(serde_json::json!({
        "host": host,
        "min_seed_hours": if req.clear { serde_json::Value::Null } else { hours.into() },
        "cleared": req.clear,
        "persisted": persisted,
    }))
    .into_response()
}

/// Hide one tracker, or a batch of them, from the Trackers tab.
///
/// Body: `{"host": "...", "hidden": true}` or `{"hosts": [...], "hidden": true}`.
/// The batch form exists because the problem it answers is a batch one: listing
/// trackers from the catalogue produced 91 rows here, and hiding 78 public
/// trackers one request at a time is not an interface, it is a chore.
///
/// A host carrying a passkey, a client identity or an IP mode is NEVER hidden
/// by the batch form. Those are settings the operator wrote on purpose, and
/// making them invisible by a bulk action is how a passkey goes missing without
/// anyone touching it.
async fn set_announce_hidden(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    #[derive(serde::Deserialize)]
    struct Req {
        #[serde(default)]
        host: String,
        #[serde(default)]
        hosts: Vec<String>,
        #[serde(default)]
        hidden: bool,
    }
    let Ok(req) = serde_json::from_str::<Req>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid body"})),
        )
            .into_response();
    };
    let mut wanted: Vec<String> = req.hosts.iter().map(|h| h.trim().to_string()).collect();
    if !req.host.trim().is_empty() {
        wanted.push(req.host.trim().to_string());
    }
    wanted.retain(|h| !h.is_empty());
    wanted.sort();
    wanted.dedup();
    if wanted.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "host is required"})),
        )
            .into_response();
    }

    let cfg = state.cfg();
    let value = if req.hidden { "1" } else { "" };
    let mut changed = Vec::new();
    let mut skipped = Vec::new();
    for host in wanted {
        // Only the batch form protects configured hosts: hiding a single row
        // the operator clicked on is exactly what they asked for.
        let configured =
            cfg.announce_passkeys.contains_key(&host) || cfg.announce_ip_modes.contains_key(&host);
        if req.hidden && configured && req.hosts.len() > 1 {
            skipped.push(host);
            continue;
        }
        if set_host_entry(&state, "announce_hidden", &host, value) {
            changed.push(host);
        }
    }
    Json(serde_json::json!({
        "hidden": req.hidden,
        "changed": changed.len(),
        "hosts": changed,
        // Named rather than counted: "3 skipped" invites the question this
        // answers.
        "skipped_configured": skipped,
    }))
    .into_response()
}

async fn set_announce_mute(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    #[derive(serde::Deserialize)]
    struct Req {
        host: String,
        #[serde(default)]
        muted: bool,
    }
    let Ok(req) = serde_json::from_str::<Req>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid body"})),
        )
            .into_response();
    };
    let host = req.host.trim().to_string();
    if host.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "host is required"})),
        )
            .into_response();
    }
    let value = if req.muted { "1" } else { "" };
    let persisted = set_host_entry(&state, "announce_muted", &host, value);
    Json(serde_json::json!({
        "host": host,
        "muted": req.muted,
        "persisted": persisted,
    }))
    .into_response()
}

/// What one tracker said over the last hour, per engine and class: the counts
/// `/api/announce/health` shows, plus the distinct messages behind them.
///
/// Asked for on a click, not polled: the Trackers tab reads the counts every
/// few seconds and has no use for the words until someone asks what they were.
async fn get_announce_errors(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let host = query_param(&query, "host").unwrap_or_default();
    let mut engines = Vec::new();
    // Every engine, not `hoard` and `race` by name: an `[[engine]]` block's
    // tracker errors were invisible here until 4.4.
    for engine in state.engines.engines() {
        let id = engine.id.as_str();
        let classes: Vec<serde_json::Value> = engine
            .announce_cache
            .error_samples(&host)
            .into_iter()
            .map(|(class, count, samples)| {
                let samples: Vec<serde_json::Value> = samples
                    .iter()
                    .map(|s| {
                        let name = typhon_engine::torrent::hex_decode(&s.info_hash)
                            .ok()
                            .and_then(|ih| engine.manager.get(&ih))
                            .map(|t| t.meta.name.clone())
                            .unwrap_or_default();
                        serde_json::json!({
                            "message": s.message,
                            "count": s.count,
                            "ago_mins": s.ago_mins,
                            "event": s.event,
                            "info_hash": s.info_hash,
                            "name": name,
                            // The torrent list files errors under its own
                            // classes; this is the one that finds this message.
                            "list_class": crate::errclass::classify(&s.message),
                        })
                    })
                    .collect();
                serde_json::json!({"class": class, "count": count, "samples": samples})
            })
            .collect();
        if !classes.is_empty() {
            engines.push(serde_json::json!({"engine": id, "classes": classes}));
        }
    }
    Json(serde_json::json!({"host": host, "engines": engines})).into_response()
}

async fn get_announce_health(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let mut out = serde_json::Map::new();
    // Counted in DISTINCT TRACKERS, never in errors: "2" has to mean two
    // trackers to look at, not 1321 timeouts from one of them -- and not one
    // tracker counted once per engine that announces to it.
    let mut red: std::collections::BTreeSet<String> = Default::default();
    let mut amber: std::collections::BTreeSet<String> = Default::default();
    // Every engine, keyed by its id. 4.3 read `hoard` and `race` by name, so
    // an `[[engine]]` block's trackers never reached the tab or its badge.
    for engine in state.engines.engines() {
        let id = engine.id.as_str();
        let cache = &engine.announce_cache;
        let errs = cache.error_breakdown();
        let vers = cache.verifications();
        let mut hosts: std::collections::BTreeMap<String, serde_json::Value> =
            std::collections::BTreeMap::new();
        let mut names: std::collections::BTreeSet<String> = errs.keys().cloned().collect();
        names.extend(vers.keys().cloned());
        for h in names {
            let mut o = serde_json::Map::new();
            if let Some(v) = errs.get(&h) {
                o.insert(
                    "errors".into(),
                    serde_json::json!(v
                        .iter()
                        .map(|(class, n)| serde_json::json!({"class": class, "count": n}))
                        .collect::<Vec<_>>()),
                );
            }
            // Severity, so the interface does not have to re-derive it and two
            // readers cannot disagree about what "a problem" means.
            //
            // red   : acts on it today. A passkey the tracker rejects, or a
            //         self-check saying we are in one family's peer list only.
            // amber : reachability or throttling. Often our own doing --
            //         `announce_rate_limit = 0.0` is what earns the 429s.
            // muted : seen and accepted, kept out of every count.
            // Torrents the tracker deleted are NOT a fault: nothing to fix.
            let muted = cfg.announce_muted.contains_key(&h);
            // Hidden goes FURTHER than muted, on purpose. Muted keeps the row
            // and only drops it from the counts; hidden takes the tracker out
            // of the tab altogether, badge included. 91 rows on this node, most
            // of them a public tracker holding one torrent: a list nobody can
            // read is not safer than a short one.
            let hidden = cfg.announce_hidden.contains_key(&h);
            let classes: Vec<&str> = errs
                .get(&h)
                .map(|v| v.iter().map(|(c, _)| c.as_str()).collect())
                .unwrap_or_default();
            let verdict = vers.get(&h).map(|v| v.verdict()).unwrap_or("");
            let severity = tracker_severity(hidden, muted, &classes, verdict);
            o.insert("severity".into(), serde_json::json!(severity));
            o.insert("muted".into(), serde_json::json!(muted));
            o.insert("hidden".into(), serde_json::json!(hidden));
            if let Some(v) = vers.get(&h) {
                o.insert(
                    "verify".into(),
                    serde_json::json!({
                        "verdict": v.verdict(),
                        "v4": v.v4,
                        "v6": v.v6,
                        "conclusive": v.conclusive,
                        "swarm": v.swarm,
                        "age_secs": v.at.elapsed().as_secs(),
                    }),
                );
            }
            hosts.insert(h, serde_json::Value::Object(o));
        }
        let (ok, failed) = cache.outcomes();
        for (h, v) in &hosts {
            match v.get("severity").and_then(|x| x.as_str()) {
                Some("red") => {
                    red.insert(h.clone());
                }
                Some("amber") => {
                    amber.insert(h.clone());
                }
                _ => {}
            }
        }
        // The scheduler's own view: how many announces it may send to each
        // tracker, how many are out, how many wait, and how fast the tracker
        // answers against its best. The per-tracker limit is what a saturated
        // tracker is held to; this is where to see it.
        let schedule = {
            use std::sync::atomic::Ordering::Relaxed;
            let a = &engine.admission;
            let trackers: Vec<serde_json::Value> = a
                .trackers
                .lock()
                .map(|v| {
                    v.iter().map(|t| serde_json::json!({
                    "host": t.host, "limit": t.limit, "in_flight": t.in_flight,
                    "waiting": t.waiting, "latency_ms": t.latency_ms, "best_ms": t.best_ms,
                })).collect()
                })
                .unwrap_or_default();
            serde_json::json!({
                "needed_per_s": a.needed_milli.load(Relaxed) as f64 / 1000.0,
                "late": a.late.load(Relaxed),
                "lag_p50_s": a.lag_p50_s.load(Relaxed),
                "lag_p90_s": a.lag_p90_s.load(Relaxed),
                "limit": a.concurrency.load(Relaxed),
                "in_flight": a.in_flight.load(Relaxed),
                "latency_ms": a.latency_ms.load(Relaxed),
                "throttled_pct": a.throttled_permille.load(Relaxed) as f64 / 10.0,
                "trackers": trackers,
            })
        };
        out.insert(
            id.to_string(),
            serde_json::json!({
                "announces_ok": ok,
                "announces_failed": failed,
                "hosts": hosts,
                "schedule": schedule,
            }),
        );
    }
    // A tracker red on one engine and amber on another is one red tracker.
    let amber = amber.difference(&red).count();
    out.insert(
        "badges".into(),
        serde_json::json!({"trackers_red": red.len(), "trackers_amber": amber}),
    );
    Json(serde_json::Value::Object(out)).into_response()
}

/// How much a tracker's last hour needs the operator, one rule for the
/// Trackers tab, its badge and the anomaly report.
///
/// red   : acts on it today. A passkey the tracker rejects, or a self-check
///         saying we are in one family's peer list only.
/// amber : reachability or throttling. Often our own doing --
///         `announce_rate_limit = 0.0` is what earns the 429s.
/// muted / hidden : seen and accepted, kept out of every count.
/// Torrents the tracker deleted are NOT a fault: nothing to fix.
///
/// A self-check that finds us in neither family ("absent") is no fault
/// either: a tracker usually leaves the announcing peer out of its own
/// answer (`announce::cache::Verify`), and in a swarm of one there is nobody
/// else to list. Only the asymmetry -- one family seen, the other not -- says
/// the tracker dropped an address.
pub(crate) fn tracker_severity(
    hidden: bool,
    muted: bool,
    classes: &[&str],
    verdict: &str,
) -> &'static str {
    if hidden {
        "hidden"
    } else if muted {
        "muted"
    } else if classes.contains(&"invalid_passkey") || matches!(verdict, "v4_missing" | "v6_missing")
    {
        "red"
    } else if classes
        .iter()
        .any(|c| matches!(*c, "rate_limited" | "timeout" | "dns" | "connect"))
    {
        "amber"
    } else {
        "none"
    }
}

#[cfg(test)]
mod tracker_severity_tests {
    use super::tracker_severity;

    /// Not listing us is what a tracker does: no error and an "absent"
    /// self-check is a quiet row, not one that asks for action.
    #[test]
    fn a_tracker_that_does_not_list_us_needs_no_action() {
        assert_eq!(tracker_severity(false, false, &[], "absent"), "none");
        assert_eq!(
            tracker_severity(false, false, &["rate_limited"], "absent"),
            "amber"
        );
    }

    /// What still asks for action today.
    #[test]
    fn a_dropped_family_or_a_refused_passkey_is_red() {
        assert_eq!(tracker_severity(false, false, &[], "v4_missing"), "red");
        assert_eq!(tracker_severity(false, false, &[], "v6_missing"), "red");
        assert_eq!(
            tracker_severity(false, false, &["invalid_passkey"], "ok"),
            "red"
        );
        assert_eq!(tracker_severity(false, false, &[], "ok"), "none");
        assert_eq!(
            tracker_severity(false, true, &["invalid_passkey"], "absent"),
            "muted"
        );
        assert_eq!(tracker_severity(true, false, &[], "v4_missing"), "hidden");
    }
}

async fn get_ip_modes(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    Json(&cfg.announce_ip_modes).into_response()
}

// ---------------------------------------------------------------------------
// Small config-backed reads
// ---------------------------------------------------------------------------

async fn get_passkeys(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    Json(masked_passkeys(&cfg.announce_passkeys)).into_response()
}

/// Defaults the UI pre-fills the "add torrent" form with.
///
/// `skip_recheck` is a constant false on the Go side, not a setting: it is the
/// safe default for a human-driven add, and callers that want it pass it
/// explicitly. Reproduced as a constant rather than invented as an option.
async fn get_add_defaults(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    Json(serde_json::json!({
        "create_subfolder": cfg.daemon.create_torrent_folder,
        "skip_recheck": false,
    }))
    .into_response()
}

async fn get_vpn_speedtest_latest(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    // The newest test with the switch on top: no test yet = the switch alone.
    let mut out = state
        .bench
        .as_ref()
        .and_then(|b| {
            b.lock()
                .unwrap_or_else(|e| e.into_inner())
                .latest_speedtest()
        })
        .and_then(|m| serde_json::to_value(m).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    out["enabled"] = cfg.vpn_speedtest.enabled.into();
    Json(out).into_response()
}

async fn get_vpn_speedtest_history(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let hours = query_param(&query, "hours")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(168.0)
        .max(0.0);
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
        - hours * 3600.0;
    let rows = state
        .bench
        .as_ref()
        .and_then(|b| {
            b.lock()
                .unwrap_or_else(|e| e.into_inner())
                .speedtests_since(since)
                .ok()
        })
        .unwrap_or_default();
    Json(rows).into_response()
}

/// Is a newer Hydra published?
///
/// The Go handler asks GitHub for the repository's TAGS, deliberately: the
/// releases/latest endpoint 404s until someone publishes an actual Release,
/// which would make the check answer "no update" forever. The result is cached
/// for six hours, so a UI that polls does not spend the caller's rate limit.
async fn get_update_check(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();

    if cfg.daemon.update_check_disabled {
        return Json(serde_json::json!({"enabled": false})).into_response();
    }

    let (latest, url) = latest_release(&state).await;
    let available = !latest.is_empty() && version_less(HYDRANOS_VERSION, &latest);

    Json(serde_json::json!({
        "enabled": true,
        "current": HYDRANOS_VERSION,
        "latest": latest,
        "update_available": available,
        "url": url,
    }))
    .into_response()
}

const UPDATE_CHECK_TTL: std::time::Duration = std::time::Duration::from_secs(6 * 3600);

/// The release list's body, through the daemon's own way out
/// (`typhon_engine::egress`): GitHub would otherwise see the home address of
/// a node whose every engine is in a tunnel, every six hours.
pub(crate) async fn fetch_release_tags(url: &str) -> Result<String, String> {
    let r = typhon_engine::egress::client()?
        .get(url)
        .timeout(std::time::Duration::from_secs(5))
        .header("User-Agent", typhon_engine::config::user_agent())
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if r.status().as_u16() != 200 {
        return Err(format!("HTTP {}", r.status().as_u16()));
    }
    // A hundred tags are a few tens of kilobytes.
    let body = typhon_engine::tracker::http::read_capped(r, 1 << 20).await?;
    String::from_utf8(body).map_err(|e| e.to_string())
}

async fn latest_release(state: &AppState) -> (String, String) {
    {
        let cached = state.update_check.lock().await;
        if let Some((at, latest, url)) = cached.as_ref() {
            if at.elapsed() < UPDATE_CHECK_TTL {
                return (latest.clone(), url.clone());
            }
        }
    }

    // Any failure -- no network, rate limit, malformed answer, a kill switch
    // with no way out -- keeps whatever was cached and reports no update. An
    // update check must never be the reason the endpoint fails.
    let tags: Vec<serde_json::Value> = match fetch_release_tags(
        "https://api.github.com/repos/Kheopsian/Hydranos/tags?per_page=100",
    )
    .await
    {
        Ok(body) => match serde_json::from_str(&body) {
            Ok(v) => v,
            Err(_) => return (String::new(), String::new()),
        },
        Err(_) => return (String::new(), String::new()),
    };

    let mut best = String::new();
    for tag in &tags {
        let name = tag.get("name").and_then(|n| n.as_str()).unwrap_or("");
        if !is_semver_tag(name) {
            continue;
        }
        if best.is_empty() || version_less(&best, name) {
            best = name.to_string();
        }
    }

    let url = if best.is_empty() {
        String::new()
    } else {
        format!("https://github.com/Kheopsian/Hydranos/releases/tag/{best}")
    };

    let mut cached = state.update_check.lock().await;
    *cached = Some((std::time::Instant::now(), best.clone(), url.clone()));
    (best, url)
}

fn is_semver_tag(name: &str) -> bool {
    let body = name.strip_prefix('v').unwrap_or(name);
    let parts: Vec<&str> = body.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// Compare two versions numerically, ignoring a leading "v" and any suffix but
/// a release candidate's: "5.0.0-rc.1" comes before "5.0.0".
///
/// String comparison is what makes this subtly wrong: "3.9.0" sorts after
/// "3.180.0" lexically, so a naive check would announce a downgrade as an
/// update. Hydra's own version carries a "-typhon" suffix, which is dropped
/// before comparing.
fn version_less(a: &str, b: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        let v = v.strip_prefix('v').unwrap_or(v);
        let v = v.split('-').next().unwrap_or(v);
        v.split('.')
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect()
    }
    let (x, y) = (parts(a), parts(b));
    for i in 0..x.len().max(y.len()) {
        let (l, r) = (*x.get(i).unwrap_or(&0), *y.get(i).unwrap_or(&0));
        if l != r {
            return l < r;
        }
    }
    let is_candidate = |v: &str| v.split_once('-').is_some_and(|(_, s)| s.starts_with("rc."));
    is_candidate(a) && !is_candidate(b)
}

/// The whole configuration file, as generic JSON.
///
/// Deliberately a re-read and a generic parse, not a serialisation of the typed
/// Config: the settings screen shows and edits keys this binary does not model,
/// and going through the struct would drop them.
async fn get_settings(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let text = match std::fs::read_to_string(&state.config_path) {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": e.to_string()})),
            )
                .into_response()
        }
    };
    let parsed: toml::Value = match toml::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": e.to_string()})),
            )
                .into_response()
        }
    };
    let mut out = toml_to_json(&parsed);
    mask_secrets(&mut out);
    Json(out).into_response()
}

/// Convert a parsed TOML tree to JSON the way the Go side does.
///
/// The one that matters is Float: Go's TOML reader hands encoding/json a
/// float64, which prints 0 rather than 0.0 when the value is integral. A
/// straight Float -> JSON number would print 0.0 and change the bytes every
/// client sees, so integral floats are emitted as integers here.
fn toml_to_json(value: &toml::Value) -> serde_json::Value {
    match value {
        toml::Value::String(s) => serde_json::Value::String(s.clone()),
        toml::Value::Integer(i) => serde_json::Value::from(*i),
        toml::Value::Float(f) => {
            if f.fract() == 0.0 && f.is_finite() && f.abs() < 9.0e15 {
                serde_json::Value::from(*f as i64)
            } else {
                serde_json::Value::from(*f)
            }
        }
        toml::Value::Boolean(b) => serde_json::Value::Bool(*b),
        toml::Value::Datetime(d) => serde_json::Value::String(d.to_string()),
        toml::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(toml_to_json).collect())
        }
        toml::Value::Table(table) => {
            // toml::Table is ordered, and encoding/json sorts map keys, so both
            // sides emit the same order.
            let mut map = serde_json::Map::new();
            for (k, v) in table {
                map.insert(k.clone(), toml_to_json(v));
            }
            serde_json::Value::Object(map)
        }
    }
}

/// Which engines the startup gate is still holding.
///
/// Read from the engines themselves rather than from a flag the front kept in
/// its own copy of the world -- which is the whole point of the merge.
async fn get_startup_pause(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let held = state.engines.held_startup_scopes();
    Json(serde_json::json!({"held": held, "holding": !held.is_empty()})).into_response()
}

// ---------------------------------------------------------------------------
// Store-backed reads
// ---------------------------------------------------------------------------

/// One category, in the shape 3.x publishes it.
///
/// Field order is the Go struct's declaration order, because encoding/json
/// writes a struct in that order -- and it matters even when the JSON is
/// otherwise equal: the bench caught this as "same JSON, same 1595 bytes,
/// different bytes", which is exactly the class of difference a structural
/// comparison alone would have waved through.
#[derive(serde::Serialize, serde::Deserialize, Default, Clone)]
struct Category {
    // Every field defaults. `name` in particular is NOT in the stored document
    // -- it is the map key -- so without a default serde rejects every entry
    // and the endpoint answers an empty list while looking perfectly healthy.
    #[serde(default)]
    name: String,
    #[serde(default)]
    save_path: String,
    #[serde(default)]
    mode: String,
    /// Where a torrent filed here goes when it has to leave the race disk but
    /// still owes its tracker seeding time.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    graduate_to: String,
    /// TRANSIT: a torrent that lands here is deleted once its tracker's seed
    /// obligation is paid.
    ///
    /// A property of the DESTINATION, not a choice made by the source: some
    /// categories are a waiting room where a torrent finishes owing its time,
    /// others are a library it should never leave. Nothing else can tell the
    /// two apart -- both are hoard categories something graduates into.
    ///
    /// ⚠ Defaults to FALSE, and that direction is deliberate. A wrong `true`
    /// erases a library; a wrong `false` lets a waiting room grow, which costs
    /// disk on the pool and gets noticed. The race disk drains either way,
    /// because draining it is the MOVE, not the later deletion.
    #[serde(default, skip_serializing_if = "is_false")]
    transit: bool,
    /// ⚠ The four fields below are 3.x multi-agent routing, and NOTHING reads
    /// them: `placement()` routes on `mode` alone, and the spread that replaces
    /// them reads `targets`, `spread` and `reserve_bytes`. They are kept so a stored
    /// document round-trips unchanged, and they are no longer offered in the
    /// interface, which for all of 4.x let an operator set a strategy, a
    /// reserve and per-agent paths that changed nothing. A torrent reaches a
    /// given engine by `engine=` at add, or Move to engine afterwards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agents: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    placement: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    strategy: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    min_free_bytes: i64,
    /// Where a new torrent of this category may go: `"vpn1"` is a local
    /// engine, `"nas:vpn1"` the engine `vpn1` of the node `nas`. Empty means
    /// every local engine whose role is this category's mode. See `spread`.
    ///
    /// NEW keys, not the four 3.x ones above: a real `categories.json` still
    /// holds those, and reading them again would switch an old configuration
    /// on for people who never asked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    targets: Vec<String>,
    /// `count`, `bytes`, `fill` or `free_space`; absent means `bytes`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    spread: String,
    /// A target with less free space than this at the category's folder is
    /// never picked. 0 = no reserve.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    reserve_bytes: u64,
    /// Every torrent ADDED into this category is born seed-only (see
    /// `TorrentManager::set_seed_only`): it serves what it verifiably holds
    /// and never downloads. Torrents already in the category are not touched.
    #[serde(default, skip_serializing_if = "is_false")]
    seed_only: bool,
    /// Files a torrent ADDED into this category does not download, by name
    /// (`*sample*`, `*.nfo`): see `skipfiles`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skip_files: Vec<String>,
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

fn is_zero_i64(n: &i64) -> bool {
    *n == 0
}

/// Categories, sorted by name.
///
/// The store row wins and the JSON file is only a fallback -- that is the order
/// 3.x uses, and reversing it would make an upgraded install serve a stale copy
/// of a list the user has since edited.
async fn get_categories(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();

    let raw = {
        let store = state.store.lock().unwrap();
        store.meta_doc("categories")
    }
    .filter(|doc| !doc.is_empty())
    .or_else(|| {
        let path = std::path::Path::new(&cfg.daemon.data_dir).join("categories.json");
        std::fs::read_to_string(path).ok()
    });

    // On disk it is a map keyed by name; the API publishes a list with the name
    // folded in, in alphabetical order -- sorted again below, because the
    // BTreeMap's order is BYTE order, which puts every capitalised name
    // ("Comics", "Music") before every lowercase one ("animes").
    // A document that will not parse yields an empty list, as in 3.x, but it is
    // logged: silently serving [] for a list the user has configured is the
    // kind of failure nobody notices until a category stops being applied.
    let map: std::collections::BTreeMap<String, Category> = match raw {
        Some(doc) => match serde_json::from_str(&doc) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(error = %e, "categories document did not parse");
                Default::default()
            }
        },
        None => Default::default(),
    };
    let out: Vec<Category> = map
        .into_iter()
        .map(|(name, mut cat)| {
            cat.name = name;
            cat
        })
        .collect();
    let mut out = out;
    // Ties on case ("Films" and "films") keep byte order, so the list is stable.
    out.sort_by_cached_key(|c| (c.name.to_lowercase(), c.name.clone()));
    Json(out).into_response()
}

/// The configured categories, by name.
///
/// Same two sources the listing route reads, in the same order: the store's
/// document first, the file beside it as a fallback.
/// The names of the categories that exist.
pub(crate) fn category_names(state: &AppState) -> Vec<String> {
    categories_map(state).into_keys().collect()
}

/// Every folder a category names: where its files go, and where they graduate to.
#[cfg(test)]
pub(crate) fn category_save_paths(state: &AppState) -> Vec<String> {
    categories_map(state)
        .into_values()
        .flat_map(|c| [c.save_path, c.graduate_to])
        .filter(|p| !p.is_empty())
        .collect()
}

fn categories_map(state: &AppState) -> std::collections::BTreeMap<String, Category> {
    let cfg = state.cfg();
    let raw = {
        let store = state.store.lock().unwrap();
        store.meta_doc("categories")
    }
    .filter(|doc| !doc.is_empty())
    .or_else(|| {
        let path = std::path::Path::new(&cfg.daemon.data_dir).join("categories.json");
        std::fs::read_to_string(path).ok()
    });
    raw.and_then(|doc| serde_json::from_str(&doc).ok())
        .unwrap_or_default()
}

/// What a category asks of an add: its mode, targets, strategy, reserve and
/// folder. `None` for a category that does not exist.
pub(crate) fn category_rule(state: &AppState, category: &str) -> Option<crate::spread::Rule> {
    let cat = categories_map(state).remove(category)?;
    let strategy = if cat.spread.trim().is_empty() {
        crate::spread::Strategy::default()
    } else {
        crate::spread::Strategy::parse(&cat.spread).unwrap_or_else(|| {
            tracing::warn!(category, spread = %cat.spread, "spread: unknown strategy, using bytes");
            crate::spread::Strategy::default()
        })
    };
    Some(crate::spread::Rule {
        hoard: cat.mode.trim().eq_ignore_ascii_case("hoard"),
        targets: cat.targets,
        strategy,
        spread_set: !cat.spread.trim().is_empty(),
        reserve: cat.reserve_bytes,
        save_path: cat.save_path,
    })
}

/// Which engine a category belongs to, and where it puts its files.
///
/// An unknown category lands on race, which is what 3.x does and what every
/// downstream client has been configured against.
pub(crate) fn placement(
    state: &AppState,
    category: &str,
    engine_override: &str,
) -> (String, String) {
    let path = categories_map(state)
        .get(category)
        .map(|c| c.save_path.clone())
        .unwrap_or_default();

    // An explicit engine wins over the category's mode, and is the only way to
    // reach an engine that is neither race nor hoard: a category carries a MODE
    // ("hoard" or "race"), which names a behaviour, not one of the engines a
    // node may host. Without this a torrent could never be placed in `vpn1`,
    // whatever the config said.
    if !engine_override.is_empty()
        && (state.engines.get(engine_override).is_some() || crate::engines::has_i2p(&state.engines))
    {
        return (engine_override.to_string(), path);
    }

    match categories_map(state).get(category) {
        Some(cat) => {
            let engine = if cat.mode.trim().eq_ignore_ascii_case("hoard") {
                "hoard".to_string()
            } else {
                "race".to_string()
            };
            (engine, cat.save_path.clone())
        }
        None => ("race".to_string(), String::new()),
    }
}

/// Add one torrent from its bytes: the single path every add funnels through.
///
/// Three things have to happen together, and 4.0.0 did none of them -- both add
/// routes were validation-only, so nothing could reach this node at all:
/// the file is written where the engine's resume records point, the engine is
/// told about it, and the store gets the row the interface lists from.
/// Whether an add should hash-check the data already sitting at the save path.
///
/// Two inputs, and deliberately NOT a third. `paused` used to gate this, which
/// silently disabled the check for the one workflow "add without starting"
/// exists to serve: an operator adds a torrent paused BECAUSE they want to know
/// what is on disk before it touches the network. The torrent then sat at 0% on
/// top of complete data (2026-09-12, a 184 GB library). Rechecking a paused
/// torrent is safe -- `run_recheck` leaves it Stopped, and the download path
/// gates on `is_paused` -- so pause has no business in this decision.
///
/// `seed_mode` does belong here: it means the caller asserted the data is good
/// (`skip_checking`, which is why cross-seed sets it), and that assertion is the
/// whole point of the fast path.
fn add_recheck_wanted(seed_mode: bool, data_on_disk: bool) -> bool {
    !seed_mode && data_on_disk
}

/// Refuse a race that the disk cannot hold.
///
/// ⚠ Against PROJECTED free space, not free space. Ten races arriving in thirty
/// seconds each fit in what is free at the moment they are looked at, and
/// together they fill the disk: every decision correct, the outcome wrong. What
/// the torrents already accepted still have to write is subtracted first.
///
/// A race larger than the whole volume is refused whatever `add_block_enabled`
/// says: it can never fit, and the drain would empty the volume trying to make
/// room for it. The projected-space check below runs unless the file sets
/// `add_block_enabled = false` (on by default). It only ever guards a race engine: the hoard is on a
/// pool with tens of terabytes free and a different problem.
fn race_admission(
    state: &AppState,
    engine: &crate::engines::Engine,
    incoming: i64,
    save_path: &str,
) -> Result<(), String> {
    if engine.role != "race" {
        return Ok(());
    }
    let cfg = state.cfg();
    let d = &cfg.race_drain;
    let target = std::path::Path::new(save_path);
    if let Some(capacity) = crate::volumes::capacity_at(state, target) {
        if incoming > 0 && incoming as u64 > capacity {
            tracing::warn!(
                incoming_gb = (incoming as f64 / 1e9 * 10.0).round() / 10.0,
                capacity_gb = (capacity as f64 / 1e9 * 10.0).round() / 10.0,
                "race refused: larger than the whole volume"
            );
            return Err(format!(
                "race larger than the volume: this torrent needs {} GB and the volume holds {} GB",
                incoming / 1_000_000_000,
                capacity / 1_000_000_000
            ));
        }
    }
    if !d.add_block_enabled {
        return Ok(());
    }
    // The volume this torrent is about to land on, taken from its own save
    // path. Asking a global path -- or the emptiest disk -- answers for a disk
    // that may hold none of this download.
    //
    // Measured by `volumes::volume_at`, the same constructor the drain and the
    // panel read: free is the quota's when the volume has one, the disk's
    // otherwise, and `committed` is what the catalogue has promised to write on
    // THIS volume only.
    let Some(volume) = crate::volumes::volume_at(state, &engine.manager, target, d) else {
        // Unreadable is not a reason to start refusing every race: that would
        // take the node off the air over a typo.
        tracing::warn!(path = %save_path, "race admission: cannot read that volume, letting it through");
        return Ok(());
    };
    let free = volume.free as i64;
    let committed = volume.committed as i64;
    let reserve = d.reserve_free_gb.max(0) * 1_000_000_000;
    let projected = free - committed - reserve;
    if projected < incoming {
        tracing::warn!(
            incoming_gb = (incoming as f64 / 1e9 * 10.0).round() / 10.0,
            free_gb = (free as f64 / 1e9).round(),
            committed_gb = (committed as f64 / 1e9).round(),
            reserve_gb = d.reserve_free_gb,
            basis = %volume.basis(),
            "race refused: not enough projected space"
        );
        return Err(format!(
            "race disk full: {} GB free {}, {} GB already promised to downloads in flight, {} GB reserved; this torrent needs {} GB",
            free / 1_000_000_000,
            volume.basis(),
            committed / 1_000_000_000,
            d.reserve_free_gb,
            incoming / 1_000_000_000
        ));
    }
    Ok(())
}

// Every argument is a distinct input the caller already holds; a parameter struct would only move the list.
#[allow(clippy::too_many_arguments)]
pub(crate) fn add_torrent_bytes(
    state: &AppState,
    bytes: &[u8],
    category: &str,
    save_path_override: &str,
    tags: &str,
    paused: bool,
    seed_mode: bool,
    engine_override: &str,
) -> Result<(String, String), String> {
    add_torrent_bytes_flagged(
        state,
        bytes,
        category,
        save_path_override,
        tags,
        paused,
        seed_mode,
        engine_override,
        false,
        &Default::default(),
    )
}

/// `add_torrent_bytes`, with `seed_only`: the torrent is born barred from
/// downloading. Also true when the category says so, whatever the caller
/// passes (OR, never an override). `choice`: the files it does not download.
// Every argument is a distinct input the caller already holds; a parameter struct would only move the list.
#[allow(clippy::too_many_arguments)]
pub(crate) fn add_torrent_bytes_flagged(
    state: &AppState,
    bytes: &[u8],
    category: &str,
    save_path_override: &str,
    tags: &str,
    paused: bool,
    seed_mode: bool,
    engine_override: &str,
    seed_only: bool,
    choice: &crate::skipfiles::Choice,
) -> Result<(String, String), String> {
    // The category's spread, decided ONCE and here: the engine it names is then
    // passed down as if the caller had asked for it, so the add, the "on add"
    // workflows below and whoever reports where it went all agree. Asked twice
    // it could answer twice, the first torrent having changed the counts.
    let spread = if engine_override.is_empty() && !category.is_empty() {
        let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(bytes).ok();
        let size = meta.as_ref().map(|m| m.total_size).unwrap_or(0);
        crate::spread::resolve_local(state, category, size, meta.as_ref().map(|m| &m.info_hash))?
    } else {
        None
    };
    let engine_override = spread.as_deref().unwrap_or(engine_override);
    let file_prio = {
        let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(bytes)
            .map_err(|e| format!("torrent file did not parse: {e}"))?;
        let races = engine_role(state, &placement(state, category, engine_override).0) == "race";
        let follow = !races && !seed_mode && !born_seed_only(state, category, seed_only);
        let rules = category_entry(state, category)
            .map(|c| c.skip_files)
            .unwrap_or_default();
        crate::skipfiles::priorities(choice, &rules, follow, &meta)?
    };
    let added = place_torrent_bytes(
        state,
        bytes,
        category,
        save_path_override,
        tags,
        paused,
        seed_mode,
        engine_override,
        false,
        seed_only,
        Default::default(),
        &file_prio,
    )
    .map(|p| (p.hash, p.name))?;
    // The "on add" workflows: after the engine holds it, so the facts they
    // read are the torrent's, not a placeholder's.
    let (engine_id, _) = placement(state, category, engine_override);
    crate::rulesapi::record_added(state, &engine_id, &added.0);
    Ok(added)
}

/// Where an add put a torrent, and on what terms: what the caller asked is
/// not always what it got.
#[derive(Debug)]
pub(crate) struct Placed {
    pub hash: String,
    pub name: String,
    /// Isolated by the path claim: the folder of its own it went to, instead
    /// of the save path asked, because another torrent holds files there with
    /// other bytes.
    pub isolated_in: Option<String>,
    /// skip_checking as the engine got it: dropped when the torrent was
    /// isolated, since its own folder starts empty, and when it was born
    /// seed-only, since a seed-only torrent is always verified.
    pub seed_mode: bool,
}

/// Whether a torrent added into `category` is born seed-only: asked by the add
/// itself, or by the category. Every add asks here, the ones sent to a node
/// too: the node files the torrent under ITS category, which may not say so.
pub(crate) fn born_seed_only(state: &AppState, category: &str, asked: bool) -> bool {
    asked || category_entry(state, category).is_some_and(|c| c.seed_only)
}

/// `add_torrent_bytes` without the "on add" event, for a torrent that is not
/// new, only changing client (the import wizard), and saying where the
/// torrent went. `stop_if_isolated` keeps an isolated torrent stopped once
/// its proof is done, whatever `paused` asked: the import's, where a torrent the source called complete
/// must not start downloading again in a folder nobody chose. `seed_only`:
/// the torrent is born barred from downloading; also true when the category
/// says so, whatever the caller passes (OR, never an override). `dates`: the
/// ones the torrent had in the client it comes from; empty for a new torrent.
/// `file_prio`: one priority per file, 0 for one not to download; empty = all
/// normal. With a file skipped the data is checked, never trusted whole.
// Every argument is a distinct input the caller already holds; a parameter struct would only move the list.
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_torrent_bytes(
    state: &AppState,
    bytes: &[u8],
    category: &str,
    save_path_override: &str,
    tags: &str,
    paused: bool,
    seed_mode: bool,
    engine_override: &str,
    stop_if_isolated: bool,
    seed_only: bool,
    dates: typhon_engine::torrent::AddDates,
    file_prio: &[u8],
) -> Result<Placed, String> {
    // Born seed-only: asked by this add or by the category it lands in. The
    // single funnel every add goes through, so no add path can miss it.
    let seed_only = born_seed_only(state, category, seed_only);
    // ⚠ Seed-only wins over skip_checking: a torrent trusted complete without
    // a check would serve blocks that do not match the hashes (cross-seed over
    // wrong hardlinks), and peers ban for that. It is always verified.
    let seed_mode = seed_mode
        && !seed_only
        && !file_prio.contains(&typhon_engine::torrent::piece_picker::PRIO_SKIP);
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(bytes)
        .map_err(|e| format!("torrent file did not parse: {e}"))?;
    let hash = typhon_engine::torrent::hex_encode(&meta.info_hash);
    let admission = crate::engines::swarm_admission(&state.engines, &meta.info_hash);
    let _network_admission = admission
        .as_ref()
        .map(|gate| gate.lock().unwrap_or_else(|e| e.into_inner()));

    let (engine_id, category_path) = placement(state, category, engine_override);
    // No inferred destination: with neither an explicit savepath nor a category
    // that names one, there is no correct answer, and picking one writes a
    // download somewhere the operator will not find it.
    let save_path = if !save_path_override.is_empty() {
        save_path_override.to_string()
    } else if !category_path.is_empty() {
        category_path
    } else {
        return Err(format!(
            "no save path: category {category:?} is unknown and no savepath was given"
        ));
    };

    // The single funnel every add goes through: the folder it lands in, whether
    // the caller named it or a stored category did, must lie under a download
    // root. A folder enters the engines' save path table only through here, a
    // move or a graduation, all of them judged by the same check.
    crate::pathroots::confine_save_path(state, &save_path)?;

    let Some(engine) = state.engines.get(&engine_id) else {
        return Err(format!("no engine {engine_id}"));
    };

    crate::engines::check_swarm_add(state, engine, &meta.info_hash)?;
    if engine.swarm_network_i2p {
        for tracker in meta.tracker_tiers().iter().flatten() {
            typhon_engine::i2p::validate_tracker(tracker, true)?;
        }
    }
    if engine.network_blocked {
        return Err("engine network is blocked".into());
    }
    if engine.role == "race" && file_prio.contains(&typhon_engine::torrent::piece_picker::PRIO_SKIP)
    {
        return Err(crate::engines::RACE_SKIPS_NO_FILE.into());
    }

    // Refused BEFORE anything is written. The drain cannot win this race:
    // measured on this machine, /race to the pool moves ~520 MB/s while a race
    // can arrive at 1 GB/s, and four parallel moves buy 10%. The only lever
    // that acts on the fast side is not accepting the work.
    race_admission(state, engine, meta.total_size as i64, &save_path)?;

    let cfg = state.cfg();
    // Files another torrent already names with other bytes: this torrent goes
    // to a folder of its own (or is refused, per `[dedup] path_collision`)
    // BEFORE anything is written, instead of rechecking over them. The
    // reservation in `claim` keeps a concurrent add on the same folder out
    // until the engine holds this one. See `pathclaim.rs`.
    let claim = crate::pathclaim::check_add(
        state,
        bytes,
        &meta,
        &hash,
        &engine_id,
        &save_path,
        seed_mode,
        cfg.dedup.path_collision,
    )?;
    let save_path = claim.save_path.clone();
    let isolated = claim.isolate_from.is_some();
    // Held paused until `pathclaim::finish` has proven what it shares; the
    // store says paused too, so the queue does not start it meanwhile.
    let paused_asked = paused || (stop_if_isolated && isolated);
    let paused = paused || claim.hold;
    // skip_checking vouches for data at the path it was given. Isolated, the
    // torrent starts from an empty folder: trusting it complete would seed
    // nothing under a seed's flag.
    let seed_mode = seed_mode && !isolated;

    // The metainfo goes into the store BEFORE the engine is told, and that
    // order is not cosmetic: the engine reads its piece hashes from the store,
    // and adding a torrent triggers a recheck. Told first, it would verify
    // against a row that does not exist yet and refuse every piece.
    let added_time = match dates.added {
        Some(at) => at as f64,
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0),
    };
    // Whether THIS call created the row, which decides whether this call may
    // delete it again further down. See the cleanup on the engine's refusal.
    let row_is_ours = {
        let store = state.store.lock().unwrap();
        let created = store
            .insert_torrent(
                &hash, &engine_id, bytes, &save_path, category, added_time, paused, tags,
            )
            .map_err(|e| format!("store: {e}"))?;
        // Indexed here rather than at boot: a torrent that is never indexed is
        // a torrent the next add cannot recognise, and the backfill only sees
        // what is already in the table.
        if let Some(key) = crate::dedup::content_key(bytes) {
            if let Err(e) = store.put_content_key(&hash, &engine_id, &key) {
                tracing::warn!(hash = %hash, "content index: {e}");
            }
        }
        created
    };

    // Data we already hold, under a name we have not seen before.
    //
    // Done BEFORE the engine is told, so that the links are in place when it
    // first looks at the save path -- an engine that starts on an empty
    // directory schedules a download, and the download is exactly what this
    // saves. Every failure here is non-fatal: the torrent is added as it would
    // have been, it just downloads.
    let mut linked_from = String::new();
    if cfg.dedup.enabled {
        if let Some(report) = try_link_existing(state, bytes, &hash, &save_path, &cfg) {
            linked_from = report;
        }
    }

    // A torrent a proof is about to run on is created held, not held after:
    // between the two it would read as stopped, and a client verifying it
    // then checks a folder that is not in place.
    // Born seed-only: the engine sets the flag before it registers the torrent.
    // The files not to download, the same way.
    let added = if dates != Default::default() || !file_prio.is_empty() {
        engine.manager.add_torrent_bytes_imported(
            bytes, &save_path, paused, seed_mode, claim.hold, seed_only, dates, file_prio,
        )
    } else if seed_only {
        engine
            .manager
            .add_torrent_bytes_seed_only(bytes, &save_path, paused, seed_mode, claim.hold)
    } else if claim.hold {
        engine
            .manager
            .add_torrent_bytes_held(bytes, &save_path, paused, seed_mode)
    } else {
        engine
            .manager
            .add_torrent_bytes(bytes, &save_path, paused, seed_mode)
    };
    let (info_hash, name) = added.inspect_err(|_| {
        // Undo the row ONLY if this call is what put it there.
        //
        // ⚠ The refusal this hits in practice is "already added", and there
        // the row belongs to the copy the engine is still running -- the
        // previous code deleted it and left a live torrent with no store
        // row at all. `delete_copy` and not `delete_torrent` for the same
        // reason one notch down: a torrent seeded from two engines has two
        // rows, and only ours is ours to drop.
        if row_is_ours {
            crate::store::log_store(
                "undo the row of a refused add",
                state.store.lock().unwrap().delete_copy(&hash, &engine_id),
            );
        }
    })?;

    // Data already on disk (cross-seed, a re-add) is hash-checked rather than
    // overwritten -- unless the caller asked to skip, which is what
    // skip_checking means and why cross-seed sets it.
    //
    // WARNING `!paused` used to gate this too, which silently disabled the
    // check for exactly the case "add without starting" (2026-09-12) was built
    // to serve: an operator adds a torrent paused BECAUSE they want to inspect
    // it before it touches the network, and the inspection was the thing being
    // skipped. The torrent sat at 0% on top of complete data. Rechecking a
    // paused torrent is safe: `run_recheck` leaves it Stopped and the download
    // path gates on `is_paused`, so this reports what is on disk without
    // fetching anything.
    // A held torrent is rechecked by `pathclaim::finish`, once what it shares
    // is proven: two rechecks in flight install their verdicts in whatever
    // order they end, and the earlier, emptier one could land last.
    if !claim.hold && add_recheck_wanted(seed_mode, engine.manager.any_file_exists(&info_hash)) {
        let _ = engine.manager.recheck(&info_hash);
    } else if !paused {
        // Nothing to wait for: neither a check, nor a proof (a held torrent is
        // paused, and its start announces it), nor a person.
        engine.manager.announce_added(&info_hash);
    }

    if claim.hold {
        tracing::info!(engine = %engine_id, hash = %hash, note = claim.note.as_deref().unwrap_or(""),
            "torrent held until its shared files are proven");
        crate::pathclaim::finish(state, &engine_id, &hash, bytes, &claim, !paused_asked);
    }
    drop(claim);

    if linked_from.is_empty() {
        tracing::info!(engine = %engine_id, category = %category, hash = %hash, "torrent added");
    } else {
        tracing::info!(engine = %engine_id, category = %category, hash = %hash,
            linked_from = %linked_from, "torrent added, seeded from data already held");
    }
    Ok(Placed {
        hash,
        name,
        isolated_in: isolated.then_some(save_path),
        seed_mode,
    })
}

/// Link an incoming torrent onto payload we already hold, if we hold it.
///
/// Returns the info_hash of the source it linked from. None means "nothing to
/// do" for any reason at all -- no match, a match we cannot use, a filesystem
/// that refused -- because every one of those outcomes has the same remedy:
/// add the torrent and let it download.
fn try_link_existing(
    state: &AppState,
    bytes: &[u8],
    hash: &str,
    save_path: &str,
    cfg: &crate::config::Config,
) -> Option<String> {
    let key = crate::dedup::content_key(bytes)?;
    let want = crate::dedup::layout(bytes)?;

    let candidates = {
        let store = state.store.lock().unwrap();
        store.content_matches(&key, hash).ok()?
    };

    for (src_hash, _src_session, src_save_path) in candidates {
        // The index narrows; the bytes decide. A content key collision must
        // never be enough on its own to link one torrent's data to another.
        let src_bytes = {
            let store = state.store.lock().unwrap();
            store.torrent_blob(&src_hash).ok().flatten()
        };
        let Some(src_bytes) = src_bytes else { continue };
        if !crate::dedup::same_content(bytes, &src_bytes) {
            tracing::warn!(hash = %hash, source = %src_hash, "content key matched but pieces differ");
            continue;
        }
        let Some(have) = crate::dedup::layout(&src_bytes) else {
            continue;
        };

        match crate::dedup::plan(&have, &src_save_path, &want, save_path) {
            Ok(p) if p.cross_device => {
                tracing::info!(hash = %hash, source = %src_hash,
                    "have this data but on another filesystem, cannot link");
            }
            Ok(p) => match crate::dedup::apply(&p, cfg.dedup.method) {
                Ok(done) => {
                    tracing::info!(hash = %hash, source = %src_hash, files = done.created,
                        bytes = done.bytes, method = ?cfg.dedup.method, "linked to data already held");
                    return Some(src_hash);
                }
                Err(e) => tracing::warn!(hash = %hash, source = %src_hash, "link failed: {e}"),
            },
            Err(why) => {
                tracing::debug!(hash = %hash, source = %src_hash, "cannot link: {why:?}");
            }
        }
    }
    None
}

#[derive(serde::Deserialize)]
struct DedupConfigBody {
    #[serde(default)]
    enabled: bool,
    /// Absent leaves the file's method as it is: a client written before
    /// reflink existed must not reset it to hardlink by saving the checkbox.
    #[serde(default)]
    method: Option<crate::dedup::Method>,
}

/// Write `[dedup]`, creating the section when the file has none.
///
/// Not `/api/settings`: that route edits keys that already exist, and every
/// config file written before this feature has no `[dedup]` table at all --
/// so the generic route answers `key "mode" not found in section "dedup"` and
/// the setting cannot be changed anywhere. `set_toml_table` adds the section,
/// which is exactly the difference, and keeping it here means a typo in a
/// section name still cannot conjure a table through the generic route.
async fn post_dedup_config(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let Ok(req) = serde_json::from_str::<DedupConfigBody>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid body"})),
        )
            .into_response();
    };

    let mut kv = vec![("enabled".to_string(), req.enabled.to_string())];
    if let Some(m) = req.method {
        let word = match m {
            crate::dedup::Method::Hardlink => "\"hardlink\"",
            crate::dedup::Method::Reflink => "\"reflink\"",
        };
        kv.push(("method".to_string(), word.to_string()));
    }

    let writer = crate::cfgfile::lock();
    let Ok(doc) = std::fs::read_to_string(&state.config_path) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "cannot read the config"})),
        )
            .into_response();
    };
    let doc = match crate::tomledit::set_toml_table(&doc, "dedup", &kv) {
        Ok(d) => d,
        Err(message) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": message})),
            )
                .into_response()
        }
    };

    // Never commit a config the daemon could not load: the document must decode
    // as a Config, not only as TOML.
    if toml::from_str::<Config>(&doc).is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "edited config no longer parses"})),
        )
            .into_response();
    }
    if crate::cfgfile::write_edit(&state.config_path, &doc).is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "cannot write the config"})),
        )
            .into_response();
    }
    if let Ok(reloaded) = toml::from_str::<Config>(&doc) {
        state.set_cfg(reloaded);
    }
    drop(writer);

    Json(serde_json::json!({
        "status": "ok",
        "enabled": req.enabled,
        "method": state.cfg().dedup.method,
        // Read when a torrent is added, so the running daemon needs restarting.
        "restart_required": true,
    }))
    .into_response()
}

/// What the content index knows: how much payload is held more than once.
async fn get_dedup_stats(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();

    let answer = crate::dupstats::summary(&state.store).await;
    let s = match answer.last {
        Some(Ok(s)) => s,
        Some(Err(e)) => return Json(serde_json::json!({"error": e})).into_response(),
        // The first count of a large library: ask again in a moment.
        None => {
            return Json(serde_json::json!({
                "enabled": cfg.dedup.enabled, "method": cfg.dedup.method,
                "pending": true, "counting": answer.counting,
            }))
            .into_response()
        }
    };

    Json(serde_json::json!({
        "enabled": cfg.dedup.enabled, "method": cfg.dedup.method,
        // True: these are the last figures, and newer ones are being counted.
        "counting": answer.counting,
        "groups": s.groups, "torrents": s.torrents,
        "groups_same_location": s.same_location, "groups_separate_location": s.separate,
        "groups_shared_files": s.shared_files, "groups_distinct_files": s.distinct_files,
        "groups_unmeasured": s.unmeasured, "cross_seed_torrents": s.cross_seed_torrents,
    }))
    .into_response()
}

/// Where the current library came from, when it was imported from another client.
async fn get_provenance(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();

    let raw = {
        let store = state.store.lock().unwrap();
        store.meta_doc("provenance")
    }
    .filter(|doc| !doc.is_empty())
    .or_else(|| {
        let path = std::path::Path::new(&cfg.daemon.data_dir).join("provenance.json");
        std::fs::read_to_string(path).ok()
    });

    let parsed: Option<serde_json::Value> = raw.and_then(|d| serde_json::from_str(&d).ok());

    // An empty source_client means the document is there but says nothing, and
    // 3.x treats that as "no provenance" rather than as a half-filled answer.
    let usable = parsed.as_ref().filter(|v| {
        v.get("source_client")
            .and_then(|s| s.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    });

    match usable {
        None => Json(serde_json::json!({"present": false})).into_response(),
        Some(p) => Json(serde_json::json!({
            "present": true,
            "source_client": p.get("source_client").cloned().unwrap_or(serde_json::Value::Null),
            "source_date": p.get("source_date").cloned().unwrap_or(serde_json::Value::Null),
            "carried_uploaded_bytes": p.get("carried_uploaded_bytes").cloned().unwrap_or(serde_json::Value::Null),
            "imported_count": p.get("imported_count").cloned().unwrap_or(serde_json::Value::Null),
        }))
        .into_response(),
    }
}

/// Background jobs. `limit` defaults to 100, as in 3.x.
async fn get_jobs(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let limit = query_param(&query, "limit")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|n| *n >= 0)
        .unwrap_or(100);

    let active = query_param(&query, "active");
    let unsettled = query_param(&query, "unsettled");
    let jobs = {
        let store = state.store.lock().unwrap();
        match (active.as_deref(), unsettled.as_deref()) {
            (None, Some("1" | "true")) => store.list_unsettled_jobs(limit),
            (Some("1" | "true"), None) => store.list_active_jobs(limit),
            (Some("0" | "false"), None) => store.list_ended_jobs(limit),
            (None, None) => store.list_jobs(limit),
            _ => return bad_request("give either active=1, active=0 or unsettled=1"),
        }
    };
    let jobs = match jobs {
        Ok(j) => j,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": e.to_string()})),
            )
                .into_response()
        }
    };

    let out: Vec<serde_json::Value> = jobs.iter().map(job_view).collect();
    Json(out).into_response()
}

/// One job, in the shape the API publishes.
fn job_view(j: &crate::store::Job) -> serde_json::Value {
    {
        {
            let j = j.clone();
            let mut view = serde_json::Map::new();
            view.insert("id".into(), j.id.into());
            view.insert("type".into(), j.kind.into());
            view.insert("state".into(), j.state.into());
            // omitempty on the Go side: an absent info_hash is absent, not "".
            if !j.info_hash.is_empty() {
                view.insert("info_hash".into(), j.info_hash.into());
            }
            // params is raw JSON when it parses, and dropped when it does not --
            // 3.x checks json.Valid before embedding it, so a corrupt row does
            // not make the whole listing unparseable for the caller.
            if !j.params.is_empty() {
                if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&j.params) {
                    // A graduation's own copy of the torrent's resume record,
                    // trackers and all: the job's to finish from, not a view.
                    if let Some(m) = v.as_object_mut() {
                        m.remove("record");
                    }
                    view.insert("params".into(), v);
                }
            }
            view.insert("progress_bytes".into(), j.progress_bytes.into());
            view.insert("total_bytes".into(), j.total_bytes.into());
            let percent = if j.total_bytes > 0 {
                j.progress_bytes as f64 / j.total_bytes as f64 * 100.0
            } else {
                0.0
            };
            view.insert("percent".into(), serde_json::json!(percent));
            if !j.error.is_empty() {
                view.insert("error".into(), j.error.into());
            }
            view.insert("created_at".into(), j.created_at.into());
            view.insert("updated_at".into(), j.updated_at.into());
            serde_json::Value::Object(view)
        }
    }
}

// ---------------------------------------------------------------------------
// Torrent listings -- where the second copy used to live
// ---------------------------------------------------------------------------
//
// In 3.x this answer travelled: the engine serialised every torrent with
// torrent_to_json, wrote it to a unix socket, the Go front decoded it into its
// own maps, kept them in cachedStats, and re-serialised them for HTTP. Three
// representations of the same fact, two of them redundant, and 6.6 KB of live
// Go heap per torrent to hold the middle one.
//
// Here the very same torrent_to_json runs against the engine's own state and
// its output goes straight out of the socket. There is no cache to refresh, so
// there is no window in which the API can report something the engine no longer
// believes.

/// The agent name a locally hosted engine answers under.
///
/// "local" stopped being a name in 3.138.0: this node is local-race and
/// local-hoard. A row claiming otherwise sends every per-row action looking for
/// an agent nobody registered.
fn local_agent(engine_id: &str) -> String {
    format!("local-{engine_id}")
}

/// How many of an engine's torrents a tracker has answered about.
///
/// From the announce cache, which is the only place that knows: an announce is
/// the sole moment a tracker says anything, and a hardcoded zero here made the
/// interface report "0/300597 announced (0%)" while announces were going out.
fn announced_count(state: &AppState, engine_id: &str) -> usize {
    state
        .engines
        .engines()
        .iter()
        .find(|e| e.id == engine_id)
        .map(|e| e.announce_cache.len())
        .unwrap_or(0)
}

/// The live swarm figures for one engine, as the header renders them.
///
/// Every field is a gauge the engine already maintains; they were hardcoded to
/// zero while the slice was being ported, which made a node moving 300 Mbit/s
/// across ~1000 peers report a flat zero on every counter. Reading them costs
/// four atomic loads, so the status route can stay a cheap poll.
#[derive(Default)]
pub(crate) struct LiveStats {
    pub(crate) upload_rate: i64,
    pub(crate) download_rate: i64,
    pub(crate) active_peers: i64,
    pub(crate) torrents_with_peers: i64,
    pub(crate) torrents_uploading: i64,
    pub(crate) unseeded_peers: i64,
}

/// Leechers the trackers report across the hoard, summed from the announce
/// cache.
///
/// This is the denominator of the header's "connected / available" reading. It
/// used to be `unseeded_peers`, which is the numerator under another name -- so
/// the ratio was 100.0% by construction on every node, and said nothing.
fn swarm_leechers_total(state: &AppState) -> i64 {
    state
        .engines
        .get("hoard")
        .map(|e| e.announce_cache.swarm_totals().1)
        .unwrap_or(0)
}

pub(crate) fn live_stats(state: &AppState, engine_id: &str) -> LiveStats {
    use std::sync::atomic::Ordering;
    let Some(engine) = state.engines.get(engine_id) else {
        return LiveStats::default();
    };
    let m = &engine.manager;
    LiveStats {
        upload_rate: m.upload_rate.get() as i64,
        download_rate: m.download_rate.get() as i64,
        active_peers: m.cached_active_peers.load(Ordering::Relaxed) as i64,
        torrents_with_peers: m.cached_torrents_with_peers.load(Ordering::Relaxed) as i64,
        torrents_uploading: m.cached_torrents_uploading.load(Ordering::Relaxed) as i64,
        unseeded_peers: m.cached_unseeded_peers.load(Ordering::Relaxed) as i64,
    }
}

#[cfg(test)]
thread_local! {
    /// Rows `engine_rows` has built on this thread: the work counter of the
    /// tests that say a paged list must not walk the whole catalogue.
    static ENGINE_ROWS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Every torrent of an engine as a row, uncached and unpaged.
///
/// Reads the store's facts for the whole session in ONE query
/// (`facts_by_session`, under the store's read lock) and builds a row per
/// torrent, so its cost grows with the catalogue. Only the list routes called
/// without a `limit` come here; a `limit` goes through `engine_page_value`.
fn engine_rows(state: &AppState, engine_id: &str) -> Vec<serde_json::Value> {
    let Some(engine) = state.engines.get(engine_id) else {
        return Vec::new();
    };

    // One query for the whole session, not one per torrent.
    let facts = {
        let store = state.store.read().unwrap();
        store.facts_by_session(engine_id).unwrap_or_default()
    };

    let agent = local_agent(engine_id);
    let empty = crate::row::StoreFacts::default();
    engine
        .manager
        .all()
        .iter()
        .map(|t| {
            let raw = typhon_engine::rpc::dispatch::torrent_to_json(t);
            let hash = raw.get("info_hash").and_then(|v| v.as_str()).unwrap_or("");
            #[cfg(test)]
            ENGINE_ROWS_BUILT.with(|c| c.set(c.get() + 1));
            crate::row::build(&raw, facts.get(hash).unwrap_or(&empty), &agent)
        })
        .collect()
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// One page of an engine's list: filtered, sorted and sliced on the server.
///
/// Replaces streaming the whole library to the browser. At 300k torrents that
/// was 250 MB per hard refresh, and the cost was never the rendering -- the
/// page already drew only its top 500 -- it was moving and parsing the other
/// 299500 rows so it could decide which 500 those were. That decision happens
/// here now, over a flat projection that touches no allocator per field.
///
/// The filter and sort semantics mirror `_hoardMatches` and `_hoardCmp` in
/// app.js exactly, including the info_hash tie-break: a page boundary that
/// ordered ties differently from the client would duplicate or drop rows
/// between pages, which reads as data loss.
/// The separators that punctuate release names. `Jujutsu.Kaisen.S02.1080p` has
/// to answer to the query "jujutsu 1080p", which a single literal `contains`
/// cannot do: the space the user typed exists nowhere in the name.
fn is_search_sep(c: char) -> bool {
    c.is_whitespace() || c == '.' || c == '_' || c == '-'
}

/// True when `token` occurs inside one word of `hay`. `token` is already
/// lowercase and, by construction, free of separators -- so it can never span
/// a word boundary, which is what makes the word-wise walk equivalent to a
/// `contains` over the fully normalized string.
///
/// That equivalence is the point: `_searchMatches` in app.js lowercases the
/// name, collapses its separators to spaces and calls `includes`. This gets
/// the same answer without the per-row String, which cost one allocation per
/// torrent per keystroke -- 300k of them on this library, on a request path
/// whose whole design is to not allocate per field.
fn name_has_token(hay: &str, token: &str) -> bool {
    // An ASCII name is searched whole. The token holds no separator, and a
    // separator folds to nothing but itself, so a match can never straddle two
    // words: the whole-name search IS the word-wise one, without splitting the
    // name and building a string searcher per word -- which was a quarter of
    // a list request at a million torrents.
    if hay.is_ascii() {
        return ascii_contains_folded(hay.as_bytes(), token.as_bytes());
    }
    hay.split(is_search_sep).any(|word| {
        if word.len() < token.len() {
            return false;
        }
        if word.is_ascii() {
            word.as_bytes()
                .windows(token.len())
                .any(|w| w.eq_ignore_ascii_case(token.as_bytes()))
        } else {
            // Real Unicode folding, so "CAFÉ" stays findable by "café". Only
            // the rows that actually carry non-ASCII pay the allocation; the
            // branch above never does.
            word.to_lowercase().contains(token)
        }
    })
}

/// A kept row: its sort key (text or number), its info hash for the
/// tie-break, and its index in the engine's torrent list.
type ListKey = (String, f64, [u8; 20], u32);

/// Above this many torrents the list walk is split across threads; below it
/// the threads cost more than they save.
#[cfg(not(test))]
const LIST_SCAN_PARALLEL_FROM: usize = 20_000;
/// Zero under test, so every list test -- filters, facets, sorts, tie-breaks --
/// goes through the sliced walk and its merge, not only the single slice.
#[cfg(test)]
const LIST_SCAN_PARALLEL_FROM: usize = 0;
/// At most this many. The walk is latency-bound, and past a point more threads
/// only take cores from the engines.
const LIST_SCAN_THREADS: usize = 16;

/// `needle` (lowercase) inside `hay`, ignoring ASCII case. Candidates are
/// found by their first byte, in either case, and only those are compared.
fn ascii_contains_folded(hay: &[u8], needle: &[u8]) -> bool {
    let Some(&first) = needle.first() else {
        return true;
    };
    if hay.len() < needle.len() {
        return false;
    }
    let upper = first.to_ascii_uppercase();
    let last = hay.len() - needle.len();
    let mut i = 0;
    while i <= last {
        match hay[i..=last].iter().position(|&c| c == first || c == upper) {
            None => return false,
            Some(p) => {
                i += p;
                if hay[i..i + needle.len()].eq_ignore_ascii_case(needle) {
                    return true;
                }
                i += 1;
            }
        }
    }
    false
}

/// An info hash as 40 lowercase hex characters, on the stack.
fn hex40(hash: &[u8; 20]) -> [u8; 40] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 40];
    for (i, b) in hash.iter().enumerate() {
        out[i * 2] = HEX[(b >> 4) as usize];
        out[i * 2 + 1] = HEX[(b & 15) as usize];
    }
    out
}

/// The host of a tracker URL, borrowed from it: `tracker_host_of` without the
/// String, and without building a string searcher for "://" on every call --
/// the list pass does this once per torrent per request.
fn tracker_host_in(url: &str) -> &str {
    let bytes = url.as_bytes();
    let rest = match bytes.windows(3).position(|w| w == b"://") {
        Some(i) => &url[i + 3..],
        None => url,
    };
    let end = rest
        .bytes()
        .position(|c| c == b'/' || c == b':')
        .unwrap_or(rest.len());
    &rest[..end]
}

pub(crate) async fn engine_page_value(
    state: &AppState,
    engine_id: &str,
    query: &str,
) -> serde_json::Value {
    let Some(engine) = state.engines.get(engine_id) else {
        return serde_json::json!({"total": 0, "filtered": 0, "rows": []});
    };

    let param = |k: &str| query_param(query, k).unwrap_or_default();
    let search_raw = param("search").trim().to_lowercase();
    // Tokens are ANDed and order-free, so "demo music" and "music demo" both
    // find "demo_03_music.bin". Split once per request, never per row.
    let search_tokens: Vec<String> = search_raw
        .split(is_search_sep)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    // A pasted info_hash is matched against the hash even when the torrent has
    // a name. The previous code only ever looked at the hash for NAMELESS
    // torrents, so with every torrent named it was unreachable: pasting a hash
    // returned nothing. Six hex chars is the floor, below which short words
    // like "added" would start matching hashes by accident.
    let search_is_hex = search_raw.len() >= 6 && search_raw.bytes().all(|b| b.is_ascii_hexdigit());
    let cat_filter = param("category");
    let tag_filter = param("tag");
    let tracker_filter = param("tracker");
    let state_filter = param("state");
    let sort = {
        let s = param("sort");
        if s.is_empty() {
            "added_time".to_string()
        } else {
            s
        }
    };
    let asc = param("order") == "asc";
    let offset = param("offset").parse::<usize>().unwrap_or(0);
    let limit = param("limit")
        .parse::<usize>()
        .unwrap_or(500)
        .clamp(1, 5000);

    // Facts are only needed up front when the FILTER depends on them. In every
    // other case the page's own 500 hashes are looked up at the end, which is
    // an indexed lookup instead of a walk of the whole session.
    // Facet chips are counted over the WHOLE library, so their inputs are
    // needed whenever they are asked for -- not only when a filter uses them.
    let want_facets = param("facets") == "1";

    // Interned, keyed by the raw 20-byte hash. The full `facts_by_session`
    // built a StoreFacts per torrent -- three Strings and a Vec each, under a
    // 40-char String key -- which measured ~270 MB of transient allocation per
    // request at 300k, against a control run. This is the same information in
    // a few MB, and it is needed on every request because a row's STATE is
    // derived from the store's paused flag.
    // Kept in the store and brought up to date from the rows written since the
    // last request, cf `slim_facts_current`. Reading it whole took 1.1 s at a
    // million torrents, under the store's lock, on every request.
    let started = std::time::Instant::now();
    let (facts, lock_wait) = {
        let mut store = state.store.lock().unwrap();
        let waited = started.elapsed();
        let facts = store
            .slim_facts_current(engine_id)
            .unwrap_or_else(|_| std::sync::Arc::new(Default::default()));
        (facts, waited)
    };
    let facts_done = started.elapsed();
    let pinned: std::collections::HashSet<String> = if state_filter == "__pinned__" || want_facets {
        let store = state.store.read().unwrap();
        store
            .pinned(engine_id)
            .unwrap_or_default()
            .into_iter()
            .collect()
    } else {
        Default::default()
    };

    // Each facet family takes a comma-separated list to include and another to
    // exclude: `category=movies,series&category_not=animes`. A single value
    // still works, so old links keep their meaning.
    //
    // Include is OR within a family, exclude wins over include, and the
    // families are ANDed together. On a library where 185k torrents hang off
    // two dead trackers, "everything except those two" is the query that makes
    // the list usable at all, and one exclusion was not enough for it.
    let split = |v: &str| -> Vec<String> {
        v.split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect()
    };
    let cat_inc = split(&cat_filter);
    let cat_exc = split(&param("category_not"));
    let tag_inc = split(&tag_filter);
    let tag_exc = split(&param("tag_not"));
    let trk_inc = split(&tracker_filter);
    let trk_exc = split(&param("tracker_not"));
    // The KIND of tracker error, as a facet family like any other: a library is
    // triaged by the gesture an error calls for, not by the string a tracker
    // happened to write. cf `errclass`.
    let err_inc = split(&param("error_class"));
    let err_exc = split(&param("error_class_not"));

    // "__none__" is uncategorised / untagged: a state, not a name, so it is
    // resolved separately from the ids.
    let cat_none_inc = cat_inc.iter().any(|c| c == "__none__");
    let cat_none_exc = cat_exc.iter().any(|c| c == "__none__");
    let cat_ids_inc: Vec<u16> = cat_inc
        .iter()
        .filter(|c| c.as_str() != "__none__")
        .filter_map(|c| facts.category_id(c))
        .collect();
    let cat_ids_exc: Vec<u16> = cat_exc
        .iter()
        .filter(|c| c.as_str() != "__none__")
        .filter_map(|c| facts.category_id(c))
        .collect();
    let tag_none_inc = tag_inc.iter().any(|t| t == "__none__");
    let tag_none_exc = tag_exc.iter().any(|t| t == "__none__");
    let tag_mask_inc: u64 = tag_inc
        .iter()
        .filter(|t| t.as_str() != "__none__")
        .filter_map(|t| facts.tag_bit(t))
        .fold(0u64, |m, b| m | b);
    let tag_mask_exc: u64 = tag_exc
        .iter()
        .filter(|t| t.as_str() != "__none__")
        .map(|t| facts.tag_bit_exclude(t))
        .fold(0u64, |m, b| m | b);

    let torrents = engine.manager.all();
    let total = torrents.len();
    // Who uploaded within the hold, kept by the engine. The filter, its chip
    // and the stream's active list all read this one set, so they agree.
    let active = engine.manager.active_set();
    // The hardlink columns read a summary the link scanner (or a workflow
    // pass) already computed, cf `linkindex::Summary`: one `Arc` clone here,
    // one hash lookup per row below, and only when the sort asks for it or the
    // row is on the page. Never `linkindex::compute` on this route.
    let link_summary = state.engines.link_summary();
    // The class of a tracker error is read by its facet and its filter only;
    // otherwise classifying every failing torrent's message is wasted work.
    let need_err_class = want_facets || !err_inc.is_empty() || !err_exc.is_empty();

    // The walk over the library runs in slices, one thread each, and the
    // slices are merged after. At a million torrents the walk is bound by
    // memory latency, not arithmetic: every torrent is its own allocation, and
    // reading it is a string of cache misses a single core waits out one after
    // the other. Sixteen cores wait them out together.
    //
    // Everything a slice produces is either a count (summed) or a row index
    // (kept in slice order, so the concatenation is the order a single walk
    // gives). Tracker hosts are interned per slice and merged by NAME: a
    // slice's ids mean nothing outside it.
    let textual = matches!(
        sort.as_str(),
        "name" | "state" | "tracker_host" | "category"
    );
    struct Slice {
        tracker_names: Vec<String>,
        f_state: std::collections::BTreeMap<&'static str, i64>,
        f_cat: std::collections::BTreeMap<u16, i64>,
        f_tracker: std::collections::BTreeMap<u16, i64>,
        f_tag: Vec<i64>,
        f_errclass: std::collections::BTreeMap<&'static str, i64>,
        counts: [i64; 9],
        keyed: Vec<ListKey>,
    }
    let scan = |range: std::ops::Range<usize>| -> Slice {
        // Tracker hosts interned as we go: a few dozen distinct hosts across
        // the whole library, one String each instead of one per torrent.
        let mut tracker_names: Vec<String> = vec![String::new()];
        let mut tracker_ids: std::collections::HashMap<String, u16> = Default::default();
        // Grown in step with `tracker_names`, so the per-torrent test is an
        // index rather than a walk over the filter list. Slot 0 is the torrent
        // with NO tracker at all -- a magnet never given one, or a .torrent
        // with no announce -- which "__none__" names, as it does for a
        // category and a tag.
        let mut trk_flag_inc: Vec<bool> = vec![trk_inc.iter().any(|x| x == "__none__")];
        let mut trk_flag_exc: Vec<bool> = vec![trk_exc.iter().any(|x| x == "__none__")];

        let mut f_state: std::collections::BTreeMap<&'static str, i64> = Default::default();
        let mut f_cat: std::collections::BTreeMap<u16, i64> = Default::default();
        let mut f_tracker: std::collections::BTreeMap<u16, i64> = Default::default();
        let mut f_tag: Vec<i64> = vec![0; 64];
        let mut f_errclass: std::collections::BTreeMap<&'static str, i64> = Default::default();
        let (mut n_all, mut n_active, mut n_trk_err, mut n_err, mut n_pinned) = (0i64, 0, 0, 0, 0);
        let (mut n_uncat, mut n_untagged) = (0i64, 0i64);
        let mut n_no_tracker = 0i64;
        // Of the torrents under a check, those still waiting for their turn.
        let mut n_check_waiting = 0i64;
        // Decorated as they are kept, while the torrent is still in cache: the
        // sort key is built once per row, never inside the comparator -- which
        // cost a String allocation per COMPARISON.
        let mut keyed: Vec<ListKey> = Vec::new();

        for idx in range {
            let t = &torrents[idx];
            let core = typhon_engine::rpc::dispatch::torrent_core(t);
            let f = facts.get(&t.info_hash);
            let row_state = crate::row::derive_state_static(core.state, f.user_paused);

            let tracker_id: u16 = {
                let trackers = t.live_trackers.read();
                let host = trackers
                    .iter()
                    .flatten()
                    .next()
                    .map(|u| tracker_host_in(u))
                    .unwrap_or("");
                if host.is_empty() {
                    0
                } else if let Some(id) = tracker_ids.get(host) {
                    *id
                } else {
                    let id = tracker_names.len() as u16;
                    trk_flag_inc.push(trk_inc.iter().any(|x| x == host));
                    trk_flag_exc.push(trk_exc.iter().any(|x| x == host));
                    tracker_names.push(host.to_string());
                    tracker_ids.insert(host.to_string(), id);
                    id
                }
            };

            // Classified under the SAME lock that decides whether there is an
            // error at all, so the string is read once.
            let (tracker_error, err_class) = t
                .last_announce_error
                .lock()
                .map(|s| {
                    let class = if need_err_class {
                        crate::errclass::classify(&s)
                    } else {
                        ""
                    };
                    (!s.is_empty(), class)
                })
                .unwrap_or((false, ""));
            let torrent_error =
                core.status_u8 == typhon_engine::torrent::meta::TorrentStatus::Error as u8;

            let m_search = search_tokens.is_empty() || {
                if search_is_hex
                    && ascii_contains_folded(&hex40(&t.info_hash), search_raw.as_bytes())
                {
                    true
                } else if t.meta.name.is_empty() {
                    let hex = hex40(&t.info_hash);
                    search_tokens
                        .iter()
                        .all(|tok| ascii_contains_folded(&hex, tok.as_bytes()))
                } else {
                    search_tokens
                        .iter()
                        .all(|tok| name_has_token(&t.meta.name, tok))
                }
            };
            let m_tracker = (trk_inc.is_empty() || trk_flag_inc[tracker_id as usize])
                && !trk_flag_exc[tracker_id as usize];
            // A torrent with no tracker error is in no class, so it can never be
            // included by one -- and an exclusion must not sweep it away either.
            let m_errclass = (err_inc.is_empty() || err_inc.iter().any(|c| c == err_class))
                && !err_exc.iter().any(|c| c == err_class);
            let hash_hex_needed =
                state_filter == "__pinned__" || (want_facets && !pinned.is_empty());
            let is_pinned = hash_hex_needed
                && std::str::from_utf8(&hex40(&t.info_hash)).is_ok_and(|h| pinned.contains(h));
            // Only asked of a torrent under a check: two atomics.
            let check_waiting = row_state == "checking_files" && t.waiting_for_check();
            let m_state = match state_filter.as_str() {
                "" => true,
                // Seed only serves what it holds, so the Seeding chip lists it
                // with the finished ones.
                "seeding" => row_state == "seeding" || row_state == "seed_only",
                // The two halves of Checking: reading the disk, or waiting
                // for its turn on it.
                "__check_reading__" => row_state == "checking_files" && !check_waiting,
                "__check_waiting__" => check_waiting,
                "__active__" => {
                    (row_state == "seeding" || row_state == "seed_only")
                        && active.contains(&t.info_hash)
                }
                "__tracker_err__" => tracker_error,
                "__error__" => torrent_error,
                "__pinned__" => is_pinned,
                want => row_state == want,
            };
            let m_cat = {
                let inc_ok = cat_inc.is_empty()
                    || (cat_none_inc && f.category_id == 0)
                    || cat_ids_inc.contains(&f.category_id);
                let exc_hit =
                    (cat_none_exc && f.category_id == 0) || cat_ids_exc.contains(&f.category_id);
                inc_ok && !exc_hit
            };
            let m_tag = {
                let inc_ok = tag_inc.is_empty()
                    || (tag_none_inc && f.tag_bits == 0)
                    || (tag_mask_inc != 0 && f.tag_bits & tag_mask_inc != 0);
                let exc_hit = (tag_none_exc && f.tag_bits == 0)
                    || (tag_mask_exc != 0 && f.tag_bits & tag_mask_exc != 0);
                inc_ok && !exc_hit
            };

            if want_facets {
                if m_search && m_cat && m_tag && m_tracker && m_errclass {
                    n_all += 1;
                    *f_state.entry(row_state).or_insert(0) += 1;
                    if (row_state == "seeding" || row_state == "seed_only")
                        && active.contains(&t.info_hash)
                    {
                        n_active += 1;
                    }
                    if tracker_error {
                        n_trk_err += 1;
                    }
                    if torrent_error {
                        n_err += 1;
                    }
                    if is_pinned {
                        n_pinned += 1;
                    }
                    if check_waiting {
                        n_check_waiting += 1;
                    }
                }
                if m_search && m_state && m_tag && m_tracker && m_errclass {
                    if f.category_id == 0 {
                        n_uncat += 1;
                    } else {
                        *f_cat.entry(f.category_id).or_insert(0) += 1;
                    }
                }
                if m_search && m_state && m_cat && m_tag && m_errclass {
                    if tracker_id == 0 {
                        n_no_tracker += 1;
                    } else {
                        *f_tracker.entry(tracker_id).or_insert(0) += 1;
                    }
                }
                if m_search && m_state && m_cat && m_tracker && m_errclass {
                    if f.tag_bits == 0 {
                        n_untagged += 1;
                    } else {
                        for (i, n) in f_tag.iter_mut().enumerate().take(64) {
                            if f.tag_bits & (1u64 << i) != 0 {
                                *n += 1;
                            }
                        }
                    }
                }
            }

            if want_facets
                && !err_class.is_empty()
                && m_search
                && m_state
                && m_cat
                && m_tag
                && m_tracker
            {
                *f_errclass.entry(err_class).or_insert(0) += 1;
            }

            if m_search && m_state && m_cat && m_tag && m_tracker && m_errclass {
                let key = if textual {
                    match sort.as_str() {
                        "name" => t.meta.name.to_lowercase(),
                        // A check waiting for the disk sorts after the ones
                        // reading it, as the two read apart in the row.
                        "state" if check_waiting => format!("{row_state}~"),
                        "state" => row_state.to_string(),
                        "tracker_host" => tracker_names[tracker_id as usize].to_lowercase(),
                        _ => facts.category(f.category_id).to_lowercase(),
                    }
                } else {
                    String::new()
                };
                let total_upload =
                    t.total_uploaded.load(std::sync::atomic::Ordering::Relaxed) as i64;
                let total_download =
                    t.total_downloaded
                        .load(std::sync::atomic::Ordering::Relaxed) as i64;
                let completed = t.completed_time.load(std::sync::atomic::Ordering::Relaxed);
                let n = match sort.as_str() {
                    "total_size" => t.meta.total_size as f64,
                    // Under a check the bar shows how far the check has read,
                    // so that is what sorts: a waiting check is at 0.
                    "progress" if row_state == "checking_files" => {
                        if check_waiting {
                            0.0
                        } else {
                            typhon_engine::rpc::dispatch::checking_progress(t)
                                .unwrap_or(core.progress)
                        }
                    }
                    "progress" => {
                        if core.state == "seeding" {
                            1.0
                        } else {
                            core.progress
                        }
                    }
                    // The row's own definition, or a cross-seed sorts as 0
                    // under a cell that reads 3.2 (02/10/2026). `core` is
                    // already in hand, so `total_done` costs nothing here.
                    "ratio" => crate::row::share_ratio(
                        total_upload.max(0) as u64,
                        total_download.max(0) as u64,
                        core.total_done,
                    ),
                    "upload_rate" => t.upload_rate.get() as f64,
                    "download_rate" => t.download_rate.get() as f64,
                    "num_peers" => {
                        t.peers_connected.load(std::sync::atomic::Ordering::Relaxed) as f64
                    }
                    "total_upload" => total_upload as f64,
                    "total_download" => total_download as f64,
                    "completed_time" => completed as f64,
                    "seeding_time" => {
                        if completed > 0 {
                            (now_secs() - completed).max(0) as f64
                        } else {
                            0.0
                        }
                    }
                    "external_links" | "link_count" | "links_checked_at" => {
                        match link_summary.get(&t.info_hash) {
                            Some(c) if sort == "external_links" => c.external_links as f64,
                            Some(c) if sort == "link_count" => c.link_count as f64,
                            Some(c) => c.measured_at as f64,
                            None => unmeasured_key(asc),
                        }
                    }
                    _ => t.added_time as f64,
                };
                keyed.push((key, n, t.info_hash, idx as u32));
            }
        }
        Slice {
            tracker_names,
            f_state,
            f_cat,
            f_tracker,
            f_tag,
            f_errclass,
            counts: [
                n_all,
                n_active,
                n_trk_err,
                n_err,
                n_pinned,
                n_uncat,
                n_untagged,
                n_no_tracker,
                n_check_waiting,
            ],
            keyed,
        }
    };

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, LIST_SCAN_THREADS);
    // `!(FROM..).contains(&n)` is `n < FROM`, written so it stays a real test when
    // FROM is 0 (under test) instead of a comparison clippy sees as always false.
    let slices: Vec<Slice> = if threads == 1 || !(LIST_SCAN_PARALLEL_FROM..).contains(&total) {
        vec![scan(0..total)]
    } else {
        let per = total.div_ceil(threads);
        std::thread::scope(|sc| {
            let scan = &scan;
            let handles: Vec<_> = (0..threads)
                .map(|i| {
                    let range = (i * per).min(total)..((i + 1) * per).min(total);
                    sc.spawn(move || scan(range))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("list scan slice"))
                .collect()
        })
    };

    let mut f_state: std::collections::BTreeMap<&'static str, i64> = Default::default();
    let mut f_cat: std::collections::BTreeMap<u16, i64> = Default::default();
    let mut f_tracker: std::collections::BTreeMap<String, i64> = Default::default();
    let mut f_tag: Vec<i64> = vec![0; 64];
    let mut f_errclass: std::collections::BTreeMap<&'static str, i64> = Default::default();
    let mut counts = [0i64; 9];
    let mut keyed: Vec<ListKey> = Vec::with_capacity(slices.iter().map(|s| s.keyed.len()).sum());
    for slice in slices {
        for (k, n) in slice.f_state {
            *f_state.entry(k).or_insert(0) += n;
        }
        for (k, n) in slice.f_cat {
            *f_cat.entry(k).or_insert(0) += n;
        }
        for (id, n) in slice.f_tracker {
            *f_tracker
                .entry(slice.tracker_names[id as usize].clone())
                .or_insert(0) += n;
        }
        for (i, n) in slice.f_tag.iter().enumerate() {
            f_tag[i] += n;
        }
        for (k, n) in slice.f_errclass {
            *f_errclass.entry(k).or_insert(0) += n;
        }
        for (i, n) in slice.counts.iter().enumerate() {
            counts[i] += n;
        }
        keyed.extend(slice.keyed);
    }
    let [n_all, n_active, n_trk_err, n_err, n_pinned, n_uncat, n_untagged, n_no_tracker, n_check_waiting] =
        counts;

    let filtered = keyed.len();
    let scan_done = started.elapsed();

    let cmp = |a: &ListKey, b: &ListKey| {
        let ord = if textual {
            a.0.cmp(&b.0)
        } else {
            a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)
        };
        let ord = if asc { ord } else { ord.reverse() };
        // Tie-break on the raw hash bytes: same total order as the hex string
        // the client uses, without building one per comparison -- and carried
        // in the key, because reaching into the torrent for it was a cache miss
        // per comparison, and a sort by tracker over a million rows is almost
        // all ties.
        ord.then_with(|| a.2.cmp(&b.2))
    };

    // `fields=hash` answers the selection universe: every hash the filter
    // matches, with no rows built. Ctrl+A needs the whole set and none of its
    // contents, and shipping full rows for it would undo the paging.
    if param("fields") == "hash" {
        keyed.sort_by(cmp);
        let hashes: Vec<String> = keyed
            .iter()
            .map(|(_, _, hash, _)| typhon_engine::torrent::hex_encode(hash))
            .collect();
        return serde_json::json!({
            "total": total,
            "filtered": filtered,
            "hashes": hashes,
            // Which engine answered. The selection universe has to carry it:
            // the same hash may be held by two engines, and an action needs to
            // know which copy was selected.
            "engine": engine_id,
        });
    }

    // Only the page window has to be in order. Partitioning around its end is
    // O(N) and leaves everything past it unordered, which nobody reads.
    let end = offset.saturating_add(limit).min(keyed.len());
    if end < keyed.len() {
        keyed.select_nth_unstable_by(end, cmp);
    }
    let window = &mut keyed[..end];
    // And only the page itself has to be sorted: a second partition at the
    // offset leaves the rows before it unordered too. Page 1 200 of a million
    // sorted six hundred thousand rows to show five hundred.
    let start = offset.min(window.len());
    if start > 0 && start < window.len() {
        window.select_nth_unstable_by(start, cmp);
    }
    window[start..].sort_by(cmp);

    // Full rows for the page alone, and the only place the rich StoreFacts are
    // read: 500 indexed lookups instead of a walk of the whole session.
    let page: Vec<&std::sync::Arc<typhon_engine::torrent::meta::TorrentState>> = window[start..]
        .iter()
        .map(|(_, _, _, i)| &torrents[*i as usize])
        .collect();
    let page_hashes: Vec<String> = page
        .iter()
        .map(|t| typhon_engine::torrent::hex_encode(&t.info_hash))
        .collect();
    let rich = {
        let store = state.store.read().unwrap();
        store
            .facts_for_hashes(&page_hashes, engine_id)
            .unwrap_or_default()
    };
    let empty_facts = crate::row::StoreFacts::default();
    let agent = local_agent(engine_id);
    let rows: Vec<serde_json::Value> = page
        .iter()
        .map(|t| {
            let raw = typhon_engine::rpc::dispatch::torrent_to_json(t);
            let hash = raw.get("info_hash").and_then(|v| v.as_str()).unwrap_or("");
            let mut row = crate::row::build(&raw, rich.get(hash).unwrap_or(&empty_facts), &agent);
            with_link_columns(&mut row, link_summary.get(&t.info_hash));
            row
        })
        .collect();

    tracing::debug!(
        target: "hydranos::page",
        engine = engine_id,
        total,
        filtered,
        lock_wait_ms = lock_wait.as_millis() as u64,
        facts_ms = (facts_done - lock_wait).as_millis() as u64,
        scan_ms = (scan_done - facts_done).as_millis() as u64,
        rest_ms = (started.elapsed() - scan_done).as_millis() as u64,
        "list page"
    );
    let facets = if want_facets {
        serde_json::json!({
            "all": n_all,
            "active": n_active,
            "tracker_error": n_trk_err,
            "torrent_error": n_err,
            "pinned": n_pinned,
            // Of `state.checking_files`, those waiting for their turn.
            "check_waiting": n_check_waiting,
            "uncategorized": n_uncat,
            "untagged": n_untagged,
            "no_tracker": n_no_tracker,
            "state": f_state,
            "category": f_cat
                .iter()
                .map(|(id, n)| (facts.category(*id).to_string(), *n))
                .collect::<std::collections::BTreeMap<String, i64>>(),
            "tracker": f_tracker,
            "error_class": f_errclass,
            "tag": facts
                .tags
                .iter()
                .enumerate()
                .filter(|(i, _)| f_tag[*i] > 0)
                .map(|(i, name)| (name.clone(), f_tag[i]))
                .collect::<std::collections::BTreeMap<String, i64>>(),
        })
    } else {
        serde_json::Value::Null
    };

    serde_json::json!({
        "total": total,
        "filtered": filtered,
        "offset": offset,
        "limit": limit,
        "rows": rows,
        "facets": facets,
    })
}

/// The hoard list's hardlink columns, on a page row.
///
/// Added here and not in `row::build`: that row is the 3.x key set, which the
/// qBittorrent shim, the stream and every other reader share, and a list
/// column has no business there. JSON null when never measured -- "0" would
/// claim that only the client holds the files.
///
/// `link_count` is the raw `nlink`, as a workflow condition reads it; the list
/// shows it minus one ("other names"), which is a display choice, not a fact.
fn with_link_columns(row: &mut serde_json::Value, cached: Option<crate::linkindex::Cached>) {
    let Some(obj) = row.as_object_mut() else {
        return;
    };
    obj.insert(
        "external_links".into(),
        cached.map_or(serde_json::Value::Null, |c| c.external_links.into()),
    );
    obj.insert(
        "link_count".into(),
        cached.map_or(serde_json::Value::Null, |c| c.link_count.into()),
    );
    obj.insert(
        "links_checked_at".into(),
        cached.map_or(serde_json::Value::Null, |c| c.measured_at.into()),
    );
}

/// Where a torrent with no hardlink measurement sorts: last, whichever the
/// direction. A sort by "Hardlinks" ascending is the search for torrents at 0,
/// and it must not open on a page of torrents nobody has looked at yet.
/// (Descending reverses the comparison, hence the sign.)
fn unmeasured_key(asc: bool) -> f64 {
    if asc {
        f64::INFINITY
    } else {
        f64::NEG_INFINITY
    }
}

/// The sort key of an emitted row, mirroring the one `engine_page_value` builds
/// over its own structs.
///
/// It has to mirror it exactly, because the merge below interleaves pages that
/// each node sorted for itself: a key that disagreed by one field would order
/// two nodes' rows differently from the way each ordered its own, and rows
/// would appear to jump between pages.
#[cfg(test)]
fn row_sort_key(row: &serde_json::Value, sort: &str) -> (String, f64) {
    row_sort_key_dir(row, sort, true)
}

/// `row_sort_key`, knowing the direction: an unmeasured hardlink count sorts
/// last both ways, as it does on the local path.
fn row_sort_key_dir(row: &serde_json::Value, sort: &str, asc: bool) -> (String, f64) {
    let s = |k: &str| row.get(k).and_then(|v| v.as_str()).unwrap_or_default();
    let n = |k: &str| row.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
    match sort {
        "name" => (s("name").to_lowercase(), 0.0),
        "state" => {
            let queued = row.get("check_queued").and_then(|v| v.as_bool()) == Some(true);
            let mut k = s("state").to_lowercase();
            if queued && k == "checking_files" {
                k.push('~');
            }
            (k, 0.0)
        }
        "tracker_host" => (s("tracker_host").to_lowercase(), 0.0),
        "category" => (s("category").to_lowercase(), 0.0),
        // A seeding torrent sorts as complete whatever its stored progress,
        // which is what the local path does when it builds its key.
        "progress" => (
            String::new(),
            if s("state") == "checking_files" {
                // The bar follows the check, a waiting one sits at 0.
                if row.get("check_queued").and_then(|v| v.as_bool()) == Some(true) {
                    0.0
                } else {
                    row.get("checking_progress")
                        .and_then(|v| v.as_f64())
                        .unwrap_or_else(|| n("progress"))
                }
            } else if s("state") == "seeding" {
                1.0
            } else {
                n("progress")
            },
        ),
        "total_size" | "ratio" | "upload_rate" | "download_rate" | "num_peers" | "total_upload"
        | "total_download" | "completed_time" | "seeding_time" => (String::new(), n(sort)),
        "external_links" | "link_count" | "links_checked_at" => (
            String::new(),
            row.get(sort)
                .and_then(|v| v.as_f64())
                .unwrap_or_else(|| unmeasured_key(asc)),
        ),
        _ => (String::new(), n("added_time")),
    }
}

/// Re-apply the error-class filter to pages that came back from other nodes.
///
/// A node older than the filter does not know the parameter and answers with
/// its whole catalogue -- measured against a 4.13 node, asking for
/// `error_class=dead` brought back its passkey failures and its timeouts too.
/// One pass over the rows already in hand makes the answer right whatever the
/// fleet is running.
///
/// `window` is `offset + limit`, the most rows any single node was asked for.
/// A node that answered with FEWER than that sent its whole filtered catalogue,
/// so its `filtered` count can be corrected exactly. A node that filled the
/// window is holding rows nobody has seen, and adjusting its count from the
/// visible ones would be a number that lies stably -- so it is left alone.
fn enforce_error_class(
    pages: &mut [serde_json::Value],
    inc: &[String],
    exc: &[String],
    window: usize,
) {
    if inc.is_empty() && exc.is_empty() {
        return;
    }
    for page in pages.iter_mut() {
        let Some(obj) = page.as_object_mut() else {
            continue;
        };
        let Some(rows) = obj.get_mut("rows").and_then(|r| r.as_array_mut()) else {
            continue;
        };
        let before = rows.len();
        rows.retain(|r| {
            let msg = r
                .get("tracker_error_msg")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let class = crate::errclass::classify(msg);
            (inc.is_empty() || inc.iter().any(|c| c == class)) && !exc.iter().any(|c| c == class)
        });
        let dropped = (before - rows.len()) as i64;
        if dropped > 0 && before < window {
            if let Some(f) = obj.get_mut("filtered") {
                *f = (f.as_i64().unwrap_or(0) - dropped).max(0).into();
            }
        }
    }
}

/// The row fields that hold free text. The UI escapes each of them.
const TEXT_ROW_FIELDS: &[&str] = &[
    "agent",
    "category",
    "engine_save_path",
    "info_hash",
    "name",
    "save_path",
    "torrent_error_msg",
    "tracker_error_class",
    "tracker_error_msg",
    "tracker_host",
    "tracker_message_class",
    "uploader",
];

/// Every `state` a row can carry (`row::derive_state` over
/// `dispatch::state_of`).
const ROW_STATES: &[&str] = &[
    "checking_files",
    "downloading",
    "error",
    "queued",
    "seed_only",
    "seeding",
    "stopped",
    "unknown",
];

/// A row from another node is untrusted JSON, so each field is held to its
/// type: text only where text is expected, a `state` only from the known ones
/// (else "unknown"), `tags` a list of strings. Any other field, one this build
/// does not know included, is a number, a boolean or null: a new field cannot
/// carry text to the page until it is listed above.
fn typed_row(mut row: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    if let Some(o) = row.as_object_mut() {
        for (key, v) in o.iter_mut() {
            match key.as_str() {
                "state" => {
                    if !v.as_str().is_some_and(|s| ROW_STATES.contains(&s)) {
                        *v = "unknown".into();
                    }
                }
                "tags" => match v {
                    Value::Array(tags) => tags.retain(Value::is_string),
                    _ => *v = Value::Null,
                },
                k if TEXT_ROW_FIELDS.contains(&k) => {
                    if !v.is_string() {
                        *v = Value::Null;
                    }
                }
                _ => {
                    if !(v.is_number() || v.is_boolean()) {
                        *v = Value::Null;
                    }
                }
            }
        }
    }
    row
}

/// Interleave pages that are each already sorted.
///
/// Every node sorts and pages its OWN catalogue; nothing ships a whole library
/// across the network. To answer "row 500 to 999 of the fleet" each node is
/// asked for its first `offset + limit` rows -- that is the most of any single
/// node that can appear in the window -- and the merge takes the slice.
fn merge_pages(
    pages: Vec<serde_json::Value>,
    sort: &str,
    asc: bool,
    offset: usize,
    limit: usize,
) -> serde_json::Value {
    let mut total = 0i64;
    let mut filtered = 0i64;
    let mut all: Vec<serde_json::Value> = Vec::new();
    let mut facets = FacetSum::default();
    for p in pages {
        total += p.get("total").and_then(|v| v.as_i64()).unwrap_or(0);
        filtered += p.get("filtered").and_then(|v| v.as_i64()).unwrap_or(0);
        facets.add(p.get("facets"));
        if let Some(rows) = p.get("rows").and_then(|v| v.as_array()) {
            all.extend(rows.iter().cloned().map(typed_row));
        }
    }

    let textual = matches!(sort, "name" | "state" | "tracker_host" | "category");
    all.sort_by(|a, b| {
        let (ka, na) = row_sort_key_dir(a, sort, asc);
        let (kb, nb) = row_sort_key_dir(b, sort, asc);
        let ord = if textual {
            ka.cmp(&kb)
        } else {
            na.partial_cmp(&nb).unwrap_or(std::cmp::Ordering::Equal)
        };
        let ord = if asc { ord } else { ord.reverse() };
        // Same tie-break as the single-node path, on the hex hash: without it
        // two rows that compare equal could swap between requests and the same
        // torrent would show up on two pages, or on none.
        ord.then_with(|| {
            let ha = a
                .get("info_hash")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let hb = b
                .get("info_hash")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            ha.cmp(hb)
        })
    });

    let rows: Vec<serde_json::Value> = all.into_iter().skip(offset).take(limit).collect();
    serde_json::json!({
        "total": total,
        "filtered": filtered,
        "offset": offset,
        "limit": limit,
        "rows": rows,
        "facets": facets.into_value(),
    })
}

/// The facet block of several nodes, added up.
///
/// This used to answer Null, on the reasoning that nodes need not share a
/// category or tag vocabulary. They need not -- but the UI reads the SAME
/// block for the state chip counts, so refusing to merge blanked every number
/// on the page the moment one node was enrolled: "All", "Seeding", "Tracker
/// Error" and the three facet families all went empty, on a fleet whose counts
/// were perfectly well defined. Silence is not the honest answer when the
/// question has one.
///
/// Differing vocabularies are not in fact a merge problem: the union of two
/// keyed counts is the answer. A category only one node knows appears with
/// that node's count, which is exactly what it holds.
#[derive(Default)]
struct FacetSum {
    seen: bool,
    scalars: std::collections::BTreeMap<String, i64>,
    maps: std::collections::BTreeMap<String, std::collections::BTreeMap<String, i64>>,
}

impl FacetSum {
    fn add(&mut self, facets: Option<&serde_json::Value>) {
        let Some(obj) = facets.and_then(|f| f.as_object()) else {
            return;
        };
        self.seen = true;
        for (key, value) in obj {
            match value {
                serde_json::Value::Object(inner) => {
                    let bucket = self.maps.entry(key.clone()).or_default();
                    for (name, n) in inner {
                        *bucket.entry(name.clone()).or_insert(0) += n.as_i64().unwrap_or(0);
                    }
                }
                _ => {
                    *self.scalars.entry(key.clone()).or_insert(0) += value.as_i64().unwrap_or(0);
                }
            }
        }
    }

    /// Null when NO node answered with facets -- the caller did not ask for
    /// them, or every node is too old to send them. Zero is a different claim
    /// from "not counted", and the UI relies on the difference to decide
    /// whether to draw chips at all.
    fn into_value(self) -> serde_json::Value {
        if !self.seen {
            return serde_json::Value::Null;
        }
        let mut out = serde_json::Map::new();
        for (k, v) in self.scalars {
            out.insert(k, v.into());
        }
        for (k, v) in self.maps {
            out.insert(
                k,
                serde_json::to_value(v).unwrap_or(serde_json::Value::Null),
            );
        }
        serde_json::Value::Object(out)
    }
}

/// Replace `offset` and `limit` in a query string, keeping everything else.
fn with_window(query: &str, offset: usize, limit: usize) -> String {
    let mut parts: Vec<String> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .filter(|p| {
            let k = p.split('=').next().unwrap_or("");
            k != "offset" && k != "limit"
        })
        .map(|p| p.to_string())
        .collect();
    parts.push(format!("offset={offset}"));
    parts.push(format!("limit={limit}"));
    parts.join("&")
}

/// One engine's page across the whole fleet.
///
/// With no nodes declared this is exactly the single-node path and costs
/// nothing extra -- the common case must not pay for a feature it does not use.
pub(crate) async fn fleet_page(
    state: &AppState,
    engine_id: &str,
    query: &str,
) -> serde_json::Value {
    // A named local engine is a scoped view, including its Ctrl+A universe.
    // Unknown or wrong-role ids must never silently broaden the selection.
    if let Some(selected) = query_param(query, "local_engine").filter(|s| !s.is_empty()) {
        let role = state
            .engines
            .engines()
            .iter()
            .find(|e| e.id == engine_id)
            .map(|e| e.role.as_str())
            .unwrap_or(engine_id);
        if state
            .engines
            .engines()
            .iter()
            .any(|e| e.id == selected && e.role == role)
        {
            return engine_page_value(state, &selected, query).await;
        }
        return serde_json::json!({"total":0,"filtered":0,"rows":[],"hashes":[],"copies":[],"facets":{}});
    }
    // Every declared node, for the labels (an action is resolved against all of
    // them); only the enabled ones are asked.
    let declared: Vec<crate::store::Node> = {
        let store = state.store.lock().unwrap();
        store.nodes().unwrap_or_default()
    };
    let nodes: Vec<&crate::store::Node> = declared.iter().filter(|n| n.enabled).collect();

    // `fields=hash` answers the SELECTION universe, not a page, and merging it
    // would mean pulling every matching hash off every node just to hand the
    // browser a set it can only act on one node at a time anyway. Selecting
    // across the fleet is a feature of its own; until it exists, Ctrl+A means
    // "everything here".
    // Every LOCAL engine playing this role, not just the one whose id matches.
    // A node running `hoard` and `vpn1` seeds hoard content from both, and a
    // page bound to the id showed only half of it -- the vpn1 copy existed,
    // seeded, and was invisible.
    //
    // Role-mates are merged exactly like remote nodes rather than folded into
    // `engine_page_value`: that function is the tightest path in the build, and
    // reusing the merge keeps one set of sorting and paging rules instead of
    // two that would drift.
    let local_ids: Vec<String> = {
        let role = state
            .engines
            .engines()
            .iter()
            .find(|e| e.id == engine_id)
            .map(|e| e.role.clone())
            .unwrap_or_else(|| engine_id.to_string());
        state
            .engines
            .engines()
            .iter()
            .filter(|e| e.id == engine_id || e.role == role)
            .map(|e| e.id.clone())
            .collect()
    };

    if nodes.is_empty() && local_ids.len() <= 1 {
        return engine_page_value(state, engine_id, query).await;
    }
    // The selection universe, gathered across every engine of this role.
    //
    // Returned as (hash, agent) PAIRS as well as the flat hash list 3.x
    // published: with a torrent held by two engines the hash alone does not say
    // which copy was selected, and an action on the wrong one is invisible
    // until something is paused or deleted that should not have been.
    if query_param(query, "fields").as_deref() == Some("hash") {
        if local_ids.len() <= 1 && nodes.is_empty() {
            return engine_page_value(state, engine_id, query).await;
        }
        let mut hashes: Vec<serde_json::Value> = Vec::new();
        let mut copies: Vec<serde_json::Value> = Vec::new();
        let (mut total, mut filtered) = (0i64, 0i64);
        for id in &local_ids {
            let page = engine_page_value(state, id, query).await;
            total += page.get("total").and_then(|v| v.as_i64()).unwrap_or(0);
            filtered += page.get("filtered").and_then(|v| v.as_i64()).unwrap_or(0);
            if let Some(hs) = page.get("hashes").and_then(|v| v.as_array()) {
                for h in hs {
                    if let Some(hs) = h.as_str() {
                        copies
                            .push(serde_json::json!({"hash": hs, "agent": format!("local-{id}")}));
                    }
                    hashes.push(h.clone());
                }
            }
        }

        // The fleet's share of the selection universe. A node answers with its
        // OWN engines' labels (`local-<engine>`), so the prefix is swapped for
        // the node's name -- the same rewrite the row merge does, and for the
        // same reason: an action has to reach the copy that was selected.
        let remote_sets = futures::future::join_all(nodes.iter().map(|n| {
            let (url, key, name) = (n.url.clone(), n.api_key.clone(), n.name.clone());
            let path = format!("api/{engine_id}/page?{query}");
            async move {
                let set = crate::nodes::selection_of(&url, &key, &path).await?;
                Some((name, set))
            }
        }))
        .await;
        for (name, set) in remote_sets.into_iter().flatten() {
            total += set.total;
            filtered += set.filtered;
            for (hash, agent) in set.copies {
                // An older node answers the flat shape only; its engine is the
                // one we asked for.
                let engine = match agent.as_deref() {
                    Some(a) => a.strip_prefix("local-").unwrap_or(a),
                    None => engine_id,
                };
                let label = crate::selection::remote_label(&declared, &name, Some(engine));
                copies.push(serde_json::json!({"hash": hash, "agent": label}));
                hashes.push(serde_json::Value::String(hash));
            }
        }

        return serde_json::json!({
            "total": total, "filtered": filtered, "hashes": hashes, "copies": copies,
        });
    }

    let offset = query_param(query, "offset")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = query_param(query, "limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(500)
        .clamp(1, 5000);
    let sort = query_param(query, "sort").unwrap_or_else(|| "added_time".into());
    let asc = query_param(query, "order").as_deref() == Some("asc");

    let need = offset + limit;
    let windowed = with_window(query, 0, need);

    let mut pages: Vec<serde_json::Value> = Vec::new();
    for id in &local_ids {
        pages.push(engine_page_value(state, id, &windowed).await);
    }
    let remote = futures::future::join_all(nodes.iter().map(|n| {
        let (url, key, name) = (n.url.clone(), n.api_key.clone(), n.name.clone());
        let path = format!("api/{engine_id}/page?{windowed}");
        let declared = &declared;
        async move {
            match crate::nodes::forward(&url, &key, reqwest::Method::GET, &path, Vec::new()).await {
                Ok((status, body, _)) if status.is_success() => {
                    let mut v: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                    // Tag every row with the node it lives on. The front already
                    // reads `agent` to decide where an action must be sent, so a
                    // remote row that claimed to be local would be acted on here.
                    if let Some(rows) = v.get_mut("rows").and_then(|r| r.as_array_mut()) {
                        for row in rows.iter_mut() {
                            if let Some(o) = row.as_object_mut() {
                                // `<node>-<engine>`, not just `<node>`: a torrent
                                // always lives in an ENGINE, and a remote one is
                                // no different -- the node only says where that
                                // engine runs. The remote row already names its
                                // own engine as `local-<engine>`; swapping the
                                // prefix keeps both halves of the answer.
                                let here =
                                    o.get("agent").and_then(|a| a.as_str()).unwrap_or("local");
                                let engine = here.strip_prefix("local-").unwrap_or(here);
                                let engine =
                                    (engine != "local" && !engine.is_empty()).then_some(engine);
                                let label = crate::selection::remote_label(declared, &name, engine);
                                o.insert("agent".into(), serde_json::Value::String(label));
                            }
                        }
                    }
                    v
                }
                // A node that is down contributes nothing. Failing the whole
                // page instead would make one unreachable node hide a library
                // that is sitting right here.
                _ => serde_json::Value::Null,
            }
        }
    }))
    .await;

    pages.extend(remote.into_iter().filter(|v| !v.is_null()));
    // A node older than this filter does not know the parameter and answers
    // with its whole catalogue. Measured against a 4.13 node: asking for
    // error_class=dead brought back its passkey failures and its timeouts too.
    // Re-applying the filter here costs one pass over the rows already in hand
    // and makes the answer right whatever the fleet is running.
    let err_inc: Vec<String> = query_param(query, "error_class")
        .map(|v| {
            v.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let err_exc: Vec<String> = query_param(query, "error_class_not")
        .map(|v| {
            v.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();
    enforce_error_class(&mut pages, &err_inc, &err_exc, offset + limit);
    merge_pages(pages, &sort, asc, offset, limit)
}

async fn get_engine_page(state: &AppState, engine_id: &str, query: &str) -> Response {
    Json(fleet_page(state, engine_id, query).await).into_response()
}

async fn get_hoard_page(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    // Someone is looking at Hoard: keep the shared chip count alive.
    chips_wanted(&state);
    get_engine_page(&state, "hoard", &query).await
}

async fn get_race_page(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    get_engine_page(&state, "race", &query).await
}

async fn get_race_torrents(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    // Every engine with the race role, as the Race tab means: 4.3 listed the
    // engine named "race" only, and an extra race engine's torrents appeared
    // in no list at all.
    let ids: Vec<String> = state
        .engines
        .engines()
        .iter()
        .filter(|e| e.role == "race")
        .map(|e| e.id.clone())
        .collect();
    Json(list_rows_of(&state, &ids, &query).await).into_response()
}

/// The query without the caller's `offset`/`limit`. `query_param` reads the
/// first one, so a sent `offset` won over the one `list_rows` appends: every
/// page was the same page, and a filter matching 5000 rows or more looped
/// forever.
fn without_paging(query: &str) -> String {
    query
        .split('&')
        .filter(|p| !matches!(p.split_once('=').map_or(*p, |(k, _)| k), "offset" | "limit"))
        .collect::<Vec<_>>()
        .join("&")
}

/// The `limit` a list route was asked for, when it is a number. Absent or
/// not a number, the list stays unpaged, as it always was.
fn list_limit(query: &str) -> Option<usize> {
    query_param(query, "limit").and_then(|v| v.parse::<usize>().ok())
}

/// `list_rows` over several engines as one list. With a `limit`, each engine
/// gives its first `offset + limit` rows in the page order and `merge_pages`
/// cuts the window from their union, as the page route does across engines.
/// Without one, the lists are joined engine by engine.
async fn list_rows_of(state: &AppState, ids: &[String], query: &str) -> Vec<serde_json::Value> {
    if let (Some(limit), true) = (list_limit(query), ids.len() > 1) {
        let limit = limit.clamp(1, 5000);
        let offset = query_param(query, "offset")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        let head = with_window(query, 0, offset + limit);
        let mut pages = Vec::new();
        for id in ids {
            pages.push(engine_page_value(state, id, &head).await);
        }
        let sort = query_param(query, "sort").unwrap_or_else(|| "added_time".into());
        let asc = query_param(query, "order").as_deref() == Some("asc");
        let merged = merge_pages(pages, &sort, asc, offset, limit);
        return merged["rows"].as_array().cloned().unwrap_or_default();
    }
    let mut rows = Vec::new();
    for id in ids {
        rows.extend(list_rows(state, id, query).await);
    }
    rows
}

/// How many requests build a whole engine's list at once: the native lists
/// without a `limit`, and the shim's `torrents/info` and `sync/maindata`.
static UNPAGED_LISTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

/// A list route's rows: the page filters applied when the query has any.
/// 4.3 ignored every filter on these routes and returned the whole engine.
///
/// With a `limit`, the rows are the window `offset`/`limit` of the page route
/// (`engine_page_value`: filtered, sorted by `sort`/`order`, newest first by
/// default), so only that window is built and serialized. Without one the
/// whole list comes back, as before.
async fn list_rows(state: &AppState, engine_id: &str, query: &str) -> Vec<serde_json::Value> {
    if list_limit(query).is_some() {
        let v = engine_page_value(state, engine_id, query).await;
        return v["rows"].as_array().cloned().unwrap_or_default();
    }
    // The whole list is built in memory below, and each request builds its
    // own: at a large library that is hundreds of megabytes a request. Two at
    // a time; the others wait their turn and are all answered.
    let _slot = UNPAGED_LISTS.acquire().await.ok();
    let filtered = crate::selection::FILTER_KEYS
        .iter()
        .any(|k| query_param(query, k).is_some_and(|v| !v.is_empty()));
    if !filtered {
        return engine_rows(state, engine_id);
    }
    let query = without_paging(query);
    let mut out = Vec::new();
    let mut offset = 0usize;
    loop {
        let q = format!("{query}&offset={offset}&limit=5000");
        let v = engine_page_value(state, engine_id, &q).await;
        let rows = v["rows"].as_array().cloned().unwrap_or_default();
        let n = rows.len();
        out.extend(rows);
        if n < 5000 {
            break;
        }
        offset += n;
    }
    out
}

async fn get_hoard_torrents(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    Json(list_rows(&state, "hoard", &query).await).into_response()
}

// ---------------------------------------------------------------------------
// Totals, tags, per-engine settings
// ---------------------------------------------------------------------------

/// Lifetime transfer figures.
///
/// baseline = what the store carries over from before the running engines
/// started; session = what those engines account for right now; global = the
/// sum. Verified against 3.x to the byte on a real library: baseline + session
/// equals global on both axes.
async fn get_baseline(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let (base_up, base_down) = {
        let store = state.store.lock().unwrap();
        store.counter("global")
    };
    let ((total_up, total_down), (session_up, session_down), _) = session_and_day(&state);

    Json(serde_json::json!({
        "baseline_uploaded": base_up,
        "baseline_downloaded": base_down,
        "session_uploaded": session_up,
        "session_downloaded": session_down,
        // The global is the stored baseline plus the LIFETIME totals, not the
        // session delta: subtracting this boot's mark here would erase every
        // byte moved before the last restart.
        "global_uploaded": base_up + total_up,
        "global_downloaded": base_down + total_down,
    }))
    .into_response()
}

/// Every tag in use, sorted and deduplicated.
async fn get_tags(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let tags = {
        let store = state.store.read().unwrap();
        store.tags_of_session("hoard").unwrap_or_default()
    };
    Json(tags).into_response()
}

/// Measure the exits again when a GET carries `?refresh=1`.
///
/// Not for another site's page: a link to here takes the session cookie with
/// it, and the browser says where it came from. A caller showing the key is not
/// such a link, and the gap in `netprobe::refresh` holds for everyone, the
/// browsers that say nothing (plain HTTP) included.
async fn refresh_exits(state: &AppState, headers: &HeaderMap, query: &str) {
    if query_param(query, "refresh").as_deref() != Some("1") {
        return;
    }
    let cross_site = headers
        .get("sec-fetch-site")
        .is_some_and(|v| v == "cross-site");
    if cross_site && !key_authorised(state, headers, query) {
        return;
    }
    crate::netprobe::refresh(
        &state.exit_refresh,
        &state.engines,
        &state.net_engines,
        &state.public_ip,
        &crate::netprobe::Probe::from_config(&state.cfg()),
    )
    .await;
}

/// The public addresses this node believes it has.
///
/// Both are empty until an echo lookup succeeds, and an instance with no route
/// out -- the parity bench, or a tunnel that is down -- reports empty rather
/// than failing. Publishing a stale address would be worse than publishing
/// none: it is the field an operator checks to confirm the VPN is holding.
async fn get_public_ip(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    refresh_exits(&state, &headers, &query).await;
    let cache = state.public_ip.lock().await;
    let mut out = serde_json::json!({"ip": cache.0.clone(), "ip_v6": cache.1.clone()});
    if !cfg.daemon.exit_probe_enabled() {
        // Said, not left blank: an empty address reads as "lookup failed".
        out["exit_probe"] = "off".into();
        out["detail"] = "exit address unknown: [daemon] exit_probe = false".into();
    }
    Json(out).into_response()
}

/// Live session settings of one engine.
async fn get_race_settings(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    Json(serde_json::json!({
        "listen_port": cfg.race.listen_port,
        "max_connections": cfg.race.max_connections,
        // Bytes/s as configured, 0 = unlimited. Was a constant 0.
        "upload_rate_limit": cfg.race.upload_rate_limit.max(0),
        "download_rate_limit": cfg.race.download_rate_limit.max(0),
    }))
    .into_response()
}

/// Header figures for the hoard engine.
async fn get_hoard_stats(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    Json(hoard_stats_value(&state)).into_response()
}

/// Hot engines added at runtime. The two built-in engines are NOT listed here:
/// 3.x answers an empty list on a node that has only race and hoard, and a row
/// claiming otherwise sends per-engine actions at something nobody registered.
/// Every engine this node hosts.
///
/// Was a hardcoded `[]`, which made a node look like it ran nothing. It is the
/// one route that answers "what does this Hydra actually host", so the fleet
/// page needs it: `/api/status` names only `race` and `hoard`, and its shape
/// has to stay what 3.x published, so a third engine can never appear there.
///
/// Read from the running EngineHost rather than from the config: what is
/// listening is the answer, not what was asked for. An engine that failed to
/// come up would otherwise be reported as present.
async fn get_engines(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    Json(engine_payload(&state)).into_response()
}

/// What the Hoard strip needs from one engine beyond its `stats`, as the parts
/// of the figures that are not sums: a client adds the parts over the engines
/// it shows and divides once. Every value is an atomic, a cache length or a
/// figure the 30 s pass keeps, so no catalogue walk happens here.
fn engine_figures(e: &crate::engines::Engine) -> serde_json::Value {
    let ratio = crate::benchsampler::latest_ratio_parts(&e.id);
    let share = crate::benchsampler::latest_share_parts(&e.id);
    serde_json::json!({
        "announced": e.announce_cache.len(),
        "swarm_leechers": e.announce_cache.swarm_totals().1,
        "unseeded_peers": e
            .manager
            .cached_unseeded_peers
            .load(std::sync::atomic::Ordering::Relaxed),
        "grabbed": e.manager.added_this_session(),
        "ratio_uploaded": ratio.map(|p| p.0),
        "ratio_base": ratio.map(|p| p.1),
        "share_sum": crate::row::num_json(share.map_or(0.0, |p| p.0)),
        "share_count": share.map_or(0, |p| p.1),
    })
}

/// One card per engine, for `/api/engines` and for the status frame, so the
/// Overview and the Performance cards follow the stream instead of polling.
fn engine_payload(state: &AppState) -> Vec<serde_json::Value> {
    let stats = crate::obs::engine_stats(&state.engines);
    let cfg = state.cfg();
    state
        .engines
        .engines()
        .iter()
        .zip(&stats)
        .map(|(e, s)| {
            serde_json::json!({
                "id": e.id,
                "default_save_path": cfg.engine_default_save_path(&e.id),
                "role": e.role,
                "listen_port": e.listen_port,
                "bind_interface": e.bind_interface,
                "network": if e.swarm_network_i2p { "i2p" } else { "standard" },
                "i2p_sam": e.session.i2p_sam,
                "i2p_connected": e.engine_config.get().and_then(|c| c.i2p_session.as_ref()).is_some_and(|s| !s.stopped()),
                "enable_ipv6": e.enable_ipv6,
                "start_paused": e.start_paused,
                // What the socket did, not what the config asked for.
                "listening": e.listening.load(std::sync::atomic::Ordering::Relaxed),
                "torrents": e.manager.len(),
                // Live figures, so the Overview can draw a card for every
                // engine and not only the two it knew by name.
                "stats": s,
                // All time, over the torrents it holds (`latest_ratio`).
                "ratio": crate::benchsampler::latest_ratio(&e.id),
                "figures": engine_figures(e),
            })
        })
        .collect()
}

/// What one engine holds, for the spread of a category on ANOTHER node (and
/// for this one): `{"engine","torrents","bytes","free_bytes"}`.
///
/// `?category=` names the category whose folder the free space is read at: the
/// folder is this node's own, which is why the asking node sends a name and not
/// a path. `free_bytes` is null when there is no such category here or the
/// filesystem would not answer. Read-only, authenticated like every route.
async fn get_engine_measure(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    if state.engines.get(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("no engine {id}")})),
        )
            .into_response();
    }
    let category = query_param(&query, "category").unwrap_or_default();
    let path = categories_map(&state)
        .get(&category)
        .map(|c| c.save_path.clone())
        .unwrap_or_default();
    let (st, eid) = (state.clone(), id.clone());
    // Walks the engine's torrents and asks the filesystem: off the runtime.
    let m = tokio::task::spawn_blocking(move || crate::spread::measure_local(&st, &eid, &path))
        .await
        .ok()
        .flatten();
    match m {
        Some(m) => Json(serde_json::json!({
            "engine": id,
            "torrents": m.torrents,
            "bytes": m.bytes,
            "free_bytes": m.free,
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("no engine {id}")})),
        )
            .into_response(),
    }
}

/// Every place a category's `targets` may name: the engines here and the
/// engines of the nodes, in the exact strings `targets` takes.
///
/// `{"targets":[{"target":"vpn1","engine":"vpn1","node":null,"role":"race"},
/// {"target":"nas:vpn1","engine":"vpn1","node":"nas","role":"race"}],
/// "unreachable":[{"node","error"}]}`. A node that did not answer is listed
/// under `unreachable` and offers no target: its engines are unknown, and
/// offering names that might not exist would be guessing. Nodes are asked
/// concurrently, so several dead ones cost one timeout.
async fn get_category_targets(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let mut targets: Vec<serde_json::Value> = state
        .engines
        .engines()
        .iter()
        .map(|e| {
            serde_json::json!({
                "target": e.id, "engine": e.id, "node": null, "role": e.role,
            })
        })
        .collect();
    let nodes: Vec<crate::store::Node> = {
        let store = state.store.lock().unwrap();
        store.nodes().unwrap_or_default()
    }
    .into_iter()
    .filter(|n| n.enabled)
    .collect();
    let answers = futures::future::join_all(nodes.iter().map(crate::spread::node_engines)).await;
    let mut unreachable: Vec<serde_json::Value> = Vec::new();
    for (n, answer) in nodes.iter().zip(answers) {
        match answer {
            Ok(list) => {
                for (engine, role) in list {
                    targets.push(serde_json::json!({
                        "target": format!("{}:{engine}", n.name),
                        "engine": engine,
                        "node": n.name,
                        "role": role,
                    }));
                }
            }
            Err(error) => unreachable.push(serde_json::json!({"node": n.name, "error": error})),
        }
    }
    Json(serde_json::json!({"targets": targets, "unreachable": unreachable})).into_response()
}

// ---------------------------------------------------------------------------
// Small listings and per-subsystem status
// ---------------------------------------------------------------------------

/// Free-space figures for a path, from statvfs.
#[cfg(test)]
fn disk_usage(path: &str) -> (i64, i64, f64) {
    let Some((_, total, free)) = crate::platform::usage(std::path::Path::new(path)) else {
        return (0, 0, 0.0);
    };
    panel_figures(total, free)
}

/// The panel's arithmetic on one stat's `total` and `available`, apart from
/// the stat itself so a test can compare it with the drain's figure taken
/// from the very same reading.
#[cfg(test)]
fn panel_figures(total: u64, free: u64) -> (i64, i64, f64) {
    let (total, free) = (total as i64, free as i64);
    // ⚠ Kept as total-minus-available, which is what 3.x published on this
    // endpoint. platform::usage also returns a "used" that excludes reserved
    // blocks; swapping to it here would move a number the UI has always shown.
    let used = total - free;
    // One decimal, as 3.x publishes it.
    let pct = if total > 0 {
        ((used as f64 / total as f64) * 1000.0).round() / 10.0
    } else {
        0.0
    };
    (total, used, pct)
}

/// Filesystems used by categories or configured download roots.
/// Physical figures, independent of race drain quotas. No request-supplied path.
async fn get_storage_volumes(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let mut paths: std::collections::BTreeSet<std::path::PathBuf> = state
        .cfg()
        .daemon
        .download_roots
        .iter()
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from)
        .collect();
    let roots = paths.clone();
    let categories = categories_map(&state);
    let mut roles =
        std::collections::BTreeMap::<std::path::PathBuf, std::collections::BTreeSet<String>>::new();
    for category in categories.values().filter(|c| !c.save_path.is_empty()) {
        let path = std::path::PathBuf::from(&category.save_path);
        paths.insert(path.clone());
        roles.entry(path).or_default().insert(
            if category.mode.trim().eq_ignore_ascii_case("hoard") {
                "hoard"
            } else {
                "race"
            }
            .into(),
        );
    }
    let readings = futures::future::join_all(paths.into_iter().map(|path| async {
        let reading = cached_storage_probe(path.clone()).await;
        (path, reading)
    }))
    .await;
    Json(serde_json::json!({"volumes": storage_volume_figures(readings, &roots, &roles)}))
        .into_response()
}

#[derive(Clone, Debug)]
enum StorageReading {
    Missing,
    Unavailable,
    Available(u64, (u64, u64, u64)),
}

// Both metadata and statfs may block on a disconnected mount. Keep every
// filesystem operation inside the bounded probe, never on a request worker.
fn measure_storage_path(path: &std::path::Path) -> StorageReading {
    match std::fs::metadata(path) {
        Ok(meta) if !meta.is_dir() => return StorageReading::Missing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return StorageReading::Missing
        }
        Err(_) => return StorageReading::Unavailable,
        _ => {}
    }
    // Exact paths only. An existing empty mountpoint after unmount still
    // reports its parent filesystem; detecting that requires a mount registry.
    match crate::platform::volume_id(path).zip(crate::platform::usage(path)) {
        Some((id, figures)) => StorageReading::Available(id, figures),
        None => StorageReading::Unavailable,
    }
}

type StorageProbeCell = Arc<tokio::sync::OnceCell<(std::time::Instant, StorageReading)>>;

// A probe key is an identifier, never a filesystem path to access. Keep the
// original OS path intact while separating UI probes from engine resume probes.
fn storage_probe_key(path: &std::path::Path) -> std::path::PathBuf {
    let mut key = std::ffi::OsString::from("storage-volumes:");
    key.push(path.as_os_str());
    key.into()
}

async fn cached_storage_probe(path: std::path::PathBuf) -> StorageReading {
    storage_probe_with(path, |path| {
        typhon_engine::torrent::volume::probe(storage_probe_key(&path), move || {
            measure_storage_path(&path)
        })
        .unwrap_or(StorageReading::Unavailable)
    })
    .await
}

// A per-path single-flight cache shares pending and completed probes across
// requests. The underlying volume probe also bounds stuck OS threads by path.
async fn storage_probe_with(
    path: std::path::PathBuf,
    measure: impl FnOnce(std::path::PathBuf) -> StorageReading + Send + 'static,
) -> StorageReading {
    static CACHE: std::sync::LazyLock<
        std::sync::Mutex<std::collections::BTreeMap<std::path::PathBuf, StorageProbeCell>>,
    > = std::sync::LazyLock::new(Default::default);
    let cell = {
        let mut cache = CACHE.lock().unwrap();
        cache.retain(|_, cell| {
            cell.get()
                .is_none_or(|(at, _)| at.elapsed() < std::time::Duration::from_secs(5))
        });
        cache.entry(path.clone()).or_default().clone()
    };
    cell.get_or_init(|| async move {
        let reading = tokio::task::spawn_blocking(move || measure(path))
            .await
            .unwrap_or(StorageReading::Unavailable);
        (std::time::Instant::now(), reading)
    })
    .await
    .1
    .clone()
}

fn storage_volume_figures(
    readings: Vec<(std::path::PathBuf, StorageReading)>,
    roots: &std::collections::BTreeSet<std::path::PathBuf>,
    roles: &std::collections::BTreeMap<std::path::PathBuf, std::collections::BTreeSet<String>>,
) -> Vec<serde_json::Value> {
    let mut volumes = std::collections::BTreeMap::<u64, serde_json::Value>::new();
    let mut unavailable = Vec::new();
    for (path, reading) in readings {
        if matches!(reading, StorageReading::Missing) && !roots.contains(&path) {
            continue;
        }
        let StorageReading::Available(id, (used, total, free)) = reading else {
            let mut folders = serde_json::Map::new();
            for role in roles.get(&path).into_iter().flatten() {
                folders.insert(role.clone(), serde_json::json!([path]));
            }
            unavailable.push(serde_json::json!({"paths": [path], "available": false,
                "folders": folders,
                "roles": roles.get(&path).cloned().unwrap_or_default()}));
            continue;
        };
        let entry = volumes.entry(id).or_insert_with(|| {
            serde_json::json!({"paths": [], "folders": {}, "roles": [], "available": true,
                "used": used, "total": total, "free": free})
        });
        entry["paths"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!(path));
        for role in roles.get(&path).into_iter().flatten() {
            let of_role = entry["folders"]
                .as_object_mut()
                .unwrap()
                .entry(role.clone())
                .or_insert_with(|| serde_json::json!([]));
            of_role
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!(path));
        }
        let mut merged: std::collections::BTreeSet<String> =
            serde_json::from_value(entry["roles"].clone()).unwrap();
        merged.extend(roles.get(&path).into_iter().flatten().cloned());
        entry["roles"] = serde_json::json!(merged);
    }
    let mut out: Vec<_> = volumes.into_values().collect();
    out.extend(unavailable);
    out
}

/// Occupancy and policy of every volume that holds race data.
///
/// A list, not three scalars. The old shape described one global `race_path`,
/// which is exactly the assumption that made the drain act on the wrong disk.
async fn get_drain_status(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let d = &cfg.race_drain;
    // Merged by mount point. Two race engines on one SSD are two passes for the
    // drain -- each owns its own torrents -- but they are ONE disk to fill, and
    // showing the same disk twice would ask the operator to add up two cards to
    // know how full it is.
    let mut merged: std::collections::BTreeMap<String, (crate::volumes::Volume, Vec<String>)> =
        std::collections::BTreeMap::new();
    for engine in state.engines.engines().iter() {
        if engine.role != "race" {
            continue;
        }
        for v in crate::volumes::discover(&state, &engine.manager, d) {
            match merged.get_mut(&v.id) {
                Some((acc, engines)) => {
                    acc.merge_engine(&v);
                    engines.push(engine.id.clone());
                }
                None => {
                    merged.insert(v.id.clone(), (v, vec![engine.id.clone()]));
                }
            }
        }
    }
    let mut volumes = Vec::new();
    {
        for (_, (v, engines)) in merged {
            volumes.push(serde_json::json!({
                "id": v.id,
                "engines": engines,
                "total": v.total,
                "used": v.used,
                "free": v.free,
                "used_pct": crate::row::num_json(v.used_pct()),
                // What the panel needs to explain a drain that fired on a disk
                // the operator sees as half empty.
                "committed": v.committed,
                "alloc_pct": crate::row::num_json(v.alloc_pct()),
                "torrents": v.torrents,
                // total/used/free above are on the quota when one is set;
                // the disk under it is still shown, it is still a hard limit.
                "quota": v.quota,
                "basis": if v.quota.is_some() { "quota" } else { "disk" },
                "disk_total": v.disk_total,
                "disk_used": v.disk_used,
                "disk_free": v.disk_free,
                "enabled": v.policy.enabled,
                "high_watermark": v.policy.high,
                "low_watermark": v.policy.low,
                "inherited": v.policy.inherited,
                "trim_after_drain": crate::volumes::trim_enabled(&state, &v.id),
                "last_trim": crate::volumes::last_trim(&state, &v.id),
                // Why a TRIM would be refused before any drain tries one:
                // "no_cap" (no CAP_SYS_ADMIN), "unsupported", or null.
                "trim_blocked": crate::platform::trim_blocked().map(|b| b.code()),
            }));
        }
    }
    Json(serde_json::json!({
        "add_block_enabled": d.add_block_enabled,
        "check_interval": d.check_interval_seconds,
        "reserve_free_gb": d.reserve_free_gb,
        "default_enabled": d.enabled,
        "default_high_watermark": d.high_watermark_pct,
        "default_low_watermark": d.low_watermark_pct,
        "volumes": volumes,
    }))
    .into_response()
}

/// Set, or drop, one volume's own drain policy.
///
/// Stored beside the data rather than in `default.toml`: a threshold typed in
/// the panel applies on the next tick. The race panel used to need an
/// "Apply & restart" for this, which is half an action.
#[derive(serde::Deserialize)]
struct VolumePolicyBody {
    volume: String,
    #[serde(default)]
    inherit: bool,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    high_watermark: Option<i64>,
    #[serde(default)]
    low_watermark: Option<i64>,
    /// Declared capacity in GB (10^9, like `reserve_free_gb`); 0 drops it.
    /// Independent of `inherit`: the slot's size is not a drain rule.
    #[serde(default)]
    quota_gb: Option<f64>,
    /// TRIM the volume after a drain frees space on it. Independent of
    /// `inherit` too: whether the disk wants a discard is not a drain rule.
    #[serde(default)]
    trim_after_drain: Option<bool>,
}

async fn set_volume_policy(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    Json(body): Json<VolumePolicyBody>,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    if body.volume.is_empty() {
        return bad_request("volume is required");
    }
    let cfg = state.cfg();
    let mut trim = crate::volumes::trim_enabled(&state, &body.volume);
    if let Some(on) = body.trim_after_drain {
        if let Err(e) = crate::volumes::save_trim(&state, &body.volume, on) {
            return bad_request(&format!("could not save the trim setting: {e}"));
        }
        trim = on;
    }
    let only_trim = body.quota_gb.is_none()
        && !body.inherit
        && body.enabled.is_none()
        && body.high_watermark.is_none()
        && body.low_watermark.is_none();
    if body.trim_after_drain.is_some() && only_trim {
        return Json(serde_json::json!({"status": "ok", "trim_after_drain": trim})).into_response();
    }
    let mut quota = crate::volumes::quota_for(&state, &body.volume);
    if let Some(gb) = body.quota_gb {
        if !gb.is_finite() || gb < 0.0 {
            return bad_request("quota_gb is a size in GB, 0 to remove it");
        }
        quota = Some((gb * 1e9) as u64).filter(|q| *q > 0);
        if let Err(e) = crate::volumes::save_quota(&state, &body.volume, quota) {
            return bad_request(&format!("could not save the quota: {e}"));
        }
        // A quota alone must not turn the watermarks into an override: saving
        // the policy below would freeze today's defaults onto this volume.
        if !body.inherit
            && body.enabled.is_none()
            && body.high_watermark.is_none()
            && body.low_watermark.is_none()
        {
            return Json(
                serde_json::json!({"status": "ok", "quota": quota, "trim_after_drain": trim}),
            )
            .into_response();
        }
    }
    if body.inherit {
        if let Err(e) = crate::volumes::clear_policy(&state, &body.volume) {
            return bad_request(&format!("could not clear: {e}"));
        }
        return Json(serde_json::json!({"status": "ok", "inherited": true, "quota": quota, "trim_after_drain": trim})).into_response();
    }
    let mut p = match crate::volumes::policy_checked(&state, &body.volume, &cfg.race_drain) {
        Ok(p) => p,
        // All of it is replaced: what could not be read does not matter.
        Err(_)
            if body.enabled.is_some()
                && body.high_watermark.is_some()
                && body.low_watermark.is_some() =>
        {
            crate::volumes::Policy::global(&cfg.race_drain)
        }
        Err(e) => {
            return bad_request(&format!(
                "the policy saved for this volume cannot be read ({e}): send enabled, high_watermark and low_watermark together"
            ))
        }
    };
    if let Some(v) = body.enabled {
        p.enabled = v;
    }
    if let Some(v) = body.high_watermark {
        p.high = v;
    }
    if let Some(v) = body.low_watermark {
        p.low = v;
    }
    // A low above a high would drain forever: it can never reach its target.
    if p.low >= p.high {
        return bad_request("down to must be below start");
    }
    if p.high < 1 || p.high > 100 || p.low < 1 {
        return bad_request("watermarks are percentages");
    }
    if let Err(e) = crate::volumes::save_policy(&state, &body.volume, &p) {
        return bad_request(&format!("could not save: {e}"));
    }
    Json(serde_json::json!({
        "status": "ok",
        "enabled": p.enabled,
        "high_watermark": p.high,
        "low_watermark": p.low,
        "inherited": false,
        "quota": quota,
        "trim_after_drain": trim,
    }))
    .into_response()
}

// `empty_list_route!` stamped out handlers that always answered `[]`. Its last
// two users, `/api/agents/removed` and `/api/agents/torrents`, went with the
// rest of the 3.x agent API in 4.4 (see `agents_gone`).

/// Past drain passes, newest first.
///
/// WARNING Until 2026-09-13 this was `empty_list_route!`: the History button
/// opened on "No drains yet." however many had run. Nothing recorded them.
async fn get_drain_history(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let rows = {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.drain_history(50).unwrap_or_default()
    };
    Json(serde_json::Value::Array(rows)).into_response()
}

/// Graduations in flight, so a move that takes minutes is visible while it
/// happens rather than only in the logs.
///
/// Read from the jobs table, which is where `queue_graduation` puts them: the
/// drain charges its budget at QUEUE time, so a torrent can be counted as
/// graduated here long before its bytes have finished moving.
async fn get_drain_graduations(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let jobs = {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.list_jobs(200).unwrap_or_default()
    };
    let mut out = Vec::new();
    for j in jobs {
        if j.kind != "graduate" || (j.state != "running" && j.state != "queued") {
            continue;
        }
        let name = serde_json::from_str::<serde_json::Value>(&j.params)
            .ok()
            .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_string))
            .unwrap_or_default();
        let pct = if j.total_bytes > 0 {
            j.progress_bytes as f64 * 100.0 / j.total_bytes as f64
        } else {
            0.0
        };
        out.push(serde_json::json!({
            "info_hash": j.info_hash,
            "name": name,
            "state": j.state,
            "copied": j.progress_bytes,
            "total": j.total_bytes,
            "pct": crate::row::num_json(pct),
        }));
    }
    Json(serde_json::Value::Array(out)).into_response()
}
/// Labels the torrents wear that match no configured category, with what the
/// torrents wearing them do: how many, the engine role most of them run in,
/// and the save path most of them use -- what "Adopt" fills the form from.
/// 4.3 answered an empty list, so the Categories tab never showed one.
// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
async fn get_categories_orphans(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let configured = categories_map(&state);
    // Only the labels no category defines are read, and on the read-only
    // connection: a writer never waits on this.
    let usage = {
        let skip = configured.keys().cloned().collect();
        let store = state.store.read().unwrap_or_else(|e| e.into_inner());
        store.label_usage_except(&skip).unwrap_or_default()
    };
    let roles: std::collections::HashMap<String, String> = state
        .engines
        .engines()
        .iter()
        .map(|e| (e.id.clone(), e.role.clone()))
        .collect();
    // name -> (total, role -> n, save_path -> n)
    let mut by: std::collections::BTreeMap<
        String,
        (
            i64,
            std::collections::HashMap<String, i64>,
            std::collections::HashMap<String, i64>,
        ),
    > = Default::default();
    for (cat, session, path, n) in usage {
        if configured.contains_key(&cat) {
            continue;
        }
        let e = by.entry(cat).or_default();
        e.0 += n;
        *e.1.entry(roles.get(&session).cloned().unwrap_or_default())
            .or_default() += n;
        *e.2.entry(path).or_default() += n;
    }
    let top = |m: &std::collections::HashMap<String, i64>| {
        m.iter()
            .max_by_key(|(_, n)| **n)
            .map(|(k, _)| k.clone())
            .unwrap_or_default()
    };
    let out: Vec<serde_json::Value> = by
        .into_iter()
        .map(|(name, (total, modes, paths))| {
            serde_json::json!({"name": name, "torrents": total, "mode": top(&modes), "save_path": top(&paths)})
        })
        .collect();
    Json(out).into_response()
}

/// A category as the API receives it, checked: `mode` is `race` or `hoard`
/// in lower case. 4.3 stored whatever came, and any value other than exactly
/// "hoard" -- "Hoard" from a script, say -- routed the category to race.
/// One category's entry as stored, every field it has -- including the ones
/// `Category` does not model, which a merge must not drop.
fn stored_category(state: &AppState, name: &str) -> Option<serde_json::Value> {
    let cfg = state.cfg();
    let raw = {
        let store = state.store.lock().unwrap();
        store.meta_doc("categories")
    }
    .filter(|doc| !doc.is_empty())
    .or_else(|| {
        std::fs::read_to_string(std::path::Path::new(&cfg.daemon.data_dir).join("categories.json"))
            .ok()
    })?;
    let doc: serde_json::Value = serde_json::from_str(&raw).ok()?;
    doc.get(name).cloned()
}

/// Why a category may not take `new` as its save path, if it may not: the
/// folder has to lie under a download root (`pathroots`), so a category is no
/// way to widen what a caller may name. A path the category already has is not
/// asked again. Off the async runtime: it stats the disk.
pub(crate) async fn category_path_refusal(
    state: &AppState,
    new: &str,
    old: Option<&str>,
) -> Option<String> {
    let new = new.trim().to_string();
    if new.is_empty() || old.is_some_and(|o| o == new) {
        return None;
    }
    let st = state.clone();
    tokio::task::spawn_blocking(move || crate::pathroots::confine_save_path(&st, &new))
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
        .err()
}

/// The 403 a refused path answers, the same for every reason.
fn outside_roots_response(why: String) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({"error": why})),
    )
        .into_response()
}

fn checked_category(mut incoming: serde_json::Value) -> Result<serde_json::Value, String> {
    let obj = incoming
        .as_object_mut()
        .ok_or("the body must be a JSON object")?;
    // `null` is a field that is not set, whichever it is.
    obj.retain(|_, v| !v.is_null());
    let mode = match obj.get("mode") {
        None => "race".to_string(),
        Some(m) => m
            .as_str()
            .ok_or("mode must be race or hoard")?
            .trim()
            .to_ascii_lowercase(),
    };
    if mode != "race" && mode != "hoard" {
        return Err(format!("mode must be race or hoard, not {mode:?}"));
    }
    obj.insert("mode".into(), serde_json::Value::String(mode));

    // The spread keys (see `spread`). Read strictly: a value that does not mean
    // what its author thought -- a strategy name from 3.x, a reserve in a
    // string -- is refused here, not stored and ignored.
    match obj.get("targets") {
        None | Some(serde_json::Value::Null) => {
            obj.remove("targets");
        }
        Some(serde_json::Value::Array(a)) => {
            let mut out = Vec::with_capacity(a.len());
            for t in a {
                let t = t
                    .as_str()
                    .ok_or("targets must be a list of strings, like [\"vpn1\", \"nas:vpn1\"]")?
                    .trim();
                if t.is_empty() {
                    return Err("a target is empty".into());
                }
                out.push(serde_json::Value::String(t.to_string()));
            }
            if out.is_empty() {
                obj.remove("targets");
            } else {
                obj.insert("targets".into(), serde_json::Value::Array(out));
            }
        }
        Some(_) => {
            return Err("targets must be a list of strings, like [\"vpn1\", \"nas:vpn1\"]".into())
        }
    }
    match obj.get("spread") {
        None | Some(serde_json::Value::Null) => {
            obj.remove("spread");
        }
        Some(serde_json::Value::String(s)) if s.trim().is_empty() => {
            obj.remove("spread");
        }
        Some(serde_json::Value::String(s)) => {
            let Some(strategy) = crate::spread::Strategy::parse(s) else {
                return Err(format!(
                    "spread must be count, bytes, fill or free_space, not {s:?}"
                ));
            };
            let name = match strategy {
                crate::spread::Strategy::Count => "count",
                crate::spread::Strategy::Bytes => "bytes",
                crate::spread::Strategy::Fill => "fill",
                crate::spread::Strategy::FreeSpace => "free_space",
            };
            obj.insert("spread".into(), serde_json::Value::String(name.into()));
        }
        Some(_) => return Err("spread must be a string".into()),
    }
    match obj.get("reserve_bytes") {
        None | Some(serde_json::Value::Null) => {
            obj.remove("reserve_bytes");
        }
        Some(v) if v.as_u64() == Some(0) => {
            obj.remove("reserve_bytes");
        }
        Some(v) if v.as_u64().is_some() => {}
        Some(_) => return Err("reserve_bytes must be a whole number of bytes, 0 or more".into()),
    }
    match obj.get("seed_only") {
        None | Some(serde_json::Value::Null) | Some(serde_json::Value::Bool(false)) => {
            obj.remove("seed_only");
        }
        Some(serde_json::Value::Bool(true)) => {}
        Some(_) => return Err("seed_only must be true or false".into()),
    }
    match obj.get("skip_files") {
        None | Some(serde_json::Value::Null) => {
            obj.remove("skip_files");
        }
        Some(v) => {
            let rules: Vec<String> = serde_json::from_value(v.clone()).map_err(|_| {
                "skip_files must be a list of names, like [\"*sample*\", \"*.nfo\"]".to_string()
            })?;
            let rules = crate::skipfiles::clean_rules(&rules)?;
            if rules.is_empty() {
                obj.remove("skip_files");
            } else {
                obj.insert("skip_files".into(), serde_json::json!(rules));
            }
        }
    }
    // Every other field, by the type it is stored as: one that does not read
    // is refused here, not found out when the entry is written.
    if let Some(why) = obj.iter().find_map(|(k, v)| category_field_problem(k, v)) {
        return Err(why);
    }
    Ok(incoming)
}

/// Why `value` cannot be stored as the field `key` of a category, if it cannot.
/// A key that is not a field of the entry has no problem.
fn category_field_problem(key: &str, value: &serde_json::Value) -> Option<String> {
    let mut one = serde_json::Map::new();
    one.insert(key.to_string(), value.clone());
    serde_json::from_value::<StoredCategory>(serde_json::Value::Object(one))
        .err()
        .map(|e| format!("{key}: {e}"))
}

/// A category as it is written back. Every category is rewritten when one is
/// edited, so an entry with a field that does not read (an old or hand-edited
/// document) loses that field alone, not its folder and its mode with it.
fn stored_from(name: &str, body: serde_json::Value) -> StoredCategory {
    let serde_json::Value::Object(mut fields) = body else {
        return StoredCategory::default();
    };
    fields.retain(|k, v| match category_field_problem(k, v) {
        None => true,
        Some(why) => {
            tracing::warn!(category = name, "category field dropped, unreadable: {why}");
            false
        }
    });
    serde_json::from_value(serde_json::Value::Object(fields)).unwrap_or_default()
}

/// The targets a checked category document names.
fn category_targets(doc: &serde_json::Value) -> Vec<String> {
    doc.get("targets")
        .and_then(|t| t.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|t| t.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether the targets of `incoming` have to be looked up again: they are new,
/// or the mode they must agree with changed. A save that touches neither (a new
/// folder, say) does not depend on every node being up.
async fn targets_refusal(
    state: &AppState,
    stored: Option<&serde_json::Value>,
    incoming: &serde_json::Value,
) -> Option<String> {
    let targets = category_targets(incoming);
    if targets.is_empty() {
        return None;
    }
    let mode = |v: &serde_json::Value| {
        v.get("mode")
            .and_then(|m| m.as_str())
            .unwrap_or("race")
            .to_string()
    };
    if let Some(old) = stored {
        if category_targets(old) == targets && mode(old) == mode(incoming) {
            return None;
        }
    }
    crate::spread::validate_targets(state, &mode(incoming), &targets)
        .await
        .err()
}

async fn get_arr_cleanup_scan(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    // null, not []: 3.x marshals a nil slice here and clients read the count.
    Json(serde_json::json!({"candidates": serde_json::Value::Null, "count": 0})).into_response()
}

async fn get_hoard_pinned(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let pinned = {
        let store = state.store.read().unwrap();
        store.pinned("hoard").unwrap_or_default()
    };
    Json(serde_json::json!({"pinned": pinned})).into_response()
}

/// Download slot accounting.
///
/// A struct on the Go side, not a map: the key order below is its declaration
/// order and is deliberately NOT alphabetical.
#[derive(serde::Serialize)]
struct DownloadSlots {
    max_slots: i64,
    active_slots: i64,
    total_incomplete: i64,
    activity_demoted: i64,
    cooldown: i64,
    started: i64,
    stopped: i64,
}

async fn get_download_slots(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    Json(DownloadSlots {
        max_slots: cfg.hoard.active_downloads,
        active_slots: 0,
        total_incomplete: 0,
        activity_demoted: 0,
        cooldown: 0,
        started: 0,
        stopped: 0,
    })
    .into_response()
}

async fn get_qbit_import_status(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    match latest_import(&state) {
        Some((id, p)) => {
            let mut v = p.as_json();
            v["job_id"] = serde_json::json!(id);
            v["running"] = serde_json::json!(p.running());
            Json(v).into_response()
        }
        None => Json(serde_json::json!({"running": false})).into_response(),
    }
}

// --- qBittorrent shim ------------------------------------------------------
//
// This half is the one that breaks silently. The *arr stack, cross-seed and
// autobrr parse it and none of them report a mismatch: they just behave oddly.
// Field names are qBit's, camelCase included.

// ---------------------------------------------------------------------------
// Trackers, network mode, filesystem browsing, benchmark listings
// ---------------------------------------------------------------------------

/// One tracker as the Trackers tab shows it.
///
/// A struct on the Go side: the key order below is its declaration order, not
/// alphabetical.
#[derive(serde::Serialize)]
struct TrackerRow {
    host: String,
    torrents: i64,
    ok: bool,
    /// "ok" | "error" | "never". `ok` alone could not tell a tracker that
    /// failed from one nothing has spoken to yet, so every host the catalogue
    /// knew but had not announced to was painted red.
    status: &'static str,
    last_error: String,
    last_announce: String,
    announces: i64,
    errors: i64,
    passkey_set: bool,
    /// A passkey is set for this host but an announce found no place for it in
    /// a torrent's URL (see `policy::passkey_slot`): the override is not live
    /// for those torrents.
    passkey_unplaced: bool,
    ip_mode: String,
    /// Kept out of the tab by the operator. A view decision, not a mute:
    /// see Config::announce_hidden.
    hidden: bool,
    /// Acknowledged by the operator. `/api/announce/health` only says it of a
    /// host with a recent error, so an old acknowledgement was out of reach.
    muted: bool,
    /// Hours this tracker requires. -1 = nothing declared, 0 = declared as
    /// requiring nothing.
    min_seed_hours: i64,
    sources: Vec<String>,
    /// What this tracker last answered as `interval` (s), and when
    /// (`interval_seen_at`, epoch s). null until a response has been seen.
    interval_s: Option<u32>,
    /// Its `min interval` (s): 0 = the HTTP response carried none, null = no
    /// response yet or the last one was UDP (BEP 15 has no such field).
    min_interval_s: Option<u32>,
    /// Smallest and largest `interval` seen since start (it can vary by torrent).
    interval_min_s: Option<u32>,
    interval_max_s: Option<u32>,
    interval_seen_at: Option<i64>,
}

/// The zero time Go marshals for a tracker that has never answered.
const GO_ZERO_TIME: &str = "0001-01-01T00:00:00Z";

/// A wall-clock timestamp for something that happened `age` ago.
///
/// The announce cache times its entries with an Instant, which is monotonic
/// and has no epoch; the tab needs a date, so the age is subtracted from now.
fn iso8601_ago(age: std::time::Duration) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    crate::logbuf::rfc3339_at(now - age.as_secs() as i64)
}

async fn get_trackers(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();

    // A tracker belongs on this tab because torrents announce to it, and
    // separately because the operator declared a client identity for it. The
    // two sets are merged: listing only the declared ones showed a single row
    // on a node announcing to several trackers.
    let mut observed: std::collections::HashMap<String, (i64, std::time::Duration)> =
        std::collections::HashMap::new();
    for engine in state.engines.engines() {
        for (host, (count, age)) in engine.announce_cache.per_tracker() {
            let slot = observed.entry(host).or_insert((0, age));
            slot.0 += count;
            if age < slot.1 {
                slot.1 = age;
            }
        }
    }

    // What the catalogue actually names, announced to or not. Without this a
    // torrent added stopped has no row on this tab, so its passkey and client
    // identity cannot be set BEFORE the first announce -- which is the only
    // moment setting them is worth anything. cf the empty state below.
    let mut held: std::collections::HashMap<String, i64> = Default::default();
    for engine in state.engines.engines() {
        for (host, count) in engine.manager.tracker_host_counts() {
            *held.entry(host).or_insert(0) += count;
        }
    }

    // The interval each host answers with. Per host, held by the announce
    // cache next to the outcome counters: reading it costs a pass over the
    // hosts, never over the torrents. Engines are merged: the latest answer
    // wins, the range is the widest.
    let mut intervals: std::collections::HashMap<String, crate::announce::cache::IntervalSeen> =
        Default::default();
    for engine in state.engines.engines() {
        for (host, v) in engine.announce_cache.interval_seen() {
            match intervals.get_mut(&host) {
                Some(cur) => {
                    let (lo, hi) = (
                        match (cur.interval_min, v.interval_min) {
                            (0, b) | (b, 0) => b,
                            (a, b) => a.min(b),
                        },
                        cur.interval_max.max(v.interval_max),
                    );
                    if v.seen_at > cur.seen_at {
                        *cur = v;
                    }
                    cur.interval_min = lo;
                    cur.interval_max = hi;
                }
                None => {
                    intervals.insert(host, v);
                }
            }
        }
    }

    let mut hosts: std::collections::BTreeSet<String> = observed.keys().cloned().collect();
    hosts.extend(cfg.announce_passkeys.keys().cloned());
    hosts.extend(cfg.announce_ip_modes.keys().cloned());
    hosts.extend(held.keys().cloned());
    // A host that answered has a row even once its cache entries are gone.
    hosts.extend(intervals.keys().cloned());
    // And the trackers that have only ever FAILED.
    //
    // `per_tracker` is built from the announce cache, which is written on
    // success only, so a tracker that times out on every announce or refuses us
    // outright had no row at all -- the ones most worth looking at were the
    // only ones missing. Measured on production: archive.org holds 107k
    // torrents and answers none of them, gemini refuses us on all 6k.
    let mut errored: std::collections::BTreeSet<String> = Default::default();
    for engine in state.engines.engines() {
        for host in engine.announce_cache.error_breakdown().into_keys() {
            hosts.insert(host.clone());
            errored.insert(host);
        }
    }

    let rows: Vec<TrackerRow> = hosts
        .into_iter()
        .map(|host| {
            let configured = cfg.announce_passkeys.contains_key(&host)
                || cfg.announce_ip_modes.contains_key(&host);
            let seen = observed.get(&host);
            let holds = held.get(&host).copied().unwrap_or(0);
            let mut sources = Vec::new();
            if seen.is_some() {
                sources.push("torrents".to_string());
            }
            if configured {
                sources.push("config".to_string());
            }
            if holds > 0 {
                sources.push("catalogue".to_string());
            }
            let iv = intervals.get(&host);
            TrackerRow {
                interval_s: iv.map(|v| v.interval),
                min_interval_s: iv.and_then(|v| v.min_interval),
                interval_min_s: iv.map(|v| v.interval_min),
                interval_max_s: iv.map(|v| v.interval_max),
                interval_seen_at: iv.map(|v| v.seen_at),
                // The catalogue count, not the announce count: they are
                // different questions, and `announces` below already answers
                // the second one.
                torrents: holds,
                // An announce landed in the cache only because the tracker
                // answered, so a host we have seen is a host that is working.
                ok: seen.is_some(),
                status: if seen.is_some() {
                    "ok"
                } else if errored.contains(&host) {
                    "error"
                } else {
                    "never"
                },
                last_error: String::new(),
                last_announce: seen
                    .map(|(_, age)| iso8601_ago(*age))
                    .unwrap_or_else(|| GO_ZERO_TIME.to_string()),
                announces: seen.map(|(n, _)| *n).unwrap_or(0),
                errors: 0,
                passkey_set: cfg.announce_passkeys.contains_key(&host),
                passkey_unplaced: cfg.announce_passkeys.contains_key(&host)
                    && crate::announce::policy::passkey_unplaced(&host),
                hidden: cfg.announce_hidden.contains_key(&host),
                muted: cfg.announce_muted.contains_key(&host),
                // -1 = nothing declared, which is NOT 0. The drain protects
                // the first and releases the second, so a row that cannot tell
                // them apart cannot show which trackers are still unguarded.
                min_seed_hours: cfg
                    .announce_min_seed_hours
                    .get(&host)
                    .and_then(|v| v.trim().parse::<i64>().ok())
                    .unwrap_or(-1),
                ip_mode: cfg
                    .announce_ip_modes
                    .get(&host)
                    .cloned()
                    .unwrap_or_else(|| "auto".to_string()),
                sources,
                host,
            }
        })
        .collect();
    Json(rows).into_response()
}

/// What a GET answers in place of a credential that is set.
///
/// The network secrets -- SOCKS5 passwords, the gluetun API key -- went out in
/// clear to anything holding the API key: an *arr, an MCP agent, a browser's
/// network tab, a pasted HAR. A form shows the mask; posting it back means
/// "unchanged", so a save of the tab as it was keeps the real value.
pub(crate) const SECRET_MASK: &str = "********";

/// The keys masked on the way out, in whichever section they sit.
pub(crate) const SECRET_KEYS: &[&str] = &[
    "socks5_outbound_pass",
    "socks5_pass",
    "gluetun_api_key",
    // [daemon] api_key and [auth] password_hash: a cookie session reads the
    // settings too, and neither is for it to read back. The settings page
    // copies the key from this browser's own store when it shows the mask.
    "api_key",
    "password_hash",
    // Credentials of keys nothing reads any more (`deadkeys`). The file is
    // answered as written, so a config carried over from 3.x still has them.
    "token",
    "agent_token",
    "webhook_url",
    "radarr_api_key",
    "sonarr_api_key",
];

/// The mask for a set secret, nothing for an empty one: "is one set" stays
/// readable.
pub(crate) fn mask_secret(v: &str) -> &'static str {
    if v.is_empty() {
        ""
    } else {
        SECRET_MASK
    }
}

/// A posted value that stands for "keep what the file has".
pub(crate) fn is_kept_secret(key: &str, v: &serde_json::Value) -> bool {
    SECRET_KEYS.contains(&key) && v.as_str() == Some(SECRET_MASK)
}

/// The per-host passkeys as a GET answers them: the hosts that have one, the
/// passkey itself replaced by the mask.
fn masked_passkeys(
    all: &std::collections::BTreeMap<String, String>,
) -> std::collections::BTreeMap<String, &'static str> {
    all.iter()
        .map(|(h, p)| (h.clone(), mask_secret(p)))
        .collect()
}

/// The URLs whose password is masked: each may carry one in
/// `scheme://user:pass@host`, and went out in clear where the SOCKS5 password
/// beside it was masked.
const PROXY_URL_KEYS: &[&str] = &[
    "announce_proxy",
    "gluetun_url",
    "public_url",
    "exit_probe_url",
    "radarr_url",
    "sonarr_url",
];

/// Where the password sits in a proxy URL: the range after `user:` and before
/// the `@` that ends the authority. None for a URL without one.
fn proxy_password_span(url: &str) -> Option<std::ops::Range<usize>> {
    let start = url.find("://")? + 3;
    let end = url[start..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |i| start + i);
    let at = start + url[start..end].rfind('@')?;
    let colon = start + url[start..at].find(':')?;
    (colon + 1 < at).then_some(colon + 1..at)
}

/// The proxy URL with its password replaced by the mask; user, host and port
/// stay readable.
pub(crate) fn mask_proxy_url(url: &str) -> String {
    match proxy_password_span(url) {
        Some(r) => format!("{}{}{}", &url[..r.start], SECRET_MASK, &url[r.end..]),
        None => url.to_string(),
    }
}

/// A posted proxy URL with the mask for its password gets the stored one
/// back, so a save of the form as it was keeps working. A mask with nothing
/// stored behind it is dropped rather than written as the password.
pub(crate) fn unmask_proxy_url(sent: &str, stored: &str) -> String {
    let Some(r) = proxy_password_span(sent).filter(|r| &sent[r.clone()] == SECRET_MASK) else {
        return sent.to_string();
    };
    match proxy_password_span(stored) {
        Some(s) => format!("{}{}{}", &sent[..r.start], &stored[s], &sent[r.end..]),
        None => format!("{}{}", &sent[..r.start - 1], &sent[r.end..]),
    }
}

/// `toml_to_json`'s output with every set secret replaced by the mask.
fn mask_secrets(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                if k == "announce_passkeys" && x.is_object() {
                    // One passkey per host: the keys are host names, so the
                    // values are masked whatever the host is called.
                    for pk in x.as_object_mut().into_iter().flat_map(|m| m.values_mut()) {
                        if let Some(p) = pk.as_str() {
                            *pk = serde_json::Value::String(mask_secret(p).to_string());
                        }
                    }
                } else if PROXY_URL_KEYS.contains(&k.as_str()) {
                    if let Some(s) = x.as_str() {
                        *x = serde_json::Value::String(mask_proxy_url(s));
                    }
                } else if SECRET_KEYS.contains(&k.as_str()) {
                    if let Some(s) = x.as_str() {
                        *x = serde_json::Value::String(mask_secret(s).to_string());
                    }
                } else {
                    mask_secrets(x);
                }
            }
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(mask_secrets),
        _ => {}
    }
}

/// The Network tab's fields as the file says them now: what `GET
/// /api/network/mode` answers, and what a `POST` starts from, so a field it
/// does not send keeps its value instead of being written as 0 or empty.
#[derive(serde::Serialize)]
struct NetworkFields<'a> {
    race_listen_port: u16,
    hoard_listen_port: u16,
    enable_ipv6: bool,
    race_bind_interface: &'a str,
    hoard_bind_interface: &'a str,
    socks5_host: &'a str,
    socks5_port: u16,
    socks5_user: &'a str,
    socks5_pass: &'a str,
    race_proxy_v2_port: u16,
    hoard_proxy_v2_port: u16,
    proxy_v2_listen_addr: &'a str,
    proxy_v2_trusted_sources: &'a [String],
    /// `null` when the file has no `trusted_proxies`; `[]` means none.
    trusted_proxies: Option<&'a [String]>,
    gluetun_port_forward: bool,
    gluetun_url: &'a str,
    gluetun_api_key: &'a str,
    gluetun_port_engine: &'a str,
    announce_proxy: &'a str,
    announce_ip: &'a str,
}

fn network_fields(cfg: &Config) -> NetworkFields<'_> {
    let race = &cfg.race;
    let hoard = &cfg.hoard;
    // The engine that follows the gluetun port, read from the file: it was
    // answered as "hoard" whatever the file said, so a race-forwarding setup
    // reopened on hoard and the next save moved the port.
    let gluetun = if race.gluetun_port_forward && !hoard.gluetun_port_forward {
        race
    } else {
        hoard
    };
    NetworkFields {
        race_listen_port: race.listen_port,
        hoard_listen_port: hoard.listen_port,
        enable_ipv6: race.enable_ipv6,
        race_bind_interface: &race.bind_interface,
        hoard_bind_interface: &hoard.bind_interface,
        socks5_host: &race.socks5_outbound_host,
        socks5_port: race.socks5_outbound_port,
        socks5_user: &race.socks5_outbound_user,
        socks5_pass: &race.socks5_outbound_pass,
        race_proxy_v2_port: race.listen_port_proxy_v2,
        hoard_proxy_v2_port: hoard.listen_port_proxy_v2,
        proxy_v2_listen_addr: &race.listen_addr_proxy_v2,
        proxy_v2_trusted_sources: &race.proxy_v2_trusted_sources,
        trusted_proxies: race.trusted_proxies.as_deref(),
        gluetun_port_forward: gluetun.gluetun_port_forward,
        gluetun_url: &gluetun.gluetun_url,
        gluetun_api_key: &gluetun.gluetun_api_key,
        gluetun_port_engine: if std::ptr::eq(gluetun, race) {
            "race"
        } else {
            "hoard"
        },
        announce_proxy: &race.announce_proxy,
        announce_ip: &race.announce_ip,
    }
}

/// How the engines reach the network, and with what.
///
/// The mode is the one the tab saved (`[network] mode`), and deduced from the
/// keys only for a file it never saved: see `netmode::current`. The deduction
/// alone reopened a WireGuard setup on another mode, since WireGuard leaves
/// nothing in [race]/[hoard] for it to find.
async fn get_network_mode(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();

    let race = &cfg.race;
    let mode = crate::netmode::current(&cfg);
    let masked_proxy = mask_proxy_url(&race.announce_proxy);
    let mut fields = network_fields(&cfg);
    let masked_gluetun = mask_proxy_url(fields.gluetun_url);
    fields.announce_proxy = &masked_proxy;
    fields.gluetun_url = &masked_gluetun;
    fields.socks5_pass = mask_secret(fields.socks5_pass);
    fields.gluetun_api_key = mask_secret(fields.gluetun_api_key);

    // The OUTER object is a struct too, so its key order is mode, fields,
    // env_overrides, warnings, extra_engines -- not the alphabetical order a
    // map would give. Both levels had to be fixed; the first attempt corrected
    // only the inner one and the response stayed byte-different at the same
    // length, which is precisely what the byte check exists to catch.
    #[derive(serde::Serialize)]
    struct NetworkMode<'a> {
        mode: &'a str,
        fields: NetworkFields<'a>,
        env_overrides: Option<serde_json::Value>,
        /// The config was written from the template and the mode never
        /// chosen: engines of an install that already has torrents stay off
        /// the network until a save of this tab (`POST`) removes the mark.
        mode_unconfirmed: bool,
        warnings: Option<serde_json::Value>,
        extra_engines: Vec<serde_json::Value>,
        /// Whether managed WireGuard can work on this host, and why not.
        wireguard: serde_json::Value,
        /// What each RUNNING engine actually does: its DHT and its tunnel.
        /// Not the file: a save asks for a restart before any of it changes.
        engine_state: Vec<serde_json::Value>,
        /// Whether `bind_interface` can be applied on this platform, and why not.
        bind_interface: serde_json::Value,
        preallocate_supported: bool,
        /// The kill switch: armed or not and why, each engine's verdict
        /// (covered / direct / blocked), the daemon's way out, and the same
        /// lines the startup log said (`killswitch::report_of`).
        kill_switch: serde_json::Value,
    }

    let wg_support = crate::wgtunnel::support();
    let wireguard = serde_json::json!({
        "supported": wg_support.is_ok(),
        "reason": wg_support.err(),
    });
    let engine_state: Vec<serde_json::Value> = state
        .engines
        .engines()
        .iter()
        .map(|e| {
            // The engine's own decision, from the config it was started with.
            let dht_note = match e.engine_config.get().map(typhon_engine::dht::dht_policy) {
                None => "offline",
                Some(typhon_engine::dht::Discovery::On) => "",
                Some(typhon_engine::dht::Discovery::Off(why)) => why,
            };
            let tunnel = state.engines.wireguard().get(&e.id).map(|t| {
                serde_json::json!({
                    "device": t.device,
                    "created": t.created,
                    "forwarded_port": t.forwarded_port,
                    "last_error": t.last_error,
                })
            });
            serde_json::json!({
                "id": e.id,
                "bind_interface": e.session.bind_interface,
                "dht_running": e.manager.dht().is_some(),
                "dht_note": dht_note,
                "port_pending": e.manager.port_pending(),
                "tunnel": tunnel,
            })
        })
        .collect();

    // Every engine that is neither race nor hoard. This was a `vec![]` literal,
    // so a node running one engine per tunnel -- the entire point of the model
    // -- showed two of them in the network panel and hid the rest. The front
    // has rendered and collected these rows all along; nothing ever filled them.
    //
    // Read from the file, as race and hoard are, never from the running engine:
    // the page sends these back with its next save, which put the interface of
    // before the restart over the one just chosen -- and the engine then left
    // by the default route.
    let resolved = cfg.local_engines();
    let extra_engines: Vec<serde_json::Value> = cfg
        .local_engines_as_written()
        .into_iter()
        .filter(|e| e.id != "race" && e.id != "hoard")
        .map(|e| {
            // A block with no port of its own is given a free one.
            let port = cfg.own_listen_port(&e.id).unwrap_or_else(|| {
                resolved
                    .iter()
                    .find(|r| r.id == e.id)
                    .map_or(0, |r| r.session.listen_port)
            });
            serde_json::json!({
                "id": e.id,
                "role": e.role,
                "bind_interface": e.session.bind_interface,
                "listen_port": port,
            })
        })
        .collect();

    // Said on every load, not only after a save: a proxied engine skipping its
    // UDP trackers is a standing fact of the mode, not an event.
    let warnings = crate::netmode::warnings(&cfg, &|id: &str| engine_lists_udp(&state, id));
    // The fallback the page cannot change. Its value with any credentials cut.
    let env_overrides = typhon_engine::tracker::http::env_announce_proxy().map(|v| {
        serde_json::json!([{
            "name": "TYPHON_ANNOUNCE_PROXY",
            "value": typhon_engine::tracker::http::redact_proxy(v),
            "effect": "Announces and webseed fetches of every engine without a proxy of its own go through this proxy.",
        }])
    });

    Json(NetworkMode {
        mode,
        fields,
        env_overrides,
        mode_unconfirmed: cfg.network.mode_unconfirmed,
        warnings: (!warnings.is_empty()).then(|| serde_json::json!(warnings)),
        extra_engines,
        wireguard,
        engine_state,
        // Linux only (`netpin::DEVICE_PIN_SUPPORTED`): the tab hides the
        // interface fields elsewhere and says why.
        bind_interface: serde_json::json!({
            "supported": typhon_engine::netpin::DEVICE_PIN_SUPPORTED,
            "reason": (!typhon_engine::netpin::DEVICE_PIN_SUPPORTED).then_some(typhon_engine::netpin::UNSUPPORTED),
        }),
        // Linux and Windows (`disk::PREALLOCATE_SUPPORTED`): the Settings tab
        // disables the Pre-allocate switch elsewhere.
        preallocate_supported: typhon_engine::disk::PREALLOCATE_SUPPORTED,
        kill_switch: crate::killswitch::live(&state),
    })
    .into_response()
}

/// Whether an engine holds a torrent with a `udp://` tracker. Stops at the
/// first one: the question is yes or no, and a million-torrent hoard answers
/// it on the first few torrents.
fn engine_lists_udp(state: &AppState, engine_id: &str) -> bool {
    let Some(engine) = state.engines.get(engine_id) else {
        return false;
    };
    engine.manager.all().iter().any(|t| {
        t.live_trackers
            .read()
            .iter()
            .flatten()
            .any(|u| typhon_engine::tracker::udp::is_udp(u))
    })
}

/// Directory listing, used by the save-path picker: only the folders under a
/// download root, and the same answer for every other path (missing, outside,
/// not a folder). Without a `path`, the first root.
async fn get_fs_browse(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let asked = query_param(&query, "path");
    let st = state.clone();
    let Some(slot) = crate::fslist::slot(&state).await else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": crate::fslist::BUSY})),
        )
            .into_response();
    };
    let listed = crate::fslist::holding(slot, move || {
        let path = asked.unwrap_or_else(|| {
            st.boot_roots
                .explicit()
                .first()
                .cloned()
                .or_else(|| {
                    // Without a list: a folder torrents are saved in that the
                    // rule itself allows (a shallow one, `/downloads`, would
                    // open the picker on a refusal).
                    st.engines
                        .engines()
                        .iter()
                        .flat_map(|e| e.manager.some_save_paths(64))
                        .find(|p| crate::pathroots::within_roots(&st, &p.to_string_lossy()).is_ok())
                })
                .map(|r| r.display().to_string())
                .unwrap_or_else(|| "/".to_string())
        });
        let real = crate::pathroots::within_roots(&st, &path)?;
        // Folders only, and no more of them than a picker can show: a folder
        // of a million entries is cut (`truncated`), not read whole.
        let r = crate::fslist::read_capped(
            &real,
            crate::fslist::BROWSE_MAX_DIRS,
            true,
            crate::fslist::LIST_BUDGET,
        )
        .map_err(|_| crate::pathroots::OUTSIDE_ROOTS.to_string())?;
        let dirs: Vec<String> = r.entries.into_iter().map(|(n, _)| n).collect();
        Ok::<_, String>((dirs, path, r.truncated))
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    match listed {
        Ok((dirs, path, truncated)) => {
            let mut out = serde_json::json!({"dirs": dirs, "path": path});
            if truncated {
                out["truncated"] = true.into();
            }
            Json(out).into_response()
        }
        Err(why) => outside_roots_response(why),
    }
}

/// Per-tracker figures, one row per (engine, tracker), as the sampler's last
/// tracker pass computed them.
///
/// Served from memory: computing them here read every torrent on every poll of
/// the Trackers tab. Before the first pass -- the first seconds after a start --
/// or on a node that runs no sampler, the handler computes them once itself.
async fn get_tracker_stats_current(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    if let Some(rows) = crate::benchsampler::latest_trackers() {
        return Json(rows).into_response();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (engines, store) = (state.engines.clone(), state.store.clone());
    let rows = tokio::task::spawn_blocking(move || {
        crate::benchsampler::tracker_totals(&engines, &store, now)
    })
    .await
    .unwrap_or_default();
    Json(rows).into_response()
}

async fn get_bench_records(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    // next_pib is 1 rather than 0: the next milestone after nothing is the
    // first petabyte, not "no milestone".
    let empty = serde_json::json!({
        "current_pib": 0, "milestones": [], "next_pib": 1, "records": [],
    });

    if state.bench.is_none() {
        return Json(empty).into_response();
    }

    // Answer from the cache and never block on the scan: the overview header
    // does not paint until this request returns, so computing it here put six
    // seconds in front of every page load.
    let (cached, stale) = {
        let c = state.records.lock().unwrap_or_else(|e| e.into_inner());
        let stale = match c.at {
            None => true,
            Some(at) => at.elapsed() >= RECORDS_TTL,
        };
        (c.value.clone(), stale)
    };
    if stale {
        refresh_records(state.bench_path.clone(), state.records.clone());
    }

    // Before the first pass completes there is genuinely nothing to show. The
    // empty shape is the same one 3.x sends, so the card renders blank rather
    // than erroring, and fills in on the next poll.
    Json(cached.unwrap_or(empty)).into_response()
}

/// Performance samples over a window, for the benchmark graphs.
async fn get_bench_range(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let Some(bench) = state.bench.as_ref() else {
        return Json(serde_json::json!([])).into_response();
    };
    let (start, end) = range_params(&query);
    // The page says how many points its graphs can draw; the window is folded
    // to that, and a window that already fits stays raw. The engines' rows
    // beside it use the same bucket, which is how the page lines them up.
    // `bucket=5` asks for the raw 5 s samples of a window.
    let bucket = query_param(&query, "bucket")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or_else(|| bench_bucket(&query, start, end))
        .max(5.0);
    // A month of history is a scan of hundreds of thousands of rows: off the
    // async workers, and the bench database's lock is let go as soon as it is read.
    let bench = bench.clone();
    let rows = tokio::task::spawn_blocking(move || {
        let db = bench.lock().unwrap_or_else(|e| e.into_inner());
        db.samples_bucketed(start, end, bucket)
    })
    .await;
    match rows {
        Ok(Ok(rows)) => Json(rows).into_response(),
        Ok(Err(e)) => {
            tracing::warn!("bench range query failed: {e}");
            Json(serde_json::json!([])).into_response()
        }
        Err(e) => {
            tracing::warn!("bench range task failed: {e}");
            Json(serde_json::json!([])).into_response()
        }
    }
}

/// The engines beyond `race` and `hoard` over a window: engine -> rows of
/// `{ts, upload_rate, download_rate, peers, uploading, torrents}`, averaged
/// into at most ~300 points each. Empty when there is no such engine.
async fn get_bench_engines_range(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let Some(bench) = state.bench.as_ref() else {
        return Json(serde_json::json!({})).into_response();
    };
    let (start, end) = range_params(&query);
    // 5 s is the sampling interval: a finer bucket would only repeat rows.
    let bucket = bench_bucket(&query, start, end);
    let db = bench.lock().unwrap_or_else(|e| e.into_inner());
    match db.engine_samples_in_range(start, end, bucket) {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => {
            tracing::warn!("engine samples query failed: {e}");
            Json(serde_json::json!({})).into_response()
        }
    }
}

/// One tracker's samples over a window, averaged into at most
/// `TRACKER_CHART_POINTS` buckets.
///
/// Read on a handle of its own, off the writer's mutex: in WAL the read neither
/// waits for the sampler nor makes it wait.
async fn get_tracker_stats_range(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    if state.bench.is_none() {
        return Json(serde_json::json!([])).into_response();
    }
    let tracker = query_param(&query, "tracker").unwrap_or_default();
    let (start, end) = range_params(&query);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let bucket = crate::benchdb::tracker_bucket_secs(start, end, now);
    let path = state.bench_path.clone();
    let rows = tokio::task::spawn_blocking(move || {
        crate::benchdb::BenchDb::open_read_only(&path)?
            .tracker_samples_in_range(&tracker, start, end, bucket)
    })
    .await;
    match rows {
        Ok(Ok(rows)) => Json(rows).into_response(),
        Ok(Err(e)) => {
            tracing::warn!("tracker range query failed: {e}");
            Json(serde_json::json!([])).into_response()
        }
        Err(e) => {
            tracing::warn!("tracker range query failed: {e}");
            Json(serde_json::json!([])).into_response()
        }
    }
}

/// The `start`/`end` window a graph asks for.
///
/// Unparseable values land on a default 24h window rather than an error: the
/// graph asks for a picture, and an empty one because a parameter was malformed
/// is indistinguishable from a node that recorded nothing.
/// Points a graph is sent when the page does not say.
const BENCH_POINTS: f64 = 1500.0;

/// The bucket, in seconds, that folds `start..end` to the `points` the page
/// asked for (100 to 4 000), never finer than the 5 s sampling interval.
fn bench_bucket(query: &str, start: f64, end: f64) -> f64 {
    let points = query_param(query, "points")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(BENCH_POINTS)
        .clamp(100.0, 4_000.0);
    ((end - start) / points).max(5.0)
}

fn range_params(query: &str) -> (f64, f64) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    // "inf" and "nan" parse as numbers and are no instant.
    let f = |k: &str| {
        query_param(query, k)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
    };
    let end = f("end").filter(|v| *v > 0.0).unwrap_or(now);
    let start = f("start").filter(|v| *v > 0.0).unwrap_or(end - 86_400.0);
    (start, end)
}
/// The network interfaces an engine can be bound to.
///
/// Read from sysfs rather than through a netlink crate: the set of names is
/// all the picker needs, and sysfs is the same list the operator sees in `ip`.
fn interfaces() -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "lo")
        .collect();
    names.sort();

    for name in names {
        let state =
            std::fs::read_to_string(format!("/sys/class/net/{name}/operstate")).unwrap_or_default();
        // Only interfaces that are actually up. A container image can carry
        // tunnel stubs (sit0, tunl0) that are always down; listing them showed
        // two interfaces where 3.x shows one, and would put dead devices in the
        // picker an operator binds an engine to.
        if state.trim() != "up" {
            continue;
        }
        out.push(serde_json::json!({
            "name": name,
            "ip": local_ipv4(&name),
            "up": true,
        }));
    }
    out
}

/// The IPv4 address bound to one interface.
fn local_ipv4(want: &str) -> String {
    // /proc/net/fib_trie is awkward to parse; a UDP socket bound to the device
    // and "connected" to a public address reveals the source the kernel would
    // pick, without sending a packet.
    use std::net::UdpSocket;
    let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
        return String::new();
    };
    if socket.connect("192.0.2.1:9").is_err() {
        return String::new();
    }
    match socket.local_addr() {
        Ok(addr) if !want.is_empty() => addr.ip().to_string(),
        _ => String::new(),
    }
}

async fn get_network_interfaces(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    Json(serde_json::json!({"interfaces": interfaces()})).into_response()
}

/// Everything under `/api/agents`, any verb: 410 Gone.
///
/// 3.x addressed engines and remote machines as "agents". 4.x splits them into
/// engines (`/api/engines`) and nodes (`/api/nodes`), and until 4.4 the agent
/// routes stayed as stubs: the list echoed the local engines, every write
/// answered a fixed 400 or a 200 that did nothing. A script written for 3.x
/// therefore saw success and changed nothing. Gone, with the two replacements
/// named, is the answer it can act on; a bare 404 would read as a typo.
///
/// Behind the key like every other route: an unauthenticated caller learns
/// nothing about what this instance used to serve.
async fn agents_gone(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    (
        StatusCode::GONE,
        Json(serde_json::json!({
            "error": "the 3.x agent API was removed in 4.4: engines on this machine are \
                      /api/engines, other machines are /api/nodes",
            "see": ["/api/engines", "/api/nodes"],
        })),
    )
        .into_response()
}

/// `/api/jobs/move-remote`, any verb: 410 Gone.
///
/// It refused every request with a 400 since 4.0, so nothing could have been
/// relying on it working. Moving torrents to another machine is a selection
/// job now (`POST /api/selection/handoff`, which names a node and an engine).
async fn move_remote_gone(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    (
        StatusCode::GONE,
        Json(serde_json::json!({
            "error": "move-remote was removed in 4.4: use POST /api/selection/handoff \
                      with a node from /api/nodes and one of its engines",
            "see": ["/api/selection/handoff", "/api/nodes", "/api/engines"],
        })),
    )
        .into_response()
}

async fn get_network_engines(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    // `refresh=1` is the header's refresh button. It re-measures rather than
    // serving the cached pass, which is the only way an operator can confirm a
    // tunnel came back without waiting out the three-minute timer.
    refresh_exits(&state, &headers, &query).await;

    let (rows, measured_at) = {
        let slot = state.net_engines.lock().await;
        slot.clone()
    };

    // The DISTINCT exit addresses. This is what decides whether the header can
    // honestly print an address at all: one means it can, several mean the
    // engines leave by different routes and naming one of them would label the
    // node with an address most of its traffic does not use.
    //
    // Leaving this empty while `engines[].exit_ip` was filled is what broke the
    // refresh button: the page skips its own fallback as soon as any engine
    // reports an exit, then finds no exit here to render, and the scrambling
    // animation it had started was left on screen as the final state.
    let mut seen: std::collections::BTreeSet<String> = Default::default();
    for row in &rows {
        let local = row.get("local").and_then(|v| v.as_bool()).unwrap_or(false);
        if let (true, Some(ip)) = (local, row.get("exit_ip").and_then(|v| v.as_str())) {
            if !ip.is_empty() {
                seen.insert(ip.to_string());
            }
        }
    }
    let exits: Vec<String> = seen.into_iter().collect();

    // The v6 that belongs to THAT exit, not the process's own: with a single
    // exit the header prints the pair, and they have to be the same engine's.
    let exit_ip_v6 = if exits.len() == 1 {
        rows.iter()
            .find(|row| {
                row.get("local").and_then(|v| v.as_bool()).unwrap_or(false)
                    && row.get("exit_ip").and_then(|v| v.as_str()) == Some(exits[0].as_str())
                    && row
                        .get("exit_ip_v6")
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| !s.is_empty())
            })
            .and_then(|row| row.get("exit_ip_v6").and_then(|v| v.as_str()))
            .unwrap_or_default()
            .to_string()
    } else {
        String::new()
    };

    Json(serde_json::json!({
        "engines": rows,
        "exit_ip_v6": exit_ip_v6,
        "exits": exits,
        "measured_at": measured_at,
    }))
    .into_response()
}

/// Progress of a qBittorrent import.
///
/// 404 with a body, not an empty 404: clients distinguish "no import running"
/// from "this build does not have the endpoint".
/// The import wizard's progress feed: the newest job, twice a second, until it
/// finishes. 404 when there has been no import, which also stops the
/// browser's EventSource from retrying forever.
async fn get_qbit_import_events(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let Some((_, progress)) = latest_import(&state) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no import job"})),
        )
            .into_response();
    };
    let stream = async_stream::stream! {
        loop {
            if !stream_stands(&state, &headers, &query) {
                break;
            }
            // Read `finished` BEFORE the snapshot: the last frame sent must
            // carry the final counts, never a "finished" over stale ones.
            let finished = !progress.running();
            let frame = progress.as_json().to_string();
            yield Ok::<_, std::convert::Infallible>(axum::response::sse::Event::default().data(frame));
            if finished {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    };
    axum::response::Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::default())
        .into_response()
}

/// The headline payload, shared by /api/status and the event stream.
///
/// One function, two consumers: the stream used to be able to drift from the
/// endpoint it mirrors, and a UI reading both would then show two different
/// truths depending on which one answered last.
fn status_payload(state: &AppState) -> serde_json::Value {
    let cfg = state.cfg();
    let (base_up, base_down) = {
        let store = state.store.lock().unwrap();
        store.counter("global")
    };
    // Three different things, and mixing them is what put a lifetime figure in
    // a field labelled "day": `total_*` is every byte the loaded torrents have
    // ever moved, `session_*` is since this process started, `day_*` since the
    // last local midnight. Only `total_*` belongs in the global sum.
    // `session_and_day` walks the same counters, so it hands back the totals it
    // already summed rather than being asked for them a second time: this runs
    // once a second per open tab, over every torrent.
    let ((total_up, total_down), (session_up, session_down), (day_up, day_down)) =
        session_and_day(state);

    // Per-state counts, read from the engines rather than from a cache: this is
    // the header an operator refreshes to see whether anything is moving.
    let mut seeds = 0i64;
    let mut downloading = 0i64;
    let mut race_torrents = 0i64;
    if let Some(race) = state.engines.get("race") {
        for torrent in race.manager.all().iter() {
            race_torrents += 1;
            // The engine's own state word, not a forty-field JSON object built
            // and thrown away to read one string out of it.
            match typhon_engine::rpc::dispatch::torrent_core(torrent).state {
                "seeding" => seeds += 1,
                "downloading" => downloading += 1,
                _ => {}
            }
        }
    }
    let hoard_torrents = state
        .engines
        .get("hoard")
        .map(|e| e.manager.len() as i64)
        .unwrap_or(0);

    let ratio = if session_down > 0 {
        session_up as f64 / session_down as f64
    } else {
        0.0
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let hoard_live = live_stats(state, "hoard");
    let race_live = live_stats(state, "race");
    // Per engine, not the all-engines sum. The hoard block used to carry two
    // literal zeros and the race block the global total, so hoard looked idle
    // while it was seeding and race looked like it had done hoard's work too.
    let hoard_session = engine_session(state, "hoard");
    let race_session = engine_session(state, "race");

    // Seed size from the last tracker pass (30 s old at most), space on disk
    // from the link scanner (up to a day old). `null` until each has run once:
    // a zero would read as "nothing seeded".
    let seeded = crate::benchsampler::latest_trackers().map(|rows| {
        let of = |e: &str| -> i64 {
            rows.iter()
                .filter(|r| r.engine == e)
                .map(|r| r.seed_size)
                .sum()
        };
        (
            of("hoard"),
            of("race"),
            rows.iter().map(|r| r.seed_size).sum::<i64>(),
        )
    });
    let disk = state.engines.catalogue_usage();

    let system = crate::benchsampler::latest_system();

    serde_json::json!({
        "engines": engine_payload(state),
        "performance": {
            "measured": system.measured,
            "zfs": system.zfs,
            "has_iowait": system.has_iowait,
            "read_cache": read_cache_json(),
            "iowait_pct": crate::row::num_json(system.iowait_pct),
            "arc_hit_rate_pct": crate::row::num_json(system.arc_hit_rate_pct),
            "arc_miss_per_sec": crate::row::num_json(system.arc_miss_per_sec),
            "arc_size_bytes": crate::row::num_json(system.arc_size_bytes),
        },
        "baseline": {
            "global_downloaded": base_down + total_down,
            "global_uploaded": base_up + total_up,
            "session_downloaded": session_down,
            "session_uploaded": session_up,
            "total_downloaded": base_down,
            "total_uploaded": base_up,
        },
        "day_downloaded": day_down,
        "day_uploaded": day_up,
        "hoard": {
            "active_download_rate": hoard_live.download_rate,
            "active_peers": hoard_live.active_peers,
            "active_upload_rate": hoard_live.upload_rate,
            "engine": "hoard", "listen_port": cfg.hoard.listen_port,
            "running": true,
            "seed_size": seeded.map(|s| s.0),
            "avg_share": crate::benchsampler::latest_share("hoard"),
            "session_downloaded": hoard_session.1, "session_uploaded": hoard_session.0,
            "session_grabbed": state.engines.get("hoard").map(|e| e.manager.added_this_session()).unwrap_or(0),
            "session_ratio": crate::row::num_json(if hoard_session.1 > 0 { hoard_session.0 as f64 / hoard_session.1 as f64 } else { 0.0 }),
            // Lifetime, over what the engine holds: see `latest_ratio`.
            "ratio": crate::benchsampler::latest_ratio("hoard"),
            "ratio_uploaded": crate::benchsampler::latest_ratio_parts("hoard").map(|p| p.0),
            "ratio_base": crate::benchsampler::latest_ratio_parts("hoard").map(|p| p.1),
            "stagger_complete": true,
            "swarm_leechers": swarm_leechers_total(state),
            "torrents_announced": announced_count(state, "hoard"),
            "torrents_uploading": hoard_live.torrents_uploading,
            "torrents_with_peers": hoard_live.torrents_with_peers,
            "total_torrents": hoard_torrents,
            "unseeded_peers": hoard_live.unseeded_peers,
        },
        "race": {
            "active_downloads": downloading,
            "active_seeds": seeds,
            "avg_share": crate::benchsampler::latest_share("race"),
            "seed_size": seeded.map(|s| s.1),
            "session_downloaded": race_session.1,
            "session_grabbed": state.engines.get("race").map(|e| e.manager.added_this_session()).unwrap_or(0),
            "session_ratio": crate::row::num_json(ratio),
            "ratio": crate::benchsampler::latest_ratio("race"),
            "ratio_uploaded": crate::benchsampler::latest_ratio_parts("race").map(|p| p.0),
            "ratio_base": crate::benchsampler::latest_ratio_parts("race").map(|p| p.1),
            "session_uploaded": session_up,
            "torrents": race_torrents,
            "torrents_announced": announced_count(state, "race"),
            "torrents_with_peers": race_live.torrents_with_peers,
            "total_download_rate": race_live.download_rate,
            "total_peers": race_live.active_peers,
            "total_upload_rate": race_live.upload_rate,
        },
        "storage": {
            "seeded_bytes": seeded.map(|s| s.2),
            "data_bytes": disk.map(|d| d.0.data_bytes),
            "shared_bytes": disk.map(|d| d.0.shared_bytes),
            "missing_files": disk.map(|d| d.0.missing_files),
            "measured_torrents": disk.map(|d| d.0.torrents),
            "cloned_files": disk.map(|d| d.0.cloned_files),
            "clone_unmeasurable_files": disk.map(|d| d.0.clone_unmeasurable_files),
            "measured_at": disk.map(|d| d.1),
        },
        // Process-wide peer counters. These live in atomics that only
        // `rpc::dispatch::get_diagnostics` used to read, and that function is
        // reachable only over the unix-socket RPC the 3.x Go control plane
        // spoke -- so since the full-Rust V4 they have been written and never
        // read by anything. Surfaced here because a counter nobody can read is
        // not a measurement.
        "engine_counters": {
            "have_rx_disarmed": typhon_engine::peer::HAVE_RX_DISARMED.load(std::sync::atomic::Ordering::Relaxed),
            "have_rx_lagged": typhon_engine::peer::HAVE_RX_LAGGED.load(std::sync::atomic::Ordering::Relaxed),
            "seed_seed_dropped": typhon_engine::peer::SEED_SEED_DROPPED.load(std::sync::atomic::Ordering::Relaxed),
            "hs_timed_out": typhon_engine::peer::HS_TIMED_OUT.load(std::sync::atomic::Ordering::Relaxed),
            "inbound_accepted": typhon_engine::peer::INBOUND_ACCEPTED.load(std::sync::atomic::Ordering::Relaxed),
            "unknown_skey_handshakes": typhon_engine::peer::UNKNOWN_SKEY_HANDSHAKES.load(std::sync::atomic::Ordering::Relaxed),
            "inbound_refused_busy": typhon_engine::peer::INBOUND_REFUSED_BUSY.load(std::sync::atomic::Ordering::Relaxed),
            "inbound_refused_cap": typhon_engine::peer::INBOUND_REFUSED_CAP.load(std::sync::atomic::Ordering::Relaxed),
            "inbound_evicted": typhon_engine::peer::INBOUND_EVICTED.load(std::sync::atomic::Ordering::Relaxed),
            "dial_queue_full": typhon_engine::tracker::DIAL_QUEUE_FULL.load(std::sync::atomic::Ordering::Relaxed),
            "holepunch_connects_ignored": typhon_engine::peer::holepunch::CONNECTS_IGNORED.load(std::sync::atomic::Ordering::Relaxed),
            "worker_threads": typhon_engine::runtime::worker_threads(),
            // Size of the incomplete index the webseed scanner walks. Watched
            // rather than assumed: if this ever drifts toward the catalogue
            // size, the pruning in collect_incomplete has stopped working.
            // Summed over every engine rather than the two well-known roles:
            // a node can run vpn7/vpn8/... too, and a per-role list would go
            // stale the day one is added.
            "incomplete_indexed": state.engines.engines().iter().map(|e| e.manager.incomplete_len()).sum::<usize>(),
        },
        // Saved, and not in use before a restart. See `restartwait`.
        "restart_waiting": state.restart_wait.list(),
        "server_ts": now,
        "tunnels": [],
        // The most one `.torrent` add request may carry, whole body included,
        // on `/api/torrents/upload` and `/api/v2/torrents/add`. A client groups
        // its files under it; past it the request is refused with 413.
        "upload_limit_bytes": ADD_BODY_LIMIT,
        // Seconds with a fraction, as 3.x publishes it.
        "uptime": (now - state.started_at) as f64,
        "version": HYDRANOS_VERSION,
    })
}

/// Headline figures for the whole node.
async fn get_status(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    Json(status_payload(&state)).into_response()
}

// ---------------------------------------------------------------------------
// Logs, benchmark sampling, port forwarding
// ---------------------------------------------------------------------------

async fn get_logs(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    // Filtered here, not in the browser: 4.3 took the filters and returned
    // the whole ring whatever they said.
    let filter = match crate::logbuf::Filter::from_query(&query, now_secs()) {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": e})),
            )
                .into_response()
        }
    };
    let limit = query_param(&query, "limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(usize::MAX)
        .max(1);
    // Before the lines are read: one logged in between comes twice then, once
    // here and once on the stream, where the other order would lose it.
    let last_seq = state.logs.last_seq();
    let entries = state.logs.query(&filter, limit);
    Json(serde_json::json!({
        "entries": entries,
        // Where a live tail picks up: `after=<last_seq>` on the stream.
        "last_seq": last_seq,
        "modules": state.logs.modules(),
    }))
    .into_response()
}

/// Whether a stream may go on: the daemon is not stopping, and the session or
/// the key that opened it still stands. A new password, a new key or a logout
/// closes the streams already open, not only the requests that follow. An open
/// stream counts as a use of its session, like the requests of a page do.
fn stream_stands(state: &AppState, headers: &HeaderMap, query: &str) -> bool {
    !crate::shutdown::stopping() && authorised(state, headers, query)
}

/// The Logs tab's live feed, and the generic event stream.
///
/// 3.x opens with a `: connected` comment and then pushes the same payload
/// /api/status serves, wrapped as {"data": ..., "event": ...}. A client that
/// reconnects refetches the endpoint and resumes, so the stream never has to be
/// replayable.
async fn stream_events(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let stream = async_stream::stream! {
        // The header BEFORE the library. Hydration takes seconds at 300k
        // torrents, and the status frame used to come after it: every figure in
        // the header stayed blank until the whole list had streamed, so a hard
        // refresh showed an empty header for ten seconds while the answer had
        // been available in under a hundred milliseconds.
        {
            let payload = serde_json::json!({
                "data": status_payload(&state),
                // "status_snapshot", not "status": the page dispatches on this
                // exact string and silently ignores anything else, so the wrong
                // name freezes every header counter after its first paint while
                // the frames keep arriving on time.
                "event": "status_snapshot",
            });
            yield Ok::<_, std::convert::Infallible>(
                axum::response::sse::Event::default()
                    .data(serde_json::to_string(&payload).unwrap_or_default()),
            );
            let hoard = serde_json::json!({
                "event": "hoard_stats_snapshot",
                "data": hoard_stats_value(&state),
            });
            yield Ok::<_, std::convert::Infallible>(
                axum::response::sse::Event::default()
                    .data(serde_json::to_string(&hoard).unwrap_or_default()),
            );
        }

        // The interface settings, then each change to them. Listening starts
        // before the read, so a change in between is not missed.
        let mut ui_settings = state.ui_settings.subscribe();
        if let Some(frame) = crate::uisettings::frame(&state) {
            yield Ok::<_, std::convert::Infallible>(
                axum::response::sse::Event::default()
                    .data(serde_json::to_string(&frame).unwrap_or_default()),
            );
        } else {
            // Not read: still owed, the live loop asks again.
            ui_settings.mark_changed();
        }

        // `hydrate=0`: the client pages the list itself through
        // /api/{engine}/page and wants only the live half of this stream. It
        // still gets an empty terminal batch per mode, because the page waits
        // for `done` before it stops showing the list as loading.
        let hydrate = query_param(&query, "hydrate").as_deref() != Some("0");
        if !hydrate {
            for engine in state.engines.engines() {
                let payload = serde_json::json!({
                    "event": "torrent_batch",
                    "data": {"mode": engine.role.clone(), "torrents": [], "done": true},
                });
                yield Ok::<_, std::convert::Infallible>(
                    axum::response::sse::Event::default()
                        .data(serde_json::to_string(&payload).unwrap_or_default()),
                );
            }
        }

        // Hydration second, and in batches. This is the ONLY path that fills
        // the list: the page stopped reading /api/hoard/torrents when
        // hydration moved to SSE, and that endpoint answers 249 MB in thirty
        // seconds at 300k torrents -- a browser gives up long before.
        const CHUNK: usize = 1000;
        for engine in state.engines.engines().iter().filter(|_| hydrate) {
            let mode = engine.role.clone();
            // Built a batch at a time, not all at once. Materialising 300k rows
            // before sending the first one is 250 MB held and fifty seconds of
            // blank page: the browser waits for work it cannot see. The store
            // is still queried once for the whole session -- that part was
            // never the cost.
            let agent = local_agent(&engine.id);
            let empty = crate::row::StoreFacts::default();
            // Straight from the store. This was 21 seconds and briefly earned
            // itself a cache; the cost was the .torrent BLOBs sharing the table,
            // and a covering index answers the same query in half a second. A
            // cache here would have grown with the catalogue -- the exact thing
            // this release exists to remove.
            let facts = {
                let store = state.store.read().unwrap();
                store.facts_by_session(&engine.id).unwrap_or_default()
            };
            let torrents = engine.manager.all();
            let total = torrents.len();
            if total == 0 {
                let payload = serde_json::json!({
                    "event": "torrent_batch",
                    "data": {"mode": mode, "torrents": [], "done": true},
                });
                yield Ok::<_, std::convert::Infallible>(
                    axum::response::sse::Event::default()
                        .data(serde_json::to_string(&payload).unwrap_or_default()),
                );
                continue;
            }
            for (i, slice) in torrents.chunks(CHUNK).enumerate() {
                if !stream_stands(&state, &headers, &query) {
                    return;
                }
                let batch: Vec<serde_json::Value> = slice
                    .iter()
                    .map(typhon_engine::rpc::dispatch::torrent_to_json)
                    .collect::<Vec<_>>()
                    .iter()
                    .map(|raw| {
                        let hash =
                            raw.get("info_hash").and_then(|v| v.as_str()).unwrap_or("");
                        crate::row::build(raw, facts.get(hash).unwrap_or(&empty), &agent)
                    })
                    .collect();
                // `done` only on the very last batch of a mode: the page keeps
                // appending until it is told the mode is complete.
                let done = (i + 1) * CHUNK >= total;
                let payload = serde_json::json!({
                    "event": "torrent_batch",
                    "data": {"mode": mode, "torrents": batch, "done": done},
                });
                yield Ok::<_, std::convert::Infallible>(
                    axum::response::sse::Event::default()
                        .data(serde_json::to_string(&payload).unwrap_or_default()),
                );
                // Let the runtime breathe between batches: 300 frames back to
                // back starve every other task on this thread.
                tokio::task::yield_now().await;
            }
        }

        // Live updates. Without this the list is painted once and then frozen:
        // hydration is a snapshot, and a status frame every two seconds moves
        // the header while every row keeps the figures it was born with.
        //
        // The engines already compute the delta -- `session` runs a
        // delta-filtered emitter on each engine's bus, which skips its whole
        // scan while nobody subscribes. Subscribing here is what turns it on.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<serde_json::Value>(64);
        for engine in state.engines.engines() {
            let mut bus = engine.manager.bus().subscribe();
            let tx = tx.clone();
            let mode = engine.role.clone();
            let state = state.clone();
            let manager = engine.manager.clone();
            let engine_id = engine.id.clone();
            tokio::spawn(async move {
                // Never waits on the client. A page that stops reading (a dead
                // socket not yet noticed) would hold this task, and the bus would
                // keep every event since for it. What the page cannot take yet is
                // folded here instead -- the latest row per torrent, every removal
                // -- and sent as soon as it has room: bounded by the catalogue,
                // not by how long the page has been stuck, and nothing it needs
                // is lost. Stats are deltas and a removal is never repeated, so
                // dropping either would leave the page wrong until a reload.
                use typhon_engine::rpc::events::{Event, TorrentStatsMini};
                let mut held_rows: std::collections::HashMap<String, TorrentStatsMini> = Default::default();
                let mut held_library = false;
                let mut held_removed: std::collections::BTreeSet<String> = Default::default();
                let stats = |rows: Vec<TorrentStatsMini>| {
                    serde_json::json!({"event": "stats_snapshot", "data": {"mode": mode, "torrents": rows}})
                };
                let removed = |h: String| {
                    serde_json::json!({"event": "torrent_removed", "data": {"mode": mode, "info_hash": h}})
                };
                // Who is serving changed. Folded like the rest while the page
                // cannot take it: a hash added then dropped before it was sent
                // cancels out, and the last count wins.
                let mut held_active: Option<(
                    std::collections::HashMap<String, serde_json::Value>,
                    std::collections::BTreeSet<String>,
                    usize,
                )> = None;
                // Named by the engine's agent: two engines of one role can hold
                // the same hash, and one stopping must not drop the other's row.
                let agent = local_agent(&engine_id);
                let active_frame = |added: Vec<serde_json::Value>, gone: Vec<String>, count: usize| {
                    serde_json::json!({"event": "active_changed",
                        "data": {"mode": mode, "agent": agent, "added": added, "removed": gone, "count": count}})
                };
                loop {
                    let holding = held_library || !held_rows.is_empty()
                        || !held_removed.is_empty()
                        || held_active.is_some();
                    tokio::select! {
                        permit = tx.reserve(), if holding => {
                            let Ok(permit) = permit else { return };
                            if held_library {
                                held_library = false;
                                permit.send(serde_json::json!({"event": "library_changed", "data": {"mode": mode, "agent": agent}}));
                            } else if let Some((add, gone, count)) = held_active.take() {
                                permit.send(active_frame(
                                    add.into_values().collect(),
                                    gone.into_iter().collect(),
                                    count,
                                ));
                            } else if let Some(h) = held_removed.pop_first() {
                                permit.send(removed(h));
                            } else {
                                permit.send(stats(held_rows.drain().map(|(_, r)| r).collect()));
                            }
                        }
                        ev = bus.recv() => match ev {
                            Ok(Event::TorrentAdded { .. }) => { held_library = true; }
                            Ok(Event::StatsSnapshot { torrents }) => {
                                if torrents.is_empty() {
                                    continue;
                                }
                                if holding {
                                    held_rows.extend(torrents.into_iter().map(|r| (r.info_hash.clone(), r)));
                                    continue;
                                }
                                match tx.try_reserve() {
                                    Ok(permit) => permit.send(stats(torrents)),
                                    Err(tokio::sync::mpsc::error::TrySendError::Full(())) => {
                                        held_rows.extend(torrents.into_iter().map(|r| (r.info_hash.clone(), r)));
                                    }
                                    Err(tokio::sync::mpsc::error::TrySendError::Closed(())) => return,
                                }
                            }
                            Ok(Event::ActiveChanged { added, removed: gone, count }) => {
                                let rows = active_rows(&state, &manager, &engine_id, &added);
                                let (mut add, mut away, _) = held_active.take().unwrap_or_default();
                                for r in rows {
                                    if let Some(h) = r.get("info_hash").and_then(|v| v.as_str()) {
                                        away.remove(h);
                                        add.insert(h.to_string(), r);
                                    }
                                }
                                for h in gone {
                                    // Always named: a hash that stopped, restarted
                                    // and stopped again was added here a moment
                                    // ago, and the page still holds the first
                                    // row. Removing an unknown row is a no-op.
                                    add.remove(&h);
                                    away.insert(h);
                                }
                                held_active = Some((add, away, count));
                            }
                            Ok(Event::TorrentRemoved { info_hash }) => {
                                held_rows.remove(&info_hash);
                                if holding {
                                    held_removed.insert(info_hash);
                                    continue;
                                }
                                match tx.try_reserve() {
                                    Ok(permit) => permit.send(removed(info_hash)),
                                    Err(tokio::sync::mpsc::error::TrySendError::Full(())) => {
                                        held_removed.insert(info_hash);
                                    }
                                    Err(tokio::sync::mpsc::error::TrySendError::Closed(())) => return,
                                }
                            }
                            // A lag may have lost an add: ask the page to reconcile.
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => { held_library = true; }
                            Err(_) => return,
                        },
                    }
                }
            });
        }
        // The chips of the list, counted once for the library and pushed when a
        // figure moves. The page used to learn them by asking for a page, so
        // they trailed the rows by a poll. Counted by the page's own function
        // (limit 1, no filter): one definition of every chip, fleet included.
        // Kept off the status tick so a slow count never holds the header,
        // and spaced by what it costs: never under a second, and at least ten
        // times the time it took, so a very large library is not walked
        // continuously.
        if state.engines.get("hoard").is_some() {
            // Only listens: the count itself is one loop for every page (see
            // `ChipFeed`), started by a page asking for Hoard.
            let mut chips = state.chips.listen();
            let tx = tx.clone();
            tokio::spawn(async move {
                loop {
                    let facets = chips.borrow_and_update().clone();
                    if let Some(facets) = facets {
                        let frame = serde_json::json!({
                            "event": "facets_snapshot",
                            "data": {"mode": "hoard", "facets": facets},
                        });
                        // A whole figure, not a delta: a page that cannot take
                        // it now gets the next one.
                        if tx.is_closed() {
                            return;
                        }
                        let _ = tx.try_send(frame);
                    }
                    tokio::select! {
                        changed = chips.changed() => if changed.is_err() { return },
                        _ = tx.closed() => return,
                    }
                }
            });
        }
        drop(tx);

        // 1 Hz, the cadence 3.x pushed at (`startSnapshotPusher`). The port used
        // two seconds, which halved how often every header figure moved -- not
        // visible as a bug, just as an interface that feels a beat behind.
        let mut status_tick = tokio::time::interval(std::time::Duration::from_secs(1));
        // The settings could not be read: not asked again before the next tick.
        let mut ui_settings_wait = false;
        loop {
            // Ends itself within a second of a stop, rather than holding the
            // drain (see `shutdown::begin_stop`).
            if crate::shutdown::stopping() {
                break;
            }
            let payload = tokio::select! {
                // Biased so a burst of engine frames can never starve the
                // status frame the header lives on.
                biased;
                _ = status_tick.tick() => {
                    ui_settings_wait = false;
                    serde_json::json!({
                        "data": status_payload(&state),
                        "event": "status_snapshot",
                    })
                }
                Ok(()) = ui_settings.changed(), if !ui_settings_wait => {
                    match crate::uisettings::frame(&state) {
                        Some(frame) => frame,
                        None => {
                            ui_settings.mark_changed();
                            ui_settings_wait = true;
                            continue;
                        }
                    }
                }
                Some(update) = rx.recv() => update,
                else => break,
            };
            // After the wait: the credentials may have changed during it.
            if !stream_stands(&state, &headers, &query) {
                break;
            }
            let is_status =
                payload.get("event").and_then(|v| v.as_str()) == Some("status_snapshot");
            yield Ok::<_, std::convert::Infallible>(
                axum::response::sse::Event::default()
                    .data(serde_json::to_string(&payload).unwrap_or_default()),
            );
            // The hoard header reads its own frame, not the status one.
            if is_status {
                let hoard = serde_json::json!({
                    "event": "hoard_stats_snapshot",
                    "data": hoard_stats_value(&state),
                });
                yield Ok::<_, std::convert::Infallible>(
                    axum::response::sse::Event::default()
                        .data(serde_json::to_string(&hoard).unwrap_or_default()),
                );
            }
        }
    };

    axum::response::Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::default())
        .into_response()
}

/// The rows of torrents that just began to serve, built like the page's.
fn active_rows(
    state: &AppState,
    manager: &std::sync::Arc<typhon_engine::torrent::TorrentManager>,
    engine_id: &str,
    hashes: &[String],
) -> Vec<serde_json::Value> {
    if hashes.is_empty() {
        return Vec::new();
    }
    let agent = local_agent(engine_id);
    let facts = {
        let store = state.store.read().unwrap();
        store
            .facts_for_hashes(hashes, engine_id)
            .unwrap_or_default()
    };
    let empty = crate::row::StoreFacts::default();
    hashes
        .iter()
        .filter_map(|h| {
            let ih = typhon_engine::torrent::hex_decode(h).ok()?;
            let t = manager.get(&ih)?;
            let raw = typhon_engine::rpc::dispatch::torrent_to_json(&t);
            Some(crate::row::build(
                &raw,
                facts.get(h).unwrap_or(&empty),
                &agent,
            ))
        })
        .collect()
}

/// The Logs tab's live feed.
///
/// Separate from /api/events on purpose: this one is SILENT until a line is
/// logged. 3.x behaves the same way, and a stream that pushes a status frame
/// every two seconds would make the Logs tab scroll on its own.
async fn stream_logs(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let mut filter = match crate::logbuf::Filter::from_query(&query, now_secs()) {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": e})),
            )
                .into_response()
        }
    };
    // A period means nothing to a tail: every line it sends is new.
    filter.since = None;
    // Where to start: `after=<seq>`, else the browser's Last-Event-ID on a
    // reconnect, else now. Each event carries its seq as its id, so a
    // dropped connection resumes without a gap or a repeat.
    let resume = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let mut cursor = filter
        .after
        .or(resume)
        .unwrap_or_else(|| state.logs.last_seq());

    let logs = state.logs.clone();
    let stream = async_stream::stream! {
        // ⚠ 4.3 counted the ring's LENGTH and sent what lay past the last
        // count: once the ring was full its length never grew, and the tail
        // went silent for the rest of the process. Sequence numbers do not
        // stop at the ring's size.
        loop {
            // Ends on its own when the daemon stops, so the bounded drain in
            // main is not spent waiting for a tab that is still open.
            if !stream_stands(&state, &headers, &query) {
                break;
            }
            // Read BEFORE the query: lines that do not match still move the
            // cursor, but only those the query has seen. Read after, a line
            // logged in between would be stepped over unsent.
            let seen_upto = logs.last_seq();
            filter.after = Some(cursor);
            let fresh = logs.query(&filter, usize::MAX);
            cursor = fresh.last().map_or(seen_upto, |e| e.seq.max(seen_upto)).max(cursor);
            for entry in &fresh {
                let data = serde_json::to_string(entry).unwrap_or_default();
                yield Ok::<_, std::convert::Infallible>(
                    axum::response::sse::Event::default()
                        .event("log")
                        .id(entry.seq.to_string())
                        .data(data),
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    };

    axum::response::Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::default())
        .into_response()
}

/// One sample of the headline performance counters.
///
/// The arc_* fields come from the host's ZFS ARC and are excluded from the
/// comparison for that reason; everything else is this node's own.
async fn get_bench_current(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let (base_up, base_down) = {
        let store = state.store.lock().unwrap();
        store.counter("global")
    };
    // Lifetime totals for the global figure -- the petabyte milestones are
    // derived from this column and must never step back at a restart.
    let ((total_up, total_down), (session_up, _session_down), _) = session_and_day(&state);
    let race_torrents = state
        .engines
        .get("race")
        .map(|e| e.manager.len() as i64)
        .unwrap_or(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let hoard_live = live_stats(&state, "hoard");
    let race_live = live_stats(&state, "race");
    let arc = arc_stats();
    let sys = crate::benchsampler::latest_system();

    Json(serde_json::json!({
        "zfs": sys.zfs,
        "has_iowait": sys.has_iowait,
        "read_cache": read_cache_json(),
        "arc_demand_hit_rate_pct": crate::row::num_json(if sys.measured { sys.arc_demand_hit_rate_pct } else { arc.demand_hit_rate_pct }),
        // Over the sampler's last interval: the figures above are ratios since
        // the pool was imported, which a busy minute cannot move.
        "arc_demand_miss_per_sec": crate::row::num_json(sys.arc_demand_miss_per_sec),
        "arc_ghost_hits_per_sec": crate::row::num_json(sys.arc_ghost_hits_per_sec),
        "arc_hit_rate_pct": crate::row::num_json(if sys.measured { sys.arc_hit_rate_pct } else { arc.hit_rate_pct }),
        "arc_miss_per_sec": crate::row::num_json(sys.arc_miss_per_sec),
        "arc_size_bytes": arc.size_bytes,
        "global_downloaded": base_down + total_down,
        "global_uploaded": base_up + total_up,
        "hoard_active": hoard_live.torrents_with_peers,
        "hoard_announce_fail_rate": 0, "hoard_announce_rate": 0,
        "hoard_peers": hoard_live.active_peers,
        "hoard_session_uploaded": 0,
        "hoard_upload_rate": hoard_live.upload_rate,
        "hoard_uploading": hoard_live.torrents_uploading,
        "hoard_with_peers": hoard_live.torrents_with_peers,
        "iowait_pct": crate::row::num_json(sys.iowait_pct), "open_fds": open_fd_count(),
        "race_announce_fail_rate": 0, "race_announce_rate": 0, "race_avg_share": 0,
        "race_download_rate": race_live.download_rate,
        // The peer count. 3.x published the torrent count here, and 4.3 kept
        // it for a graph that might read it -- but no graph does (the charts
        // read `bench_samples`, where this column has always been peers), and
        // the one reader, the Benchmark tab's "Peers Race" card, showed a
        // torrent count under that label.
        "race_peers": race_live.active_peers,
        "race_session_uploaded": session_up,
        "race_torrents": race_torrents,
        "race_upload_rate": race_live.upload_rate,
        "race_uploading": race_live.torrents_uploading,
        // Every engine, the extra ones included, for the live cards.
        "engines": crate::obs::engine_stats(&state.engines)
            .into_iter()
            .map(|s| serde_json::json!({
                "id": s.id, "role": s.role,
                "upload_rate": s.upload_rate, "download_rate": s.download_rate,
                "peers": s.peers, "uploading": s.uploading, "torrents": s.torrents,
            }))
            .collect::<Vec<_>>(),
        "ts": now,
    }))
    .into_response()
}

/// The Hoard strip's figures, one definition for the route, the stream's first
/// frame and its live loop.
fn hoard_stats_value(state: &AppState) -> serde_json::Value {
    let live = live_stats(state, "hoard");
    let cfg = state.cfg();
    let (up, down) = engine_session(state, "hoard");
    serde_json::json!({
        "active_download_rate": live.download_rate,
        "active_peers": live.active_peers,
        "active_upload_rate": live.upload_rate,
        // The mean of ratio over the other seeds, from the 30 s tracker pass;
        // null before it has run or when no torrent qualifies.
        "avg_share": crate::benchsampler::latest_share("hoard"),
        "engine": "hoard",
        "listen_port": cfg.hoard.listen_port,
        "running": true,
        "session_downloaded": down,
        "session_grabbed": state
            .engines
            .get("hoard")
            .map(|e| e.manager.added_this_session())
            .unwrap_or(0),
        "session_ratio": crate::row::num_json(if down > 0 { up as f64 / down as f64 } else { 0.0 }),
        // What the strip shows: lifetime, over what the engine holds. The
        // session one divided Hoard's upload by the little it downloaded.
        "ratio": crate::benchsampler::latest_ratio("hoard"),
        "ratio_uploaded": crate::benchsampler::latest_ratio_parts("hoard").map(|p| p.0),
        "ratio_base": crate::benchsampler::latest_ratio_parts("hoard").map(|p| p.1),
        "session_uploaded": up,
        "stagger_complete": true,
        "swarm_leechers": swarm_leechers_total(state),
        "torrents_announced": announced_count(state, "hoard"),
        "torrents_uploading": live.torrents_uploading,
        "torrents_with_peers": live.torrents_with_peers,
        "total_torrents": state
            .engines
            .get("hoard")
            .map(|e| e.manager.len() as i64)
            .unwrap_or(0),
        "unseeded_peers": live.unseeded_peers,
    })
}

/// The daemon's own read cache, as counters since start plus what it holds.
/// Cumulative on purpose: the page differences two frames for a rate, so no
/// state is kept here and any number of pages can read it.
fn read_cache_json() -> serde_json::Value {
    use std::sync::atomic::Ordering::Relaxed;
    use typhon_engine::disk::readcache as rc;
    let cache = typhon_engine::disk::ReadCache::process();
    serde_json::json!({
        "hits": rc::HIT.load(Relaxed),
        "reads": rc::MISS.load(Relaxed),
        "joined": rc::JOINED.load(Relaxed),
        "bypass": rc::BYPASS.load(Relaxed),
        "prefetch_issued": rc::PREFETCH_ISSUED.load(Relaxed),
        "prefetch_hit": rc::PREFETCH_HIT.load(Relaxed),
        "prefetch_wasted": rc::PREFETCH_WASTED.load(Relaxed),
        "bytes": cache.bytes(),
        "budget_bytes": cache.budget(),
    })
}

/// The host's ZFS ARC figures, read from kstat.
///
/// Host-wide and not this process's, which is why the bench excludes them from
/// its comparison -- but the operator reads them next to the hoard's hit rate,
/// and an unconditional zero there looks like a cache that is not working.
#[derive(Default)]
struct ArcStats {
    size_bytes: i64,
    hit_rate_pct: f64,
    demand_hit_rate_pct: f64,
}

fn arc_stats() -> ArcStats {
    let Ok(text) = std::fs::read_to_string("/proc/spl/kstat/zfs/arcstats") else {
        return ArcStats::default();
    };
    let field = |name: &str| -> f64 {
        text.lines()
            .find(|l| l.split_whitespace().next() == Some(name))
            .and_then(|l| l.split_whitespace().nth(2))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    let hits = field("hits");
    let misses = field("misses");
    let dhits = field("demand_data_hits") + field("demand_metadata_hits");
    let dmisses = field("demand_data_misses") + field("demand_metadata_misses");
    let pct = |h: f64, m: f64| {
        if h + m > 0.0 {
            h / (h + m) * 100.0
        } else {
            0.0
        }
    };
    ArcStats {
        size_bytes: field("size") as i64,
        hit_rate_pct: pct(hits, misses),
        demand_hit_rate_pct: pct(dhits, dmisses),
    }
}

fn open_fd_count() -> i64 {
    std::fs::read_dir("/proc/self/fd")
        .map(|d| d.count() as i64)
        .unwrap_or(0)
}

/// Whether incoming connections can reach each engine, and what was done to
/// get the port forwarded.
///
/// Until 4.4 this answered constants for race and hoard only (`*_connectable:
/// false`, reach `unknown`, 0 peers, `listen_healthy: true`, two made-up
/// sockets) whatever the engines did. Every field is now read off the engine:
///
/// - `listening`: the listener holds its port (`false` after a failed bind);
/// - `listen_port`: the port it holds and announces, a live change included;
/// - `inbound_peers`: peers from outside that opened a connection to it since
///   start. The one proof of reachability nobody can fake: a probe sent from
///   here turns around at our own router or VPN and proves nothing;
/// - `reachable`: `yes` once such a peer came, `no` when nothing listens,
///   else `unproven` -- never "no" for a port nobody has tried yet;
/// - `forward`: who forwards the port -- `upnp` / `natpmp` (the home router,
///   TCP and UDP, with the router's refusal when there is one), `wireguard`
///   (the tunnel's NAT-PMP or manual port), `gluetun`, `none` (nothing asked,
///   with why), `off` (`auto_port_forward = false`), `pending` (not answered
///   yet).
async fn get_port_forward(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let rows = port_forward_rows(&state, &cfg);
    let listen_healthy = !rows.is_empty() && rows.iter().all(|r| r["listening"] == true);
    let all_connectable = !rows.is_empty() && rows.iter().all(|r| r["reachable"] == "yes");
    let ip = state.public_ip.lock().await;
    Json(serde_json::json!({
        "engines": rows,
        "listen_healthy": listen_healthy,
        "all_connectable": all_connectable,
        "ipv6_wanted": cfg.race.enable_ipv6,
        "public_ip": ip.0.clone(),
        "public_ip_v6": ip.1.clone(),
    }))
    .into_response()
}

fn port_forward_rows(state: &AppState, cfg: &Config) -> Vec<serde_json::Value> {
    let mut rows = Vec::new();
    for e in state.engines.engines().iter() {
        let listening = e.listening.load(std::sync::atomic::Ordering::Relaxed);
        let port = e.manager.listen_port_now(e.listen_port);
        let inbound = e.manager.inbound_peers();
        let reachable = if inbound > 0 {
            "yes"
        } else if !listening {
            "no"
        } else {
            "unproven"
        };
        let forward = if e.session.gluetun_port_forward {
            let pending = e.manager.port_pending();
            serde_json::json!({
                "by": "gluetun",
                "external_port": if pending { 0 } else { port },
                "pending": pending,
            })
        } else if let Some(t) = state.engines.wireguard().get(&e.id) {
            serde_json::json!({
                "by": if t.port_forward == "none" { "none" } else { "wireguard" },
                "method": t.port_forward,
                "external_port": t.forwarded_port,
                "error": t.last_error,
                "refused": if t.port_forward == "none" { "this tunnel's provider forwards no port" } else { "" },
            })
        } else if !cfg.auto_port_forward {
            serde_json::json!({"by": "off"})
        } else {
            match crate::portmap::status(&e.id) {
                Some(st) if !st.refused.is_empty() => {
                    serde_json::json!({"by": "none", "refused": st.refused})
                }
                Some(st) => {
                    let mut v = serde_json::to_value(&st).unwrap_or_default();
                    v["by"] = if st.method.is_empty() {
                        "none".into()
                    } else {
                        st.method.clone().into()
                    };
                    v
                }
                None => serde_json::json!({"by": "pending"}),
            }
        };
        rows.push(serde_json::json!({
            "engine": e.id,
            "role": e.role,
            "listening": listening,
            "listen_port": port,
            "inbound_peers": inbound,
            "reachable": reachable,
            "forward": forward,
        }));
    }
    rows
}

// `/api/opt/flags` was here until 4.4: GET published 3.x tuning constants (the
// Go collector's target, flags of the socket between two processes that no
// longer exist) and POST refused every flag. No screen read it, and reporting
// a garbage-collector setting from a binary with no garbage collector was a
// lie, so the route is gone (404) rather than kept for a 3.x client.

/// Metrics compared between two periods.
///
/// The metric set is exactly the one /api/benchmark/current samples, so the two
/// are generated from one list: a metric added to the sampler and forgotten
/// here is a column that silently stops being comparable.
const BENCH_METRICS: &[&str] = &[
    "arc_demand_hit_rate_pct",
    "arc_demand_miss_per_sec",
    "arc_ghost_hits_per_sec",
    "arc_hit_rate_pct",
    "arc_miss_per_sec",
    "arc_size_bytes",
    "global_downloaded",
    "global_uploaded",
    "hoard_active",
    "hoard_announce_fail_rate",
    "hoard_announce_rate",
    "hoard_peers",
    "hoard_session_uploaded",
    "hoard_upload_rate",
    "hoard_uploading",
    "hoard_with_peers",
    "iowait_pct",
    "open_fds",
    "race_announce_fail_rate",
    "race_announce_rate",
    "race_avg_share",
    "race_download_rate",
    "race_peers",
    "race_session_uploaded",
    "race_torrents",
    "race_upload_rate",
    "race_uploading",
];

async fn get_bench_compare(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    // Two periods from three instants: P1 = [start, mid), P2 = [mid, end).
    let f = |k: &str| query_param(&query, k).and_then(|v| v.parse::<f64>().ok());
    let (Some(start), Some(mid), Some(end)) = (f("start"), f("mid"), f("end")) else {
        return bad_request("need start, mid and end (unix seconds)");
    };
    if !(start < mid && mid < end) {
        return bad_request("need start < mid < end");
    }
    let Some(bench) = state.bench.as_ref() else {
        return Json(serde_json::json!({"metrics": null, "p1_count": 0, "p2_count": 0}))
            .into_response();
    };
    let ((n1, s1), (n2, s2)) = {
        let db = bench.lock().unwrap_or_else(|e| e.into_inner());
        match (
            db.period_stats(start, mid, BENCH_METRICS),
            db.period_stats(mid, end, BENCH_METRICS),
        ) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(e), _) | (_, Err(e)) => {
                tracing::warn!("bench compare query failed: {e}");
                return Json(serde_json::json!({"metrics": null, "p1_count": 0, "p2_count": 0}))
                    .into_response();
            }
        }
    };
    // No sample on either side: nothing to compare, which the screen says.
    if n1 == 0 || n2 == 0 {
        return Json(serde_json::json!({"metrics": null, "p1_count": n1, "p2_count": n2}))
            .into_response();
    }
    let side = |n: usize, st: &crate::benchdb::PeriodStat| serde_json::json!({"avg": st.avg, "count": n, "max": st.max, "p95": st.p95});
    let mut metrics = serde_json::Map::new();
    for (i, name) in BENCH_METRICS.iter().enumerate() {
        let (a, b) = (&s1[i], &s2[i]);
        // Relative to P1; a metric at 0 in P1 has no relative change.
        let delta = if a.avg != 0.0 {
            (b.avg - a.avg) / a.avg.abs() * 100.0
        } else {
            0.0
        };
        metrics.insert(
            (*name).to_string(),
            serde_json::json!({"delta_avg_pct": delta, "p1": side(n1, a), "p2": side(n2, b)}),
        );
    }
    Json(serde_json::json!({
        "metrics": serde_json::Value::Object(metrics),
        "p1_count": n1,
        "p2_count": n2,
    }))
    .into_response()
}

#[derive(serde::Serialize)]
struct WireGuardStatus {
    /// The stored provider files: name, address, endpoint, peer public key.
    /// Never a private or preshared key (`wgtunnel::list_confs`).
    configs: Vec<serde_json::Value>,
    directory: String,
    /// What the config asks of each local engine.
    engines: serde_json::Map<String, serde_json::Value>,
    providers: Vec<crate::wgtunnel::Provider>,
    supported: bool,
    /// null, not []: no tunnel has been declared, and 3.x marshals its nil
    /// slice. A client testing `tunnels === null` would take [] for "one tunnel
    /// list that happens to be empty".
    tunnels: Option<Vec<serde_json::Value>>,
    /// Why `supported` is false, naming what to change. null when it is true.
    unsupported_reason: Option<&'static str>,
}

/// Managed WireGuard: the stored files, what each engine is asked to use,
/// and what the tunnels are doing right now.
///
/// "Right now" is asked of `wg` at each call -- the newest handshake and the
/// endpoint -- because a tunnel that came up at boot can have stopped
/// carrying anything since, and the page exists to show that.
async fn get_wireguard(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();

    let dir = crate::wgtunnel::conf_dir(&cfg.daemon.data_dir);
    let directory = dir.to_string_lossy().into_owned();
    let support = crate::wgtunnel::support();

    let mut engines = serde_json::Map::new();
    for e in cfg.local_engines() {
        let s = &e.session;
        engines.insert(
            e.id.clone(),
            serde_json::json!({
                "enabled": s.wireguard_enabled == Some(true),
                // The block's three choices: "tunnel", "direct" (the default
                // route on purpose) or "none" (blocked by the kill switch).
                "assignment": crate::killswitch::wg_assignment(&e.session),
                "config_file": s.wireguard_config,
                "provider": s.wireguard_provider,
                "manual_port": s.wireguard_port,
                "port_forward": s.wireguard_port_forward,
                "device": crate::wgtunnel::device_name(&e.id),
            }),
        );
    }

    let known = state.engines.wireguard().all();
    let tunnels = if known.is_empty() {
        None
    } else {
        let live = tokio::task::spawn_blocking(move || {
            known
                .into_iter()
                .map(|t| {
                    let now = crate::wgtunnel::live(&mut crate::wgtunnel::System, &t.device);
                    (t, now)
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        Some(
            live.into_iter()
                .map(|(t, now)| {
                    let (age, endpoint) = now.clone().unwrap_or((None, String::new()));
                    serde_json::json!({
                        "engine": t.engine,
                        "device": t.device,
                        "provider": t.provider,
                        "provider_label": t.provider_label,
                        "config_file": t.config_file,
                        "created": t.created,
                        "present": now.is_some(),
                        "up": age.is_some_and(|a| a < crate::wgtunnel::HANDSHAKE_FRESH_SECS),
                        "handshake_age_seconds": age,
                        "endpoint": endpoint,
                        "forwarded_port": t.forwarded_port,
                        "port_forward": t.port_forward,
                        "degraded": t.degraded,
                        "last_error": t.last_error,
                        "dns": t.dns,
                        "dns_leak": t.dns_leak,
                    })
                })
                .collect(),
        )
    };

    // A struct all the way down. Putting the providers inside json! would
    // sort their fields to ID, Label, Note, PortForward -- right bytes, wrong
    // order.
    Json(WireGuardStatus {
        configs: crate::wgtunnel::list_confs(&dir),
        directory,
        engines,
        providers: crate::wgtunnel::providers(),
        supported: support.is_ok(),
        tunnels,
        unsupported_reason: support.err(),
    })
    .into_response()
}

/// Store a provider `.conf`: multipart (field `file`, its file name kept) or
/// a raw body with `?name=provider.conf`.
///
/// Parsed before it is written, stored at 0600 in `<data_dir>/wireguard`, and
/// never sent back: the answer carries the address and the endpoint, the
/// keys stay on disk. Storing needs no privilege, so it is accepted even
/// where tunnels cannot be brought up: the file is then ready for a host
/// that can.
async fn post_wireguard_config_upload(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    request: axum::extract::Request,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let bad = |msg: String| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": msg})),
        )
            .into_response()
    };

    let multipart = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/"));
    let (name, bytes) = if multipart {
        use axum::extract::FromRequest;
        let Ok(mut form) = axum::extract::Multipart::from_request(request, &()).await else {
            return bad("the upload is not a readable multipart form".into());
        };
        let mut found = None;
        while let Ok(Some(field)) = form.next_field().await {
            if field.name() == Some("file") {
                let name = field.file_name().unwrap_or_default().to_string();
                match field.bytes().await {
                    Ok(b) => found = Some((name, b.to_vec())),
                    Err(e) => return bad(format!("the file could not be read: {e}")),
                }
                break;
            }
        }
        match found {
            Some(f) => f,
            None => return bad("no file in the form: send it as the field \"file\"".into()),
        }
    } else {
        let name = query_param(&query, "name").unwrap_or_default();
        match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
            Ok(b) => (name, b.to_vec()),
            Err(_) => return bad("the file is larger than 64 KiB: not a WireGuard config".into()),
        }
    };
    if name.trim().is_empty() {
        return bad("no file name: pass ?name=provider.conf or upload a named file".into());
    }
    if bytes.len() > 64 * 1024 {
        return bad("the file is larger than 64 KiB: not a WireGuard config".into());
    }

    let dir = crate::wgtunnel::conf_dir(&cfg.daemon.data_dir);
    match crate::wgtunnel::store_conf(&dir, &name, &bytes) {
        Ok((name, conf)) => {
            let r = crate::wgtun::redacted(&conf);
            tracing::info!(file = %name, "wireguard: provider file stored");
            // Its tunnel goes on with the file of before.
            if state.cfg().local_engines().iter().any(|e| {
                e.session.wireguard_enabled == Some(true) && e.session.wireguard_config == name
            }) {
                state.restart_wait.add("wireguard");
            }
            Json(serde_json::json!({
                "status": "ok",
                "name": name,
                "address": r.addresses.join(", "),
                "endpoint": r.peers.first().map(|p| p.endpoint.clone()).unwrap_or_default(),
                "note": "Stored. Pick it for an engine below, then save the tunnels.",
            }))
            .into_response()
        }
        Err(e) => bad(e),
    }
}

/// Assign tunnels to engines: `{"engines":[{"engine_id","enabled",
/// "config_file","provider","manual_port","port_forward"}]}`.
///
/// Written to each engine's section (`wireguard_*`), and the node switched
/// to the WireGuard mode when any tunnel is on -- which removes the keys of
/// the other modes, as saving a mode always does. Refused, with the reason,
/// on a host that cannot bring a tunnel up: answering 200 there would leave
/// an engine pinned to a device that will never exist.
// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
async fn post_wireguard_engines(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let bad = |status: StatusCode, msg: String| {
        (status, Json(serde_json::json!({"error": msg}))).into_response()
    };

    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let Some(list) = parsed
        .get("engines")
        .and_then(|v| v.as_array())
        .filter(|l| !l.is_empty())
    else {
        return bad(StatusCode::BAD_REQUEST, "no engines in the request".into());
    };
    let local: Vec<String> = cfg.local_engines().into_iter().map(|e| e.id).collect();
    let dir = crate::wgtunnel::conf_dir(&cfg.daemon.data_dir);

    // Per engine: the keys written, and the keys removed.
    let mut rows: Vec<(String, Vec<(String, String)>, Vec<&'static str>)> = Vec::new();
    let mut files_in_use: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let q = crate::tomledit::quote_toml_key;
    for e in list {
        let txt = |k: &str| {
            e.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let id = txt("engine_id");
        if !local.contains(&id) {
            return bad(StatusCode::BAD_REQUEST, format!("unknown engine {id:?}"));
        }
        // Three choices: a tunnel, "direct" (the default route on purpose)
        // or "none" (unassigned: the kill switch blocks it). A caller that
        // predates them sends `enabled` alone, and unticked meant direct.
        let enabled_flag = e.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
        let assignment = match e.get("assignment").and_then(|v| v.as_str()).map(str::trim) {
            None | Some("") => {
                if enabled_flag {
                    "tunnel"
                } else {
                    "direct"
                }
            }
            Some(a @ ("tunnel" | "direct" | "none")) => a,
            Some(other) => {
                return bad(
                    StatusCode::BAD_REQUEST,
                    format!("{id}: assignment {other:?} is not tunnel, direct or none"),
                )
            }
        };
        let enabled = assignment == "tunnel";
        let file = txt("config_file");
        let provider = txt("provider");
        let mode = txt("port_forward").to_ascii_lowercase();
        let port = e.get("manual_port").and_then(|v| v.as_i64()).unwrap_or(0);
        if !(0..=65535).contains(&port) {
            return bad(
                StatusCode::BAD_REQUEST,
                format!("the {id} port must be between 1 and 65535"),
            );
        }
        if !["", "manual", "off", "none", "natpmp"].contains(&mode.as_str()) {
            return bad(
                StatusCode::BAD_REQUEST,
                format!("unknown port forwarding {mode:?}"),
            );
        }
        if enabled {
            if file.is_empty() {
                return bad(
                    StatusCode::BAD_REQUEST,
                    format!("{id}: pick a configuration file"),
                );
            }
            if let Err(err) = crate::wgtunnel::load_conf(&dir, &file) {
                return bad(StatusCode::BAD_REQUEST, format!("{id}: {err}"));
            }
            if crate::wgtunnel::provider(&provider).is_none() {
                return bad(
                    StatusCode::BAD_REQUEST,
                    format!("{id}: pick the provider the file comes from"),
                );
            }
            // One file, one tunnel: two engines on one file share an address
            // and a forwarded port, and the provider sees one client twice.
            if files_in_use.contains(&file) {
                return bad(
                    StatusCode::BAD_REQUEST,
                    format!("{file} is already used by another engine: one file per engine"),
                );
            }
            files_in_use.push(file.clone());
            let pf = crate::wgtunnel::port_forward_of(&provider, &mode);
            if pf == crate::wgtunnel::PortForward::Manual && port == 0 {
                warnings.push(format!("{id}: no port typed. This engine takes no incoming connection until the provider's port is entered."));
            }
            if pf == crate::wgtunnel::PortForward::None {
                warnings.push(format!("{id}: no port is forwarded for this provider. This engine takes no incoming connection."));
            }
        }
        // `wireguard_enabled` is written only as `true`: a written `false`
        // is how the old tick box said "direct", and is read that way.
        let mut set = vec![
            ("wireguard_config".to_string(), q(&file)),
            ("wireguard_provider".to_string(), q(&provider)),
            ("wireguard_port".to_string(), port.to_string()),
            ("wireguard_port_forward".to_string(), q(&mode)),
        ];
        let del: Vec<&'static str> = match assignment {
            "tunnel" => {
                set.insert(0, ("wireguard_enabled".into(), "true".into()));
                vec!["allow_direct"]
            }
            "direct" => {
                set.push(("allow_direct".into(), "true".into()));
                vec!["wireguard_enabled"]
            }
            _ => vec!["wireguard_enabled", "allow_direct"],
        };
        // Shown as "none" because its way out cannot be read: sent back, that
        // is not a choice, and its block stays as it is.
        if assignment == "none" && !cfg.unreadable_way_out(&id).is_empty() {
            continue;
        }
        if assignment == "none" {
            warnings.push(format!("{id}: no tunnel and not direct. The kill switch keeps this engine off the network until it is given one."));
        }
        rows.push((id, set, del));
    }
    let any_on = !files_in_use.is_empty();
    if any_on {
        if let Err(why) = crate::wgtunnel::support() {
            return bad(StatusCode::CONFLICT, why.to_string());
        }
    }

    let extra_ids: Vec<String> = local
        .iter()
        .filter(|id| *id != "race" && *id != "hoard")
        .cloned()
        .collect();
    let ok = edit_config(&state, |doc| {
        let mut out = doc.to_string();
        for (id, kv, del) in &rows {
            if id == "race" || id == "hoard" {
                out = crate::tomledit::set_toml_table(&out, id, kv)?;
                for k in del {
                    out = crate::tomledit::delete_toml_key(&out, id, k);
                }
            } else {
                for (k, v) in kv {
                    if let Some(next) = crate::tomledit::set_agent_session_key(&out, id, k, v) {
                        out = next;
                    }
                }
                for k in del {
                    if let Some(next) = crate::tomledit::delete_agent_session_key(&out, id, k) {
                        out = next;
                    }
                }
            }
        }
        if any_on {
            for key in crate::netmode::cleared_keys("wireguard") {
                for section in ["race", "hoard"] {
                    out = crate::tomledit::delete_toml_key(&out, section, key);
                }
                for id in &extra_ids {
                    out = crate::config::drop_engine_key(&out, id, key);
                }
            }
            out = crate::tomledit::set_toml_table(
                &out,
                "network",
                &[("mode".to_string(), q("wireguard"))],
            )?;
            // Choosing the network through this block is the confirmation.
            out = crate::tomledit::delete_toml_key(&out, "network", "mode_unconfirmed");
        }
        Ok(out)
    });
    if !ok {
        return bad(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the config could not be written".into(),
        );
    }
    let now = state.cfg();
    warnings.extend(crate::netmode::unreadable_ways_out(&now));
    let running: Vec<(String, crate::config::Session)> = state
        .engines
        .engines()
        .iter()
        .map(|e| (e.id.clone(), e.session.clone()))
        .collect();
    let restart_required = crate::netmode::restart_required(&now, &running)
        || crate::killswitch::blocking_changed(&now, &state.engines);
    // Never taken back: a file replaced for a tunnel in use waits too.
    if restart_required {
        state.restart_wait.add("wireguard");
    }
    tracing::info!(
        tunnels = files_in_use.len(),
        restart_required,
        "wireguard: tunnel assignments saved"
    );
    Json(serde_json::json!({
        "status": "ok",
        "restart_required": restart_required,
        "warnings": warnings,
        "note": if restart_required {
            "Saved. The tunnels come up at the next restart, before the engines start."
        } else {
            "Saved. Nothing changes for the running engines."
        },
    }))
    .into_response()
}

// ---------------------------------------------------------------------------
// Writes -- the qBittorrent shim
// ---------------------------------------------------------------------------
//
// These are the endpoints the *arr stack, cross-seed and autobrr call. None of
// them reports a mismatch: a wrong answer here does not raise an error
// anywhere, it just makes the library drift. So the write bench compares the
// STORE after each sequence, not only the responses.

use axum::extract::Form;
use std::collections::BTreeMap;

/// A form body, kept generic: qBit sends a flat map and the field set varies
/// per endpoint.
type Fields = BTreeMap<String, String>;

fn split_list(raw: &str) -> Vec<String> {
    raw.split(&[',', '|'][..])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// The answer to a write the store refused: 503, with what the store said.
///
/// A change that was not written must not be acknowledged. These routes used
/// to drop the store's error (`let _ =`) and answer 2xx, so a client was told
/// "created" for a category that never reached the disk.
fn store_refused(state: &AppState, what: &str, e: impl std::fmt::Display) -> Response {
    tracing::warn!(error = %e, "{what}: the store refused the write");
    let response = (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({"error": format!("{what}: the store refused the write: {e}")})),
    )
        .into_response();
    // Asked for in the background, without waiting: the next request finds
    // the connections reopened, if they were the problem; this one is already
    // answered, and a ping on a frozen mount is not made on its path.
    state.store.heal();
    response
}

/// Read the category document, mutate it, write it back.
///
/// Round-tripping the whole document rather than patching one key keeps the
/// shape 3.x wrote: the file carries fields this build does not model, and a
/// rewrite from a typed struct would drop them.
fn edit_categories<F>(state: &AppState, mutate: F) -> anyhow::Result<()>
where
    F: FnOnce(&mut serde_json::Map<String, serde_json::Value>),
{
    let cfg = state.cfg();
    let store = state.store.lock().unwrap();
    let raw = store
        .meta_doc_checked("categories")?
        .filter(|d| !d.is_empty())
        .or_else(|| {
            let path = std::path::Path::new(&cfg.daemon.data_dir).join("categories.json");
            std::fs::read_to_string(path).ok()
        })
        .unwrap_or_else(|| "{}".to_string());

    let mut doc: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&raw).unwrap_or_default();
    mutate(&mut doc);

    // Written exactly as 3.x writes it: json.MarshalIndent(map, "", "  ").
    // Two spaces, outer keys sorted (a Go map), inner keys in the categoryJSON
    // declaration order -- save_path before mode. The write bench caught this:
    // all nine responses matched while the stored document differed, which is
    // the entire reason that bench compares the store.
    let typed: std::collections::BTreeMap<String, StoredCategory> = doc
        .into_iter()
        .map(|(name, body)| {
            let stored = stored_from(&name, body);
            (name, stored)
        })
        .collect();
    store.put_meta("categories", &indent_two(&typed))?;
    Ok(())
}

/// serde_json's pretty printer uses two spaces, like Go's MarshalIndent here.
fn indent_two<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

/// One category as it is STORED, in the Go struct's declaration order.
///
/// A struct, not a serde_json::Map: Map is a BTreeMap, so inserting the keys in
/// the right order still writes them sorted. That is the same trap as
/// `json!`, and it survived one round of fixing here because the indentation
/// looked right while the order was not.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct StoredCategory {
    // Defaults, or an entry that lacks one of the two would not read at all.
    #[serde(default)]
    save_path: String,
    #[serde(default)]
    mode: String,
    /// Where this category's torrents go when they have to leave the race disk
    /// but still owe their tracker seeding time. Empty means there is nowhere
    /// to move them, so under pressure they can only be deleted once the
    /// obligation is paid.
    ///
    /// ⚠ A field added to `Category` and not here is SILENTLY DROPPED: this is
    /// the struct the write path normalises through, and anything it does not
    /// know about disappears on the next save. Measured: drain_action came back
    /// from the API as absent after a PUT that carried it, with a 200 and no
    /// error anywhere.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    graduate_to: String,
    /// See `Category::transit`. Listed here because of the warning above: left
    /// out, a transit area would quietly stop being one at the next save.
    #[serde(default, skip_serializing_if = "is_false")]
    transit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agents: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    placement: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    strategy: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    min_free_bytes: i64,
    /// See `Category::targets`, `spread` and `reserve_bytes`. Listed here for
    /// the reason given above: a field this struct does not know is dropped at
    /// the next save, which for these three would quietly end a spread.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    targets: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    spread: String,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    reserve_bytes: u64,
    /// See `Category::seed_only`; listed here or the next save drops it.
    #[serde(default, skip_serializing_if = "is_false")]
    seed_only: bool,
    /// See `Category::skip_files`; the same.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skip_files: Vec<String>,
}

/// How long the store is let go between two packets of a bulk verb: enough for
/// whoever waits for it to be served.
const PACKET_PAUSE: std::time::Duration = std::time::Duration::from_millis(1);

/// `writes` over all of `hashes`, a packet at a time: one commit each, all of
/// a packet or none of it, and the store let go between two. One hold for the
/// whole catalogue (`hashes=all`) kept every other request waiting for it.
fn in_packets(
    state: &AppState,
    hashes: &[String],
    writes: impl Fn(&crate::store::Store, &[String]) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    for (i, packet) in hashes.chunks(crate::selection::BULK_TX).enumerate() {
        if i > 0 {
            std::thread::sleep(PACKET_PAUSE);
        }
        let store = state.store.lock().unwrap();
        store.in_one_commit(|store| writes(store, packet))?;
    }
    Ok(())
}

/// Run a bulk verb of the shim away from the threads that serve requests: it
/// waits for the store and sleeps between its packets.
async fn bulk_verb(
    state: &AppState,
    form: Fields,
    verb: impl FnOnce(&AppState, &Fields) -> anyhow::Result<()> + Send + 'static,
) -> anyhow::Result<()> {
    let state = state.clone();
    tokio::task::spawn_blocking(move || verb(&state, &form))
        .await
        .map_err(|e| anyhow::anyhow!("the bulk write stopped: {e}"))?
}

/// Apply a tag change to every torrent named in `hashes`.
fn retag(state: &AppState, form: &Fields, add: bool) -> anyhow::Result<()> {
    let tags = split_list(form.get("tags").map(String::as_str).unwrap_or(""));
    let hashes = qbit_hashes(state, form);
    if add {
        state.store.lock().unwrap().register_tags(&tags)?;
    }

    in_packets(state, &hashes, |store, packet| {
        for prefix in packet {
            let Some(hash) = store.resolve_hash(prefix) else {
                continue;
            };
            store.edit_tags_each(&hash, |current| {
                for tag in &tags {
                    current.retain(|t| t != tag);
                    if add {
                        current.push(tag.clone());
                    }
                }
                current.sort();
                current.dedup();
            })?;
        }
        Ok(())
    })
}

/// Pause or resume. The store carries the user's intent; the engine follows.
/// Carry a pause decision down to the engine that is moving the bytes.
///
/// The store column is the durable INTENT; `is_paused` on the engine is what
/// actually stops a transfer. Writing only the first is what let a paused
/// torrent keep downloading at 8 MB/s while the interface said "stopped": the
/// state shown is derived from the intent (`row::derive_state`), so it agreed
/// with the click and not with the disk, and nothing anywhere disagreed.
///
/// Quiet when the torrent is not in that engine. A row can name a session this
/// process does not run -- a catalogue outlives a config change -- and that is
/// not an error worth a log line on every bulk pause.
///
/// The operator's stop (UI, API, qBittorrent shim): it calls a check off
/// (`stop_torrent_by_user`). A stop nobody clicked uses
/// `apply_automatic_pause_to_engine`.
pub(crate) fn apply_pause_to_engine(state: &AppState, engine_id: &str, hash: &str, paused: bool) {
    apply_pause(state, engine_id, hash, paused, true);
}

/// `apply_pause_to_engine` for a stop the user did not make at that moment
/// (a rule's pause): the torrent stops, and a check the user asked for goes
/// on, as with the queue managers' and the share-limit worker's stops.
pub(crate) fn apply_automatic_pause_to_engine(
    state: &AppState,
    engine_id: &str,
    hash: &str,
    paused: bool,
) {
    apply_pause(state, engine_id, hash, paused, false);
}

fn apply_pause(state: &AppState, engine_id: &str, hash: &str, paused: bool, by_user: bool) {
    let Some(info_hash) = crate::store::hex20(hash) else {
        return;
    };
    let Some(engine) = state.engines.engines().iter().find(|e| e.id == engine_id) else {
        return;
    };
    let _ = if paused {
        if by_user {
            // A stop is a stop: a check queued or under way is called off,
            // not left to run and show the torrent as checking.
            engine.manager.stop_torrent_by_user(&info_hash)
        } else {
            engine.manager.stop_torrent(&info_hash)
        }
    } else {
        // Through the path claim: a torrent still downloading must not write
        // into a file another torrent reads.
        match engine.manager.get(&info_hash) {
            Some(t) => crate::pathclaim::guarded_start(state, engine_id, &t),
            None => Ok(()),
        }
    };
}

/// Apply one decision to every engine holding a copy of this torrent.
///
/// The qBittorrent shim has no engine to name: *arr clients do not know
/// engines exist, and the store keeps one row per copy. Pausing the intent
/// everywhere while stopping only one copy would leave the others seeding
/// under a row that says stopped.
fn apply_pause_everywhere(state: &AppState, hash: &str, paused: bool) {
    let ids: Vec<String> = state
        .engines
        .engines()
        .iter()
        .map(|e| e.id.clone())
        .collect();
    for id in ids {
        apply_pause_to_engine(state, &id, hash, paused);
    }
}

fn set_paused(state: &AppState, form: &Fields, paused: bool) -> anyhow::Result<()> {
    let hashes = qbit_hashes(state, form);
    // `hashes=all` is every torrent: a packet at a time, one transaction each,
    // and the engine follows each packet, so what the store says and what the
    // engine does never part for long.
    for (i, packet) in hashes.chunks(crate::selection::BULK_TX).enumerate() {
        if i > 0 {
            std::thread::sleep(PACKET_PAUSE);
        }
        let resolved: Vec<String> = {
            let store = state.store.lock().unwrap();
            let resolved: Vec<String> = packet
                .iter()
                .filter_map(|prefix| store.resolve_hash(prefix))
                .collect();
            store.set_paused_everywhere_batch(&resolved, paused)?;
            resolved
        };
        // Outside the store lock: stopping a torrent touches the engine and
        // the DHT, and holding the database while doing it would serialise
        // every other request behind a bulk pause.
        for hash in resolved {
            apply_pause_everywhere(state, &hash, paused);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Writes -- the native API
// ---------------------------------------------------------------------------

use axum::extract::Path;

/// Resolve a path info-hash inside the hoard session, or answer as 3.x does.
///
/// The message differs per route and that is not cosmetic: "torrent not found"
/// and "torrent not in hoard: X" tell an operator two different things, and the
/// UI shows the string.
// The error is an axum Response returned as it is; boxing it would touch every caller.
#[allow(clippy::result_large_err)]
fn resolve_in_hoard(
    state: &AppState,
    engine: &str,
    prefix: &str,
    message: &str,
) -> Result<String, Response> {
    let store = state.store.lock().unwrap();
    store.resolve_hash_in(engine, prefix).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": message.replace("{}", prefix)})),
        )
            .into_response()
    })
}

macro_rules! torrent_write {
    ($name:ident, $fallback:expr, $message:expr, $ok:expr, $body:expr) => {
        async fn $name(
            State(state): State<AppState>,
            Path(info_hash): Path<String>,
            RawQuery(query): RawQuery,
            headers: HeaderMap,
            body: String,
        ) -> Response {
            let query = query.unwrap_or_default();
            guard!(state, headers, query);
            // Which copy. `?agent=` carries the row the operator clicked, so a
            // torrent seeded from three engines is paused in the one they
            // pointed at instead of whichever the lookup happened to find.
            //
            // ⚠⚠ The fallback is the engine THIS ROUTE NAMES, not the constant
            // "hoard" it used to be. The front end's category call carries no
            // query at all -- `fetch(`/api/${mode}/torrents/${hash}/category`)`
            // -- so with a hardcoded fallback the engine in the path was
            // ignored: labelling a race torrent aimed the write at hoard. On a
            // torrent only race held that was a 404 for something that plainly
            // existed; on one held by both, the label landed on the wrong copy
            // and the answer was still `{"status":"ok"}`.
            let engine = engine_param(&query, $fallback);
            let hash = match resolve_in_hoard(&state, &engine, &info_hash, $message) {
                Ok(h) => h,
                Err(response) => return response,
            };
            let apply: fn(&AppState, &str, &str, &str) -> anyhow::Result<()> = $body;
            if let Err(e) = apply(&state, &hash, &body, &engine) {
                return store_refused(&state, stringify!($name), e);
            }
            let ok: fn(&str) -> serde_json::Value = $ok;
            Json(ok(&info_hash)).into_response()
        }
    };
}

torrent_write!(
    hoard_pause_one,
    "hoard",
    "torrent not found",
    |_ih: &str| serde_json::json!({"status": "ok"}),
    |state: &AppState, hash: &str, _body: &str, engine: &str| {
        state.store.lock().unwrap().set_paused(hash, engine, true)?;
        apply_pause_to_engine(state, engine, hash, true);
        Ok(())
    }
);

torrent_write!(
    hoard_resume_one,
    "hoard",
    "torrent not found",
    |_ih: &str| serde_json::json!({"status": "ok"}),
    |state: &AppState, hash: &str, _body: &str, engine: &str| {
        state
            .store
            .lock()
            .unwrap()
            .set_paused(hash, engine, false)?;
        apply_pause_to_engine(state, engine, hash, false);
        Ok(())
    }
);

// Force download starts the torrent too, through the path claim, as
// qBittorrent's force start does: the pin alone left a stopped one stopped.
torrent_write!(
    hoard_pin_one,
    "hoard",
    "torrent not in hoard: {}",
    |ih: &str| serde_json::json!({"info_hash": ih, "pinned": true, "status": "ok"}),
    |state: &AppState, hash: &str, _body: &str, engine: &str| {
        {
            let store = state.store.lock().unwrap();
            store.set_pinned(hash, engine, true)?;
            store.set_paused(hash, engine, false)?;
        }
        apply_pause_to_engine(state, engine, hash, false);
        Ok(())
    }
);

/// Unpin, which unlike pin accepts a torrent from ANY session.
///
/// 3.x checks hoard membership on pin and not on unpin. That asymmetry is
/// almost certainly an oversight, but it is observable -- unpinning a race
/// torrent answers 200 there -- so it is reproduced rather than tidied up.
/// Worth fixing on purpose later, in one direction or the other.
async fn hoard_unpin_one(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let written = {
        let store = state.store.lock().unwrap();
        match store.resolve_hash(&info_hash) {
            Some(hash) => store.set_pinned_everywhere(&hash, false),
            None => Ok(()),
        }
    };
    if let Err(e) = written {
        return store_refused(&state, "unpin", e);
    }
    Json(serde_json::json!({
        "info_hash": info_hash, "pinned": false, "status": "ok",
    }))
    .into_response()
}

// ---------------------------------------------------------------------------
// Category, and where the data lives
// ---------------------------------------------------------------------------

/// What changing a torrent's category would do, decided before anything moves.
enum CategoryChange {
    /// The data is already where the category wants it: a label write.
    Relabel,
    /// The data moves inside the engine that holds it.
    Move {
        plan: crate::jobsrun::MovePlan,
        name: String,
        total: i64,
    },
    /// The category belongs to another engine: a graduation carries it there.
    Graduate {
        to: String,
        plan: crate::jobsrun::MovePlan,
        name: String,
        total: i64,
    },
}

/// Work out a category change for the copy of `hash` held by `engine`.
///
/// The target engine: the one holding the torrent when its ROLE is what the
/// category's mode asks for -- a torrent in a VPN-bound hoard engine stays in
/// it -- and otherwise the engine the category places new torrents in.
// The error is an axum Response returned as it is; boxing it would touch every caller.
#[allow(clippy::result_large_err)]
fn category_change(
    state: &AppState,
    engine: &str,
    hash: &str,
    category: &str,
) -> Result<CategoryChange, Response> {
    category_change_checked(state, engine, hash, category).map_err(|(code, msg)| {
        if code == StatusCode::NOT_FOUND {
            not_found()
        } else {
            (code, Json(serde_json::json!({"error": msg}))).into_response()
        }
    })
}

/// `category_change`, its refusal as a status and a sentence, for a caller
/// that is not a route (a workflow action).
fn category_change_checked(
    state: &AppState,
    engine: &str,
    hash: &str,
    category: &str,
) -> Result<CategoryChange, (StatusCode, String)> {
    let refuse = |code: StatusCode, msg: String| (code, msg);
    let Some(cat) = category_entry(state, category) else {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            format!("unknown category {category:?}"),
        ));
    };
    if cat.save_path.is_empty() {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            format!("category {category:?} has no save path to move the data to"),
        ));
    }
    let Some(torrent) = find_copy(state, engine, hash) else {
        return Err(refuse(StatusCode::NOT_FOUND, "torrent not found".into()));
    };
    let role = role_of_engine(state, engine).unwrap_or_default();
    let target = if category_fits_role(&cat, &role) {
        engine.to_string()
    } else {
        placement(state, category, "").0
    };
    let dest = crate::jobsrun::category_destination(&torrent, std::path::Path::new(&cat.save_path));
    let plan = crate::jobsrun::plan_move_checked(state, &torrent, &dest);
    let (name, total) = (torrent.meta.name.clone(), torrent.meta.total_size as i64);
    Ok(if target != engine {
        CategoryChange::Graduate {
            to: target,
            plan,
            name,
            total,
        }
    } else if plan.is_noop() {
        CategoryChange::Relabel
    } else {
        CategoryChange::Move { plan, name, total }
    })
}

/// `POST /api/{hoard,race}/torrents/:hash/category`.
///
/// `{"category": c}` relabels. With `"move_files": true` the data follows the
/// category's save path: 202 and a job when bytes have to move, 200 when they
/// are already there, and 409 with `reason: "hardlinks"` when the move would
/// copy hardlinked files across filesystems -- the UI asks, then resends with
/// `"allow_breaking_hardlinks": true`.
///
/// ⚠ Until this handler, `move_files` was read by nobody. The route answered a
/// relabel with `{"status":"ok"}`, the UI repainted the row as moved, and the
/// files stayed where they were -- every "Move to category" since the Rust
/// port. A field the client sends is either honoured or refused, never dropped.
async fn post_category(
    state: &AppState,
    info_hash: &str,
    query: &str,
    body: &str,
    fallback: &str,
) -> Response {
    let engine = engine_param(query, fallback);
    let hash = match resolve_in_hoard(state, &engine, info_hash, "torrent not found") {
        Ok(h) => h,
        Err(r) => return r,
    };
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let category = v
        .get("category")
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    let move_files = v
        .get("move_files")
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    let allow = v
        .get("allow_breaking_hardlinks")
        .and_then(|b| b.as_bool())
        .unwrap_or(false);

    let relabel = |moved: bool| {
        let written = state
            .store
            .lock()
            .unwrap()
            .set_category_in(&hash, &engine, &category);
        // The engine was already a parameter here, ignored as `_engine`, so the
        // native API relabelled every copy of a torrent it was given one of.
        if let Err(e) = written {
            return store_refused(state, "category", e);
        }
        Json(serde_json::json!({"status": "ok", "moved": moved})).into_response()
    };
    if !move_files {
        return relabel(false);
    }
    if category.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "moving needs a category to move to"})),
        )
            .into_response();
    }
    let change = match category_change(state, &engine, &hash, &category) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (plan, name, total, to) = match change {
        CategoryChange::Relabel => return relabel(false),
        CategoryChange::Move { plan, name, total } => (plan, name, total, None),
        CategoryChange::Graduate {
            to,
            plan,
            name,
            total,
        } => (plan, name, total, Some(to)),
    };
    queue_data_move(
        state, &hash, &engine, &category, plan, &name, total, to, allow,
    )
}

/// Check a planned move and queue it: 202 and a job, or 409 with the reason.
///
/// `to` names another engine for a graduation, `None` keeps the torrent where
/// it is. An empty `category` leaves the label alone.
#[allow(clippy::too_many_arguments)]
fn queue_data_move(
    state: &AppState,
    hash: &str,
    engine: &str,
    category: &str,
    plan: crate::jobsrun::MovePlan,
    name: &str,
    total: i64,
    to: Option<String>,
    allow: bool,
) -> Response {
    match queue_data_move_core(state, hash, engine, category, plan, name, total, to, allow) {
        Ok(v) => (StatusCode::ACCEPTED, Json(v)).into_response(),
        Err((code, v)) => (code, Json(v)).into_response(),
    }
}

/// Held while a move or graduation is checked for room and queued: see
/// `queue_data_move_core`. Its own lock, so that the store is not held for it.
static MOVE_QUEUING: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
thread_local! {
    /// How long a test thread waits between the room check and the queuing.
    pub(crate) static QUEUING_PAUSE: std::cell::Cell<Option<std::time::Duration>> =
        const { std::cell::Cell::new(None) };
}

// Every argument is a distinct input the caller already holds; a parameter struct would only move the list.
#[allow(clippy::too_many_arguments)]
fn queue_data_move_core(
    state: &AppState,
    hash: &str,
    engine: &str,
    category: &str,
    plan: crate::jobsrun::MovePlan,
    name: &str,
    total: i64,
    to: Option<String>,
    allow: bool,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    // Whoever asked (a client's location, a stored category's folder, a
    // graduation target), the data lands under a download root or not at all.
    if let Err(why) = crate::pathroots::confine_save_path(state, &plan.new_root.to_string_lossy()) {
        return Err((StatusCode::FORBIDDEN, serde_json::json!({"error": why})));
    }
    // Refused whatever the operator agrees to: these are not a cost to accept
    // but a move that would damage something that is not this torrent.
    if let Some((reason, why)) = plan.refusal() {
        return Err((
            StatusCode::CONFLICT,
            serde_json::json!({"error": why, "reason": reason, "plan": plan.summary()}),
        ));
    }
    if let (Some(target), Some(t)) = (
        to.as_deref().and_then(|to| state.engines.get(to)),
        find_copy(state, engine, hash),
    ) {
        if crate::engines::refuses_skipped_files(target, &t) {
            return Err((
                StatusCode::CONFLICT,
                serde_json::json!({"error": crate::engines::RACE_SKIPS_NO_FILE}),
            ));
        }
    }
    let (hl_files, hl_bytes) = plan.hardlinked();
    if hl_files > 0 && !allow {
        return Err((
            StatusCode::CONFLICT,
            serde_json::json!({
                "error": "moving would break hardlinks",
                "reason": "hardlinks",
                "hardlinked_files": hl_files,
                "hardlinked_bytes": hl_bytes,
                "plan": plan.summary(),
            }),
        ));
    }
    // ⭐ The check of the room and the queuing of the job (with the room it
    // reserves) are one step. Apart, two requests at once both read the same
    // free space and the same reservations, both fit, and together they do
    // not. Held only for that: a statvfs, two short store reads and the job's
    // insert, never the copy itself, and not the store's own lock across them.
    let _one_at_a_time = MOVE_QUEUING.lock().unwrap_or_else(|e| e.into_inner());
    let already = || {
        (
            StatusCode::CONFLICT,
            serde_json::json!({"error": "a move is already queued or running for this torrent"}),
        )
    };
    // Before the room: what this torrent's own job reserves would count
    // against it, and the answer would be "no space" for a move under way.
    let pending = {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        store.job_pending_for("graduate", hash) || store.job_pending_for("move_data", hash)
    };
    if pending {
        return Err(already());
    }
    // What this copy needs, on top of what the moves already queued to the
    // same volume will take: each of them saw the whole free space.
    let needed = plan.copy_bytes();
    if needed > 0 {
        if let Some(free) = crate::jobs::free_space_near(&plan.new_root) {
            let promised = crate::jobsrun::reserved_copy_bytes(state, &plan.new_root);
            if free < needed.saturating_add(promised) {
                return Err((
                    StatusCode::CONFLICT,
                    serde_json::json!({
                        "error": "not enough free space at the target",
                        "reason": "space",
                        "reserved_bytes": promised,
                        "plan": plan.summary(),
                    }),
                ));
            }
        }
    }
    // A test widens the gap between the check and the queuing, to prove that
    // nothing gets in it.
    #[cfg(test)]
    if let Some(pause) = QUEUING_PAUSE.with(|c| c.get()) {
        std::thread::sleep(pause);
    }
    let save_path = plan.new_root.to_string_lossy().to_string();
    let (kind, queued) = match &to {
        None => (
            "move_data",
            crate::jobsrun::queue_move(
                state, hash, name, engine, category, &save_path, allow, total,
            ),
        ),
        Some(to) => (
            "graduate",
            crate::jobsrun::queue_graduation_allowing(
                state, hash, name, engine, to, category, &save_path, allow, total,
            ),
        ),
    };
    match queued {
        Some(job) => {
            crate::jobsrun::set_reserve(state, &job, needed);
            Ok(
                serde_json::json!({"status": "moving", "job": job, "kind": kind, "plan": plan.summary()}),
            )
        }
        None => Err(already()),
    }
}

async fn set_torrent_category(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    post_category(&state, &info_hash, &query, &body, "hoard").await
}

async fn set_race_torrent_category(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    post_category(&state, &info_hash, &query, &body, "race").await
}

/// A save path an operator typed, or why it cannot be one.
///
/// Absolute, and made of plain names only: a `..` would let the folder the
/// move checks be a different one from the folder the files land in.
///
/// Not trimmed: a folder name can end in a space (release names often do),
/// and trimming it re-added the torrent at a folder that does not exist.
/// The UI trims what a person types; a script sends the path it found.
fn location_path(raw: &str) -> Result<std::path::PathBuf, String> {
    if raw.trim().is_empty() {
        return Err("a location is required".into());
    }
    let p = std::path::Path::new(raw);
    if !p.is_absolute() {
        return Err(format!("{raw:?} is not an absolute path"));
    }
    use std::path::Component::*;
    if !p
        .components()
        .all(|c| matches!(c, Prefix(_) | RootDir | Normal(_)))
    {
        return Err(format!("{raw:?} must not contain `.` or `..`"));
    }
    // Rebuilt from its components, which drops a trailing separator: the
    // store would otherwise hold `/data/tv/` next to `/data/tv` for one folder.
    Ok(p.components().collect())
}

/// `POST /api/{hoard,race}/torrents/:hash/location`.
///
/// `{"location": "/abs/path"}` moves the data to that folder and leaves the
/// category alone -- what a category move does, minus the category. Same
/// answers: 200 `moved: false` when the data is already there, 202 and a job
/// when bytes have to move, 409 with `reason` when the move is refused or,
/// for `hardlinks`, needs `"allow_breaking_hardlinks": true`.
async fn post_location(
    state: &AppState,
    info_hash: &str,
    query: &str,
    body: &str,
    fallback: &str,
) -> Response {
    let engine = engine_param(query, fallback);
    let hash = match resolve_in_hoard(state, &engine, info_hash, "torrent not found") {
        Ok(h) => h,
        Err(r) => return r,
    };
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let allow = v
        .get("allow_breaking_hardlinks")
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    let location = match location_path(v.get("location").and_then(|c| c.as_str()).unwrap_or("")) {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": e})),
            )
                .into_response()
        }
    };
    // Before anything is read of the destination: one 403 for every reason.
    if let Err(why) = crate::pathroots::confine_save_path(state, &location.to_string_lossy()) {
        return outside_roots_response(why);
    }
    let Some(torrent) = find_copy(state, &engine, &hash) else {
        return not_found();
    };
    let plan = crate::jobsrun::plan_move_checked(state, &torrent, &location);
    if plan.is_noop() {
        return Json(serde_json::json!({"status": "ok", "moved": false})).into_response();
    }
    let (name, total) = (torrent.meta.name.clone(), torrent.meta.total_size as i64);
    queue_data_move(state, &hash, &engine, "", plan, &name, total, None, allow)
}

/// Queue a move of one copy's data to `location`, as "Set location..." does:
/// the same plan, the same refusals. For a workflow action. Already there,
/// or already being moved, is not an error -- the next pass sees it settle.
pub(crate) fn queue_location_move(
    state: &AppState,
    engine: &str,
    hash: &str,
    location: &str,
    allow: bool,
) -> Result<(), String> {
    let location = location_path(location)?;
    crate::pathroots::confine_save_path(state, &location.to_string_lossy())?;
    let Some(torrent) = find_copy(state, engine, hash) else {
        return Err("torrent not found".into());
    };
    let plan = crate::jobsrun::plan_move_checked(state, &torrent, &location);
    if plan.is_noop() {
        return Ok(());
    }
    let (name, total) = (torrent.meta.name.clone(), torrent.meta.total_size as i64);
    match queue_data_move_core(state, hash, engine, "", plan, &name, total, None, allow) {
        Ok(_) => Ok(()),
        Err((_, v))
            if v["error"]
                .as_str()
                .is_some_and(|e| e.contains("already queued")) =>
        {
            Ok(())
        }
        Err((_, v)) => Err(v["error"].as_str().unwrap_or("move refused").to_string()),
    }
}

/// Does a category of this mode belong to an engine of this role? A hoard
/// category to a hoard engine, anything else to anything else.
fn category_fits_role(cat: &Category, role: &str) -> bool {
    (cat.mode == "hoard") == (role == "hoard")
}

fn role_of_engine(state: &AppState, engine: &str) -> Option<String> {
    state
        .engines
        .engines()
        .iter()
        .find(|e| e.id == engine)
        .map(|e| e.role.clone())
}

/// May a LABEL put this copy in `category`? Not when the category is of the
/// other mode than the engine that holds it: the label would say hoard over
/// bytes that sit on the race disk, and nothing would ever move them -- only
/// a graduation does. A category that does not exist is only a label, and an
/// engine this node does not run is not judged.
///
/// Where a workflow's `set_category` is checked: when it is saved for a
/// workflow limited to one engine, and for every torrent when it runs.
pub(crate) fn check_category_label(
    state: &AppState,
    engine: &str,
    category: &str,
) -> Result<(), String> {
    let Some(cat) = category_entry(state, category) else {
        return Ok(());
    };
    let Some(role) = role_of_engine(state, engine) else {
        return Ok(());
    };
    if category_fits_role(&cat, &role) {
        return Ok(());
    }
    let (of, held) = if cat.mode == "hoard" {
        ("hoard", "race")
    } else {
        ("race", "hoard")
    };
    Err(format!(
        "category {category:?} is a {of} category and engine {engine} holds {held} torrents: set_category only changes the label, the data would stay where it is. Use the graduate action to move the torrent to the engine of the other mode"
    ))
}

/// The graduation of one copy into `category`, in the engine `to` a workflow
/// names: engine, plan, name and size.
///
/// What the job would refuse is refused here: it runs later and one at a time,
/// and a torrent whose job fails still matches, so it would be queued again at
/// every pass and take one of its places.
fn named_engine_graduation(
    state: &AppState,
    engine: &str,
    hash: &str,
    category: &str,
    to: &str,
) -> Result<(String, crate::jobsrun::MovePlan, String, i64), String> {
    let cat =
        category_entry(state, category).ok_or_else(|| format!("unknown category {category:?}"))?;
    if cat.save_path.is_empty() {
        return Err(format!(
            "category {category:?} has no save path to move the data to"
        ));
    }
    let Some(target) = state.engines.get(to) else {
        return Err(format!("this node runs no engine named {to:?}"));
    };
    if to == engine {
        return Err(format!(
            "the torrent is already in engine {to}: a graduation moves it to another engine"
        ));
    }
    let role = role_of_engine(state, to).unwrap_or_default();
    if !category_fits_role(&cat, &role) {
        return Err(format!(
            "category {category:?} is not of the mode of engine {to}, which holds {role} torrents"
        ));
    }
    let torrent = find_copy(state, engine, hash).ok_or("torrent not found")?;
    if state
        .engines
        .get(engine)
        .is_some_and(|source| !crate::engines::same_swarm_network(source, target))
    {
        return Err("I2P and standard engines cannot share a torrent".into());
    }
    if crate::engines::refuses_skipped_files(target, &torrent) {
        return Err(crate::engines::RACE_SKIPS_NO_FILE.into());
    }
    if target.manager.get(&torrent.info_hash).is_some() {
        return Err(format!("engine {to} already holds this torrent"));
    }
    let dest = crate::jobsrun::category_destination(&torrent, std::path::Path::new(&cat.save_path));
    let plan = crate::jobsrun::plan_move_checked(state, &torrent, &dest);
    Ok((
        to.to_string(),
        plan,
        torrent.meta.name.clone(),
        torrent.meta.total_size as i64,
    ))
}

/// Queue the graduation of one copy into `category`, as the graduate route
/// does, with the same plan and the same refusals (unsafe path, files another
/// torrent reads, hardlinks, free space). For a workflow action.
///
/// `to` names the engine it goes to, of the category's mode: another engine of
/// the mode the copy is already in will do. Empty, the engine is the one the
/// category's mode names, and it is of the other mode.
///
/// Refused, with the reason, when the category does not exist, has no folder,
/// or when the engine is not one the copy can go to. Already being moved is
/// not an error: the next pass sees the job settle.
pub(crate) fn queue_category_graduation(
    state: &AppState,
    engine: &str,
    hash: &str,
    category: &str,
    to: &str,
    allow: bool,
) -> Result<(), String> {
    let (to, plan, name, total) = if to.is_empty() {
        let change =
            category_change_checked(state, engine, hash, category).map_err(|(_, why)| why)?;
        let CategoryChange::Graduate {
            to,
            plan,
            name,
            total,
        } = change
        else {
            return Err(format!(
                "category {category:?} is of the same mode as engine {engine}: name the engine to graduate to (without one, a graduation moves a torrent to the engine of the other mode)"
            ));
        };
        if state.engines.get(&to).is_none() {
            return Err(format!(
                "category {category:?} files torrents in engine {to}, which this node does not run"
            ));
        }
        (to, plan, name, total)
    } else {
        named_engine_graduation(state, engine, hash, category, to)?
    };
    match queue_data_move_core(
        state,
        hash,
        engine,
        category,
        plan,
        &name,
        total,
        Some(to),
        allow,
    ) {
        Ok(_) => Ok(()),
        Err((_, v))
            if v["error"]
                .as_str()
                .is_some_and(|e| e.contains("already queued")) =>
        {
            Ok(())
        }
        Err((_, v)) => {
            let why = v["error"].as_str().unwrap_or("graduation refused");
            Err(match v["reason"].as_str() {
                Some(r) => format!("{why} ({r})"),
                None => why.to_string(),
            })
        }
    }
}

async fn set_torrent_location(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    post_location(&state, &info_hash, &query, &body, "hoard").await
}

async fn set_race_torrent_location(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    post_location(&state, &info_hash, &query, &body, "race").await
}

/// Replace a torrent's tags with the list the body names.
///
/// {"tags": ["a","b"]} replaces the whole set, which is what "set" means here:
/// the caller sends the state it wants, not a delta. So a body that names no
/// list is refused: read as an empty one, it took every tag off, those a rule
/// spares the torrent for included, and answered "ok".
fn replace_tags(
    state: &AppState,
    info_hash: &str,
    query: &str,
    body: &str,
    fallback: &str,
) -> Response {
    #[derive(serde::Deserialize)]
    struct TagsBody {
        tags: Vec<String>,
    }
    let engine = engine_param(query, fallback);
    let hash = match resolve_in_hoard(state, &engine, info_hash, "torrent not found") {
        Ok(h) => h,
        Err(response) => return response,
    };
    let Ok(TagsBody { tags }) = serde_json::from_str(body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "the body must be {\"tags\": [...]}, a list of strings (an empty list clears them)"
            })),
        )
            .into_response();
    };
    let written = {
        let store = state.store.lock().unwrap();
        store
            .register_tags(&tags)
            .and_then(|()| store.set_tags(&hash, &tags))
    };
    match written {
        Ok(()) => Json(serde_json::json!({"status": "ok"})).into_response(),
        Err(e) => store_refused(state, "set tags", e),
    }
}

async fn set_torrent_tags(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    replace_tags(&state, &info_hash, &query, &body, "hoard")
}

// The race-side twin. What differs is the engine it resolves in when the caller
// names none, which is the engine its route spells.
async fn set_race_torrent_tags(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    replace_tags(&state, &info_hash, &query, &body, "race")
}

/// Create a category from the native API.
async fn category_create(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let incoming: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let name = incoming
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "name is required"})),
        )
            .into_response();
    }
    let incoming = match checked_category(incoming) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": e})),
            )
                .into_response()
        }
    };
    if categories_map(&state).contains_key(&name) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": format!("category {name:?} already exists")})),
        )
            .into_response();
    }
    if let Some(why) = category_path_refusal(
        &state,
        incoming
            .get("save_path")
            .and_then(|v| v.as_str())
            .unwrap_or(""),
        None,
    )
    .await
    {
        return outside_roots_response(why);
    }
    if let Some(e) = targets_refusal(&state, None, &incoming).await {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e})),
        )
            .into_response();
    }
    if let Err(e) = edit_categories(&state, |doc| {
        doc.insert(name, incoming.clone());
    }) {
        return store_refused(&state, "create category", e);
    }
    // 201 with the category echoed back, not a bare status: the UI uses the
    // echo to add the row without refetching the list. Echoed through the
    // ordered struct, because a serde_json::Value would come back alphabetical.
    let echo: Category = serde_json::from_value(incoming).unwrap_or_default();
    (StatusCode::CREATED, Json(echo)).into_response()
}

async fn category_update(
    State(state): State<AppState>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let sent: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    // `null` clears an optional field. These two are what a category is: with
    // neither, it would go to race and to the default folder.
    if let Some(k) = ["save_path", "mode"]
        .into_iter()
        .find(|k| sent.get(k).is_some_and(|v| v.is_null()))
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": format!("{k} cannot be null")})),
        )
            .into_response();
    }
    // What is not sent keeps its current value. The body used to replace the
    // whole entry, and a missing `mode` read as race: a PUT naming only a new
    // save path turned a hoard category into one the drain purges.
    let stored = stored_category(&state, &name);
    let mut incoming = stored.clone().unwrap_or_else(|| serde_json::json!({}));
    // A field stored long ago that no longer reads is not this request's fault:
    // it is left out, as a write of any other category would. Not the folder
    // nor the mode: without them the category would go to race.
    if let Some(cur) = incoming.as_object_mut() {
        cur.retain(|k, v| {
            k == "save_path" || k == "mode" || category_field_problem(k, v).is_none()
        });
    }
    if let (Some(cur), Some(new)) = (incoming.as_object_mut(), sent.as_object()) {
        for (k, v) in new {
            cur.insert(k.clone(), v.clone());
        }
    } else {
        incoming = sent;
    }
    let incoming = match checked_category(incoming) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": e})),
            )
                .into_response()
        }
    };
    if let Some(why) = category_path_refusal(
        &state,
        incoming
            .get("save_path")
            .and_then(|v| v.as_str())
            .unwrap_or(""),
        stored
            .as_ref()
            .and_then(|c| c.get("save_path"))
            .and_then(|v| v.as_str()),
    )
    .await
    {
        return outside_roots_response(why);
    }
    if let Some(e) = targets_refusal(&state, stored.as_ref(), &incoming).await {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e})),
        )
            .into_response();
    }
    // A rename: the body names the category differently from the path. 4.3
    // wrote the body under the OLD name, so a rename changed nothing visible
    // and the new name never existed.
    let new_name = incoming
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| name.clone());
    if new_name != name && categories_map(&state).contains_key(&new_name) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": format!("category {new_name:?} already exists")})),
        )
            .into_response();
    }
    let (old, new) = (name.clone(), new_name.clone());
    if let Err(e) = edit_categories(&state, |doc| {
        if old != new {
            doc.remove(&old);
            // Another category graduating INTO this one follows it.
            for (_, entry) in doc.iter_mut() {
                if entry.get("graduate_to").and_then(|v| v.as_str()) == Some(old.as_str()) {
                    entry["graduate_to"] = serde_json::Value::String(new.clone());
                }
            }
        }
        doc.insert(new, incoming.clone());
    }) {
        return store_refused(&state, "update category", e);
    }
    if new_name == name {
        return Json(serde_json::json!({"status": "ok", "name": new_name, "relabelled": 0}))
            .into_response();
    }
    let relabelled = match state
        .store
        .lock()
        .unwrap()
        .relabel_category(&name, &new_name)
    {
        Ok(n) => n,
        Err(e) => return store_refused(&state, "update category", e),
    };
    let followed = match rename_category_references(&state, &name, &new_name) {
        Ok(v) => v,
        Err(e) => {
            return store_refused(
                &state,
                "update category: renamed, but not everything that names it was followed",
                e,
            )
        }
    };
    Json(serde_json::json!({"status": "ok", "name": new_name, "relabelled": relabelled, "followed": followed}))
        .into_response()
}

/// Everything stored that names a category by its name, renamed with it.
///
/// 4.4 renamed the definition and the torrents' labels only: an RSS rule, a
/// watched folder, a workflow, a magnet waiting for metadata or a queued move
/// kept the old name and from then on filed torrents under a category that no
/// longer existed -- race by default, which the drain purges. A workflow
/// condition is renamed only where it compares for equality: a `contains` or
/// a regex is the operator's text, not a reference.
fn rename_category_references(
    state: &AppState,
    old: &str,
    new: &str,
) -> Result<serde_json::Value, String> {
    let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
    // Every reference is tried; what the store refused is reported at the end.
    let mut refused: Vec<String> = Vec::new();
    let mut note = |what: &str, e: anyhow::Error| {
        tracing::error!(what, error = %e, "category rename: the store refused a reference");
        refused.push(format!("{what}: {e}"));
    };
    let (mut rss, mut watch, mut workflows, mut magnets, mut jobs) =
        (0usize, 0usize, 0usize, 0usize, 0usize);

    let rules = store.rss_rules().unwrap_or_else(|e| {
        note("rss rules", e);
        Vec::new()
    });
    for (rule_name, doc) in rules {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&doc) else {
            continue;
        };
        let Ok(mut r) = crate::rss::matcher::Rule::from_json(&rule_name, &v) else {
            continue;
        };
        if r.category == old {
            r.category = new.to_string();
            match store.rss_rule_put(&rule_name, &r.to_json().to_string()) {
                Ok(()) => rss += 1,
                Err(e) => note("rss rule", e),
            }
        }
    }
    if rss > 0 {
        crate::rss::rules_changed();
    }

    let watched = store.setting("watch_folders").unwrap_or_else(|e| {
        note("watch folders", e);
        None
    });
    if let Some(mut list) =
        watched.and_then(|d| serde_json::from_str::<Vec<crate::watch::Folder>>(&d).ok())
    {
        for f in list.iter_mut().filter(|f| f.category == old) {
            f.category = new.to_string();
            watch += 1;
        }
        if watch > 0 {
            if let Err(e) = store.put_setting(
                "watch_folders",
                &serde_json::to_string(&list).unwrap_or_default(),
            ) {
                note("watch folders", e);
            }
        }
    }

    fn walk(n: &mut crate::rules::Node, old: &str, new: &str) -> usize {
        use crate::rules::{Node, Op};
        match n {
            Node::All { of } | Node::Any { of } => of.iter_mut().map(|c| walk(c, old, new)).sum(),
            Node::Not { of } => walk(of, old, new),
            Node::Cond(c)
                if c.field == "category"
                    && matches!(c.op, Op::Eq | Op::Ne)
                    && c.value.eq_ignore_ascii_case(old) =>
            {
                c.value = new.to_string();
                1
            }
            Node::Cond(_) => 0,
        }
    }
    let stored_workflows = store.workflows().unwrap_or_else(|e| {
        note("workflows", e);
        Vec::new()
    });
    for mut stored in stored_workflows {
        let Ok(mut w) = serde_json::from_str::<crate::rules::Workflow>(&stored.body) else {
            continue;
        };
        let mut n = walk(&mut w.when, old, new);
        for a in w.then.iter_mut() {
            if let crate::rules::Action::SetCategory { to }
            | crate::rules::Action::Graduate { to, .. } = a
            {
                if to == old {
                    *to = new.to_string();
                    n += 1;
                }
            }
        }
        if n > 0 {
            stored.body = serde_json::to_string(&w).unwrap_or(stored.body);
            match store.put_workflow(&stored) {
                Ok(()) => workflows += 1,
                Err(e) => note("workflow", e),
            }
        }
    }

    let waiting = store.magnets().unwrap_or_else(|e| {
        note("magnets", e);
        Vec::new()
    });
    for mut m in waiting {
        if m.category == old {
            m.category = new.to_string();
            match store.put_magnet(&m) {
                Ok(()) => magnets += 1,
                Err(e) => note("magnet", e),
            }
        }
    }

    let queued = store.list_jobs(10_000).unwrap_or_else(|e| {
        note("jobs", e);
        Vec::new()
    });
    for j in queued {
        if !matches!(j.state.as_str(), "queued" | "waiting") {
            continue;
        }
        let Ok(mut p) = serde_json::from_str::<serde_json::Value>(&j.params) else {
            continue;
        };
        let mut hit = false;
        for k in ["to_category", "category"] {
            if p.get(k).and_then(|v| v.as_str()) == Some(old) {
                p[k] = serde_json::Value::String(new.to_string());
                hit = true;
            }
        }
        if hit {
            match store.set_job_params(&j.id, &p.to_string()) {
                Ok(()) => jobs += 1,
                Err(e) => note("job", e),
            }
        }
    }
    if !refused.is_empty() {
        return Err(refused.join("; "));
    }
    Ok(
        serde_json::json!({"rss_rules": rss, "watch_folders": watch, "workflows": workflows, "magnets": magnets, "jobs": jobs}),
    )
}

async fn category_delete(
    State(state): State<AppState>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let was_orphan = !categories_map(&state).contains_key(&name);
    if let Err(e) = edit_categories(&state, |doc| {
        doc.remove(&name);
    }) {
        return store_refused(&state, "delete category", e);
    }
    // The label goes with the category: 4.3 kept it on every torrent and
    // answered "cleared": 0, leaving labels no category matched.
    let cleared = match state.store.lock().unwrap().relabel_category(&name, "") {
        Ok(n) => n,
        Err(e) => return store_refused(&state, "delete category", e),
    };
    Json(serde_json::json!({
        "cleared": cleared, "cleared_stored": cleared, "status": "ok", "was_orphan": was_orphan,
    }))
    .into_response()
}

// ---------------------------------------------------------------------------
// Writes -- the configuration file
// ---------------------------------------------------------------------------

/// Edit default.toml in place and reload it.
///
/// In place, not rewritten: the file carries the operator's banners and
/// comments, and re-serialising it from the struct would delete them the first
/// time somebody flipped a switch in the UI. See tomledit.rs.
///
/// The reload is what makes the change visible to the next GET; without it a
/// write followed by a read returns the old value, which looks exactly like a
/// write that failed.
pub(crate) fn edit_config<F>(state: &AppState, mutate: F) -> bool
where
    F: FnOnce(&str) -> Result<String, String>,
{
    let _writer = crate::cfgfile::lock();
    let Ok(doc) = std::fs::read_to_string(&state.config_path) else {
        return false;
    };
    let Ok(edited) = mutate(&doc) else {
        return false;
    };
    // Parsed before it is written: a document that would not decode is a
    // daemon that will not boot next time, and the UI would have no idea.
    if toml::from_str::<Config>(&edited).is_err() {
        tracing::error!("refusing a config edit that would not parse");
        return false;
    }
    if let Err(e) = crate::cfgfile::write_edit(&state.config_path, &edited) {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            tracing::error!("refusing a config edit: {}", crate::cfgfile::ROOTS_REFUSED);
        }
        return false;
    }
    if let Ok(reloaded) = toml::from_str::<Config>(&edited) {
        state.set_cfg(reloaded);
    }
    true
}

/// Set or clear one entry of a `host = "value"` table.
pub(crate) fn set_host_entry(state: &AppState, section: &str, host: &str, value: &str) -> bool {
    let key = crate::tomledit::quote_toml_key(host);
    let section = section.to_string();
    if value.is_empty() {
        let key2 = key.clone();
        let section2 = section.clone();
        return edit_config(state, move |doc| {
            let pruned = crate::tomledit::delete_toml_key(doc, &section2, &key2);
            Ok(crate::tomledit::prune_empty_table(&pruned, &section2))
        });
    }
    let pairs = vec![(key, crate::tomledit::quote_toml_key(value))];
    edit_config(state, move |doc| {
        crate::tomledit::set_toml_table(doc, &section, &pairs)
    })
}

#[derive(serde::Deserialize)]
struct HostValue {
    #[serde(default)]
    host: String,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    passkey: String,
}

async fn set_announce_ip_mode(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let Ok(req) = serde_json::from_str::<HostValue>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid body"})),
        )
            .into_response();
    };
    if req.host.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "host is required"})),
        )
            .into_response();
    }
    if !matches!(req.mode.as_str(), "auto" | "v4" | "v6" | "") {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "mode must be one of: auto, v4, v6"})),
        )
            .into_response();
    }

    // "auto" is the default, so it is stored as the ABSENCE of an entry rather
    // than as a value: keeping `host = "auto"` would make the file grow one
    // line per tracker anyone ever looked at.
    let stored = if req.mode == "auto" {
        ""
    } else {
        req.mode.as_str()
    };
    let persisted = set_host_entry(&state, "announce_ip_modes", req.host.trim(), stored);

    // Hand the new tables to the runners before answering, so the
    // reply cannot claim an override that is not live yet.
    let engines_reloaded = refresh_announce_policies(&state);
    Json(serde_json::json!({
        "engines_reloaded": engines_reloaded,
        "status": "ok",
        "ip_modes": state.cfg().announce_ip_modes,
        // One "agent" per local engine: this node presents itself as local-race
        // and local-hoard, and a config push reaches both.
        "agents_failed": 0,
        "persisted": persisted,
    }))
    .into_response()
}

async fn set_announce_passkey(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let Ok(req) = serde_json::from_str::<HostValue>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid body"})),
        )
            .into_response();
    };
    if req.host.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "host is required"})),
        )
            .into_response();
    }
    // The mask posted back (a form saved as it was) means "unchanged".
    let persisted = if req.passkey == SECRET_MASK {
        true
    } else {
        set_host_entry(&state, "announce_passkeys", req.host.trim(), &req.passkey)
    };
    // Hand the new tables to the runners before answering, so the
    // reply cannot claim an override that is not live yet.
    let engines_reloaded = refresh_announce_policies(&state);
    Json(serde_json::json!({
        "engines_reloaded": engines_reloaded,
        "status": "ok",
        "passkeys": masked_passkeys(&state.cfg().announce_passkeys),
        "agents_failed": 0,
        "persisted": persisted,
    }))
    .into_response()
}

/// Declare the client identity Hydra presents to one tracker.
///
/// Push the config now on disk into every running announcer.
///
/// Without this the tables are written, the UI redraws them, and the runner
/// keeps announcing with the policy it was handed at startup -- the setting
/// looks applied and is not, which is the failure mode nothing contradicts.
///
/// Returns how many engines were handed the new policy.
fn refresh_announce_policies(state: &AppState) -> usize {
    let cfg = state.cfg();
    crate::announce::refresh_policies(&cfg, state.engines.engines())
}

/// What each running announcer is ACTUALLY using.
///
/// Deliberately not `state.cfg()`: every other announce route reports the
/// config, so a policy that failed to reload would be invisible -- the file
/// says one thing, the UI repeats it, and the tracker sees the old identity.
/// This reads the live handles, which is the only way to tell "written" from
/// "in force". cf the announce policy being frozen at startup until 4.28.
async fn get_live_announce_policy(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let engines: Vec<serde_json::Value> = state
        .engines
        .engines()
        .iter()
        .map(|engine| match engine.announce_policy.get() {
            None => serde_json::json!({
                "engine": engine.id,
                "announcing": false,
            }),
            Some(handle) => {
                let p = handle
                    .read()
                    .map(|p| p.clone())
                    .unwrap_or_else(|e| e.into_inner().clone());
                serde_json::json!({
                    "engine": engine.id,
                    "announcing": true,
                    "peer_id": p.peer_id,
                    "user_agent": p.user_agent,
                    "public_ip": p.public_ip,
                    "passkeys": p.passkeys.keys().collect::<Vec<_>>(),
                    "ip_modes": p.ip_modes,
                })
            }
        })
        .collect();

    Json(serde_json::json!({ "engines": engines })).into_response()
}

#[derive(serde::Deserialize)]
struct PortBody {
    #[serde(default)]
    port: u16,
}

/// Move an engine's peer listen port, live, and keep it.
///
/// The TCP accept socket(s) AND the uTP socket move while torrents and live
/// TCP peers are kept; announces and the home-router mapping follow; the port
/// is written to the engine's `listen_port`, so the next start listens there
/// too. 4.3 moved TCP only, answered before the bind was even tried, wrote
/// nothing, and a port already in use killed the listener until a restart.
///
/// The answer comes after the bind: 200 means the engine listens on the new
/// port. 409 means it could not, and still listens on the old one (named in
/// the answer); nothing is written then. An engine that takes its port from
/// gluetun or a tunnel's port forwarding is refused: its port is the
/// provider's, and the next renewal would move it back.
async fn set_listen_port(state: &AppState, engine: &str, body: &str) -> Response {
    let Ok(req) = serde_json::from_str::<PortBody>(body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid body"})),
        )
            .into_response();
    };
    if req.port == 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "port out of range (1-65535)"})),
        )
            .into_response();
    }
    let Some(eng) = state.engines.get(engine) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "agent unavailable"})),
        )
            .into_response();
    };
    let was = eng.manager.listen_port_now(eng.listen_port);
    let conflict = |error: String| {
        (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": error, "engine": engine, "port": was})),
        )
            .into_response()
    };
    if let Some(follows) = forwarded_port_owner(state, engine) {
        return conflict(format!(
            "{engine} takes its listen port from {follows}; change it there, not here"
        ));
    }
    // Two engines on one port: the second would get a free one at the next
    // start (`Config::local_engines`), so the file would lie by then.
    for other in state.engines.engines().iter() {
        if other.id != engine && other.manager.listen_port_now(other.listen_port) == req.port {
            return conflict(format!("port {} is {}'s listen port", req.port, other.id));
        }
    }
    match eng.manager.rebind_listener(req.port).await {
        Ok(port) => {
            let kv = vec![("listen_port".to_string(), port.to_string())];
            let persisted = write_engine_session(state, engine, &kv);
            if let Err(e) = &persisted {
                tracing::warn!(engine, port, error = %e, "listen port moved but not saved");
            }
            Json(serde_json::json!({
                "ok": true,
                "engine": engine,
                "port": port,
                "previous_port": was,
                "persisted": persisted.is_ok(),
            }))
            .into_response()
        }
        Err(e) if !eng.listening.load(std::sync::atomic::Ordering::Relaxed) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": format!("{engine}: {e}")})),
        )
            .into_response(),
        Err(e) => conflict(e),
    }
}

/// Who decides this engine's listen port, when it is not the config: gluetun,
/// or the port forwarding of its managed WireGuard tunnel.
fn forwarded_port_owner(state: &AppState, engine: &str) -> Option<&'static str> {
    let cfg = state.cfg();
    let local = cfg.local_engines();
    let session = &local.iter().find(|e| e.id == engine)?.session;
    if session.gluetun_port_forward {
        return Some("gluetun");
    }
    match state.engines.wireguard().get(engine) {
        Some(t) if t.port_forward == "natpmp" => {
            Some("its WireGuard tunnel's NAT-PMP port forwarding")
        }
        Some(t) if t.port_forward == "manual" => Some("its WireGuard tunnel's forwarded port"),
        _ => None,
    }
}

/// Write session keys where the engine reads them: `[race]` / `[hoard]`, or
/// the `session` of its `[[engine]]` block.
fn write_engine_session(
    state: &AppState,
    engine: &str,
    kv: &[(String, String)],
) -> Result<(), String> {
    let ok = edit_config(state, |doc| {
        if engine == "race" || engine == "hoard" {
            return crate::tomledit::set_toml_table(doc, engine, kv);
        }
        let mut out = doc.to_string();
        for (k, v) in kv {
            out = crate::tomledit::set_agent_session_key(&out, engine, k, v)
                .ok_or_else(|| format!("no [[engine]] block for {engine}"))?;
        }
        Ok(out)
    });
    if ok {
        Ok(())
    } else {
        Err("the config could not be written".into())
    }
}

/// Persist a WebUI add default without moving existing data or restarting.
async fn post_engine_default_save_path(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    if state.engines.get(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no such engine"})),
        )
            .into_response();
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Folder {
        default_save_path: String,
    }
    let req: Folder = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => return bad_request(&format!("invalid body: {e}")),
    };
    // Check before trimming: even a trailing newline must be refused.
    if req.default_save_path.chars().any(char::is_control) {
        return bad_request("default_save_path must not contain control characters");
    }
    let path = req.default_save_path.trim();
    if !path.is_empty() {
        if !std::path::Path::new(path).is_absolute() {
            return bad_request("default_save_path must be absolute");
        }
        if let Err(e) = crate::pathroots::confine_save_path(&state, path) {
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({"error": e}))).into_response();
        }
    }
    let value = crate::tomledit::quote_toml_key(path);
    match write_engine_session(&state, &id, &[("default_save_path".into(), value)]) {
        Ok(()) => {
            Json(serde_json::json!({"engine": id, "default_save_path": path})).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e})),
        )
            .into_response(),
    }
}

async fn set_race_listen_port(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;
    set_listen_port(&state, "race", &body).await
}

async fn set_hoard_listen_port(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;
    set_listen_port(&state, "hoard", &body).await
}

// Writes to `/api/hoard/download-slots` (POST to set, DELETE to clear) were
// here until 4.4: the routed pair echoed the GET and changed nothing, and an
// unrouted pair that rewrote `[hoard] active_downloads` was never wired. No
// screen called either. The GET stays; the cap is `active_downloads` in the
// config, read at boot.

#[derive(serde::Deserialize)]
struct PauseBulk {
    #[serde(default)]
    hashes: Vec<String>,
    #[serde(default)]
    paused: bool,
}

/// Pause or resume every torrent of one engine.
///
/// The intent is the user's, so it is recorded on each torrent and not only
/// applied to the running engine: a restart must not silently resume a library
/// somebody deliberately stopped.
async fn pause_all(state: &AppState, engine: &str, paused: bool) -> Response {
    if state.engines.get(engine).is_none() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": format!("{engine} agent not available")})),
        )
            .into_response();
    }
    let (count, hashes) = {
        let store = state.store.lock().unwrap();
        let count = store.set_paused_all(engine, paused).unwrap_or(0);
        (count, store.all_hashes(engine).unwrap_or_default())
    };
    // The engine, not just the intent. Outside the lock: this walks a whole
    // session, and holding the database across it would stall every request.
    for hash in &hashes {
        apply_pause_to_engine(state, engine, hash, paused);
    }
    let key = if paused { "paused" } else { "resumed" };
    Json(serde_json::json!({"status": "ok", key: count})).into_response()
}

async fn hoard_pause_all(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;
    pause_all(&state, "hoard", true).await
}

async fn hoard_resume_all(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;
    pause_all(&state, "hoard", false).await
}

/// Pause or resume a named set of torrents.
async fn pause_bulk(state: &AppState, engine: &str, body: &str) -> Response {
    let Ok(req) = serde_json::from_str::<PauseBulk>(body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "expected {hashes: [...], paused: bool}"})),
        )
            .into_response();
    };

    // Exact hashes only, unlike the qBittorrent shim.
    //
    // The shim accepts a shortened hash because qBit clients send one; the
    // native API does not, and a caller passing a prefix here gets applied=0
    // rather than a silent match on whichever torrent happened to share those
    // twelve characters.
    // Resolve, then write the survivors in ONE transaction, off the runtime.
    // Same reasoning as `bulk_action`: a per-hash autocommit under a blocking
    // mutex is what took the API down on 2026-09-16. Resolution stays inside
    // the same locked section so a torrent cannot vanish between the check and
    // the write.
    let (applied, touched) = {
        let state_cl = state.clone();
        let hashes = req.hashes.clone();
        let engine_id = engine.to_string();
        let paused = req.paused;
        match tokio::task::spawn_blocking(move || {
            let store = state_cl.store.lock().unwrap();
            let touched: Vec<String> = hashes
                .iter()
                .map(|h| h.to_lowercase())
                .filter(|h| {
                    store
                        .resolve_hash_in(&engine_id, h)
                        .is_some_and(|found| &found == h)
                })
                .collect();
            let n = store.set_paused_batch(&touched, &engine_id, paused)?;
            Ok::<_, rusqlite::Error>((n, touched))
        })
        .await
        {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                tracing::error!("[api] bulk pause failed to write: {e}");
                (0, Vec::new())
            }
            Err(e) => {
                tracing::error!("[api] bulk pause panicked: {e}");
                (0, Vec::new())
            }
        }
    };
    // The intent is written; now stop the transfers it describes.
    for hash in &touched {
        apply_pause_to_engine(state, engine, hash, req.paused);
    }
    // `paused` is echoed back: the UI updates the row from the answer rather
    // than refetching, and needs to know which way it went.
    Json(serde_json::json!({"status": "ok", "applied": applied, "paused": req.paused}))
        .into_response()
}

/// Pause or resume a set of hashes in ONE named engine.
///
/// `hoard` and `race` have literal routes because 3.x published them; this one
/// exists so a third engine is reachable at all. Without it, pausing the copy
/// held by `vpn1` had no endpoint to call, and the interface fell back to the
/// hoard route -- which paused a different copy.
async fn engine_pause_bulk(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    if !state.engines.engines().iter().any(|e| e.id == id) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("no engine named {id} on this node")})),
        )
            .into_response();
    }
    pause_bulk(&state, &id, &body).await
}

async fn hoard_pause_bulk(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;
    pause_bulk(&state, "hoard", &body).await
}

async fn race_pause_bulk(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;
    pause_bulk(&state, "race", &body).await
}

// ---------------------------------------------------------------------------
// The qBittorrent identity
// ---------------------------------------------------------------------------
//
// These values are what a client uses to decide which features it may call.
// Sonarr, Radarr and cross-seed all branch on the WebAPI version. They are
// reproduced exactly: raising them would make a client try calls this shim does
// not implement, and lowering them would make it fall back to worse paths.

const QBIT_VERSION: &str = "v4.6.0";
const QBIT_WEBAPI_VERSION: &str = "2.9.3";

/// Pull one field out of an `application/x-www-form-urlencoded` body.
///
/// The same shape as `query_param`, against a body rather than a query string;
/// qBittorrent's login is a form POST and the clients all send it that way.
fn form_field(body: &str, name: &str) -> Option<String> {
    for pair in body.split('&') {
        if let Some((key, value)) = pair.split_once('=') {
            if key == name {
                return Some(percent_decode(value));
            }
        }
    }
    None
}

/// Most hashes a listing reads by name from the store; more than this reads
/// the session whole.
const NAMED_HASHES_QUERY_MAX: usize = 500;

// ---------------------------------------------------------------------------
// Per-torrent detail
// ---------------------------------------------------------------------------

/// Find a torrent in any engine, returning it with the engine it belongs to.
pub(crate) fn find_torrent(
    state: &AppState,
    info_hash: &str,
) -> Option<(
    String,
    std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
)> {
    // Keyed lookup, not a scan: the map is already indexed by info hash, and
    // the scan this replaced serialized every one of 300k torrents to JSON to
    // compare one string -- seconds of CPU to open a detail panel.
    let wanted = info_hash.to_lowercase();
    let key = typhon_engine::torrent::hex_decode(&wanted).ok()?;
    for engine in state.engines.engines() {
        if let Some(torrent) = engine.manager.get(&key) {
            return Some((engine.id.clone(), torrent));
        }
    }
    None
}

/// The `.torrent` of `info_hash` as the torrent stands now.
///
/// The stored blob keeps the trackers the torrent arrived with: an edit, or a
/// tracker host move, changes the live list and the resume record only. A file
/// handed out is written with the live list when an engine holds the torrent,
/// and is the blob unchanged when none does (or when the live list is what the
/// blob already says). The info dict is never re-encoded, so the info hash is
/// the same either way.
fn current_torrent_file(state: &AppState, info_hash: &str, blob: Vec<u8>) -> Vec<u8> {
    let Some(tiers) = live_tiers(state, info_hash) else {
        return blob;
    };
    let unchanged = typhon_engine::torrent::metainfo::parse_torrent_bytes(&blob)
        .is_ok_and(|meta| meta.into_trackers() == tiers);
    if unchanged {
        blob
    } else {
        crate::export::with_trackers(&blob, &tiers).unwrap_or(blob)
    }
}

/// The trackers an engine's torrent announces to now, tiers in order.
fn live_tiers(state: &AppState, info_hash: &str) -> Option<Vec<Vec<String>>> {
    let (_, torrent) = find_torrent(state, info_hash)?;
    let tiers = torrent.live_trackers.read().clone();
    Some(tiers)
}

/// The .torrent file itself.
///
/// The metainfo has to travel before the data can: a node cannot be told to
/// fetch a torrent it has never been given. Served from the store rather than
/// rebuilt, so the info dict stays byte-identical and the info hash with it.
async fn get_torrent_file(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    if query_param(&query, "transfer").as_deref() == Some("standard")
        && find_torrent(&state, &info_hash)
            .is_some_and(|(id, _)| state.engines.get(&id).is_some_and(|e| e.swarm_network_i2p))
    {
        return bad_request("I2P node fetch is unsupported");
    }
    let blob = {
        let store = state.store.lock().unwrap();
        store.torrent_blob(&info_hash).ok().flatten()
    };
    match blob {
        Some(bytes) => (
            [(axum::http::header::CONTENT_TYPE, "application/x-bittorrent")],
            current_torrent_file(&state, &info_hash.to_lowercase(), bytes),
        )
            .into_response(),
        None => not_found(),
    }
}

/// Download a selection: `format=zip` (the `.torrent` files, default),
/// `txt` (one hash per line) or `csv`. `strip_trackers=1` removes the announce
/// URLs from every `.torrent` in the zip, passkeys with them, along with web
/// seeds, comments and the rest outside the info dict.
///
/// The selection is the `selection` field, the same JSON every selection
/// action takes (`selection::Selection`: rows, or a filter with exceptions),
/// resolved by the same function. `hashes` (comma separated) is kept for
/// scripts that already have their list.
///
/// A form POST rather than JSON over fetch: the browser saves a form's answer
/// straight to disk as it arrives, where fetch would hold the whole archive --
/// tens of gigabytes for a Ctrl+A on a large library -- in memory first.
///
/// The work runs on a blocking thread and reaches the client through a
/// bounded channel, so the archive is never whole anywhere. A failure after
/// the headers are sent aborts the body instead of ending it: a truncated
/// download must look failed, not like a smaller zip.
async fn post_torrent_export(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    Form(form): Form<Fields>,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let Some(format) =
        crate::export::Format::parse(form.get("format").map(String::as_str).unwrap_or(""))
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "format must be zip, txt or csv"})),
        )
            .into_response();
    };
    let raw: Vec<String> = match (form.get("selection"), form.get("hashes")) {
        (Some(_), Some(_)) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "send `selection` or `hashes`, not both"})),
            )
                .into_response()
        }
        (Some(sel), None) => {
            let sel: crate::selection::Selection = match serde_json::from_str(sel) {
                Ok(s) => s,
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({"error": format!("selection: {e}")})),
                    )
                        .into_response()
                }
            };
            match crate::selection::resolve(&state, &sel).await {
                Ok(targets) => targets.into_iter().map(|t| t.hash).collect(),
                Err(r) => return r.into_response(),
            }
        }
        (None, h) => split_list(h.map(String::as_str).unwrap_or("")),
    };
    let hashes = crate::export::clean_hashes(&raw);
    if hashes.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "the selection names no torrent"})),
        )
            .into_response();
    }
    let strip = matches!(
        form.get("strip_trackers").map(String::as_str),
        Some("1" | "true" | "on")
    );

    let file_name = format.file_name(hashes.len());
    let (tx, mut rx) = tokio::sync::mpsc::channel::<crate::export::Chunk>(16);
    let store = state.store.clone();
    tokio::task::spawn_blocking(move || {
        let live = |hash: &str| live_tiers(&state, hash);
        let started = std::time::Instant::now();
        let asked = hashes.len();
        let mut w = crate::export::ChanWriter::new(tx.clone());
        match crate::export::run(&store, &hashes, format, strip, &live, &mut w) {
            Ok(s) => tracing::info!(
                ?format,
                asked,
                written = s.written,
                missing = s.missing,
                strip,
                secs = started.elapsed().as_secs_f32(),
                "export complete"
            ),
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {
                tracing::info!(?format, asked, "export abandoned by the client")
            }
            Err(e) => {
                tracing::warn!(?format, asked, error = %e, "export failed");
                let _ = tx.blocking_send(Err(e));
            }
        }
    });
    let stream = async_stream::stream! {
        while let Some(chunk) = rx.recv().await {
            yield chunk;
        }
    };
    Response::builder()
        .header(axum::http::header::CONTENT_TYPE, format.content_type())
        .header(
            axum::http::header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{file_name}\""),
        )
        .header(axum::http::header::CACHE_CONTROL, "no-store")
        // Keeps the router's gzip layer off: it skips a response that already
        // names its encoding. Gzipping a zip of SHA-1 digests would cost a core
        // for a few percent, and make the transfer CPU-bound.
        .header(axum::http::header::CONTENT_ENCODING, "identity")
        .body(axum::body::Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Tell a torrent about peers it has not been given by a tracker.
///
/// This is the piece a cross-node handoff needs: the receiving Hydra adds the
/// torrent, is told that the sending one has the data, and pulls it over
/// BitTorrent. Nothing relays bytes through the control plane, and every piece
/// is hash-checked on arrival because that is what the protocol already does.
///
/// The same door DHT already comes through -- `enqueue_dial` is what
/// `dht.rs` calls for every peer it discovers, so an injected peer is dialled
/// on exactly the path a discovered one is.
async fn post_torrent_peers(
    State(state): State<AppState>,
    axum::extract::ConnectInfo(caller): axum::extract::ConnectInfo<std::net::SocketAddr>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    // The copy the caller means. A peer injected into the wrong engine dials
    // from the wrong tunnel, which is the failure this whole model exists to
    // avoid; and with the copies paused differently it may dial from one that
    // is not running at all.
    let want = engine_param(&query, "");
    let torrent = if want.is_empty() {
        match find_torrent(&state, &info_hash) {
            Some((_, t)) => t,
            None => return not_found(),
        }
    } else {
        match find_copy(&state, &want, &info_hash) {
            Some(t) => t,
            None => return not_found(),
        }
    };
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let list = v
        .get("peers")
        .and_then(|p| p.as_array())
        .cloned()
        .unwrap_or_default();
    if list.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "peers is required and must be a non-empty list"})),
        )
            .into_response();
    }

    let mut queued = 0usize;
    let mut rejected: Vec<String> = Vec::new();
    for p in list {
        let Some(text) = p.as_str() else { continue };
        // Named and reported rather than skipped: a typo in one address must
        // not look like a handoff that quietly did nothing.
        // `auto:<port>` means "whoever is asking, on this port". A handing-off
        // node cannot know which of its addresses this one can reach, but this
        // one knows exactly where the request came from -- so the answer is
        // resolved on the side that has it rather than guessed on the side
        // that does not.
        let resolved = match text.strip_prefix("auto:") {
            Some(port) => port
                .parse::<u16>()
                .ok()
                .map(|p| std::net::SocketAddr::new(caller.ip(), p)),
            None => text.parse::<std::net::SocketAddr>().ok(),
        };
        match resolved {
            Some(addr) => {
                typhon_engine::tracker::enqueue_explicit_dial(addr, torrent.clone());
                queued += 1;
            }
            None => rejected.push(text.to_string()),
        }
    }
    Json(serde_json::json!({"queued": queued, "rejected": rejected})).into_response()
}

/// Which engine a per-copy request means.
///
/// The same torrent may now be held by several engines, so "pause it" without
/// naming one is three different requests. The front labels a row
/// `local-<engine>` when it is here and `<node>-<engine>` when it is not, and
/// the selection carries that label through as `agent`.
///
/// A `<node>-...` label is deliberately left unstripped: it will match no local
/// engine, and the handler refuses rather than acting on this node's own copy,
/// which is a DIFFERENT copy than the one the operator clicked.
fn engine_param(query: &str, fallback: &str) -> String {
    let raw = query_param(query, "engine")
        .or_else(|| query_param(query, "agent"))
        .unwrap_or_default();
    if raw.is_empty() || raw == "local" {
        return fallback.to_string();
    }
    raw.strip_prefix("local-").unwrap_or(&raw).to_string()
}

/// The copy a request is about: the one `?agent=` names, or the first found.
///
/// Used by the routes whose ANSWER differs between copies -- live rates, peers,
/// progress, trackers and reannounce. Each copy can have its own edited tracker
/// list, and announces with its own peer_id from its own port.
pub(crate) fn find_selected(
    state: &AppState,
    query: &str,
    info_hash: &str,
) -> Option<(
    String,
    std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
)> {
    let want = engine_param(query, "");
    if want.is_empty() {
        return find_torrent(state, info_hash);
    }
    find_copy(state, &want, info_hash).map(|t| (want, t))
}

/// The copy of a torrent held by one named engine.
fn find_copy(
    state: &AppState,
    engine_id: &str,
    info_hash: &str,
) -> Option<std::sync::Arc<typhon_engine::torrent::meta::TorrentState>> {
    let key = typhon_engine::torrent::hex_decode(&info_hash.to_lowercase()).ok()?;
    state
        .engines
        .get(engine_id)
        .and_then(|e| e.manager.get(&key))
}

pub(crate) fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({"error": "torrent not found"})),
    )
        .into_response()
}

/// Files of one torrent, native shape.
async fn get_torrent_files(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let Some((_, torrent)) = find_torrent(&state, &info_hash) else {
        return not_found();
    };
    Json(torrent_files_json(&torrent)).into_response()
}

/// The native file list of one torrent: what `GET .../files` answers.
fn torrent_files_json(
    torrent: &std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
) -> serde_json::Value {
    // What each file already has on disk, so the Content tab shows what was
    // downloaded and what is still missing. It listed paths and sizes only.
    let mut done = file_done_bytes(torrent);
    // Under a check the figures say how far the check has read each file, not
    // what the torrent holds (which stays whole until the verdict lands): the
    // pieces seen over the pieces of the file, so the list climbs with the
    // check. A check still waiting for the disk has read nothing.
    // A check of one file says so for that file only: the others keep what
    // they hold, the check passes no verdict on them. A neighbour sharing a
    // piece with it is read in part, and keeps its figure too.
    let checking = torrent
        .rechecking
        .load(std::sync::atomic::Ordering::Relaxed);
    let scope = torrent.recheck_scope();
    let piece_len = u64::from(torrent.meta.piece_length.max(1));
    let in_check = |f: &typhon_engine::torrent::meta::FileEntry| match &scope {
        None => true,
        Some(s) => {
            f.length > 0
                && f.offset / piece_len >= u64::from(s.start)
                && (f.offset + f.length - 1) / piece_len < u64::from(s.end)
        }
    };
    if checking {
        for (d, f) in done.iter_mut().zip(torrent.meta.files.iter()) {
            if in_check(f) {
                *d = Some(torrent.rechecked_bytes(f.offset, f.length).unwrap_or(0));
            }
        }
    }
    let order = torrent.download_order();
    let files: Vec<serde_json::Value> = torrent
        .meta
        .files
        .iter()
        .zip(done.iter())
        .enumerate()
        .map(|(i, (f, d))| {
            serde_json::json!({
                // The id `download-order` and `filePrio` take: the list is
                // shown sorted, so its position is not it.
                "index": i,
                // Where the file is now: renamed, or the .torrent's own.
                // Below the folder (multi-file), as the .torrent gives it
                // until the file is renamed. `folder`: the folder it is in
                // now, null for a single-file torrent.
                "path": file_folder_and_path(&torrent.meta, i).1,
                "folder": file_folder_and_path(&torrent.meta, i).0,
                "size": f.length,
                // null: no piece map to tell (a stopped, never-checked torrent).
                "done": d,
                "progress": d.map(|d| if f.length == 0 { 1.0 } else { d as f64 / f.length as f64 }),
                "priority": order.file_priority(i),
                // Under the running check: its figures, not what it holds.
                "checking": checking && in_check(f),
            })
        })
        .collect();
    serde_json::json!({
        "files": files,
        "sequential": order.sequential,
        "first_last_piece": order.first_last,
        "complete": torrent.bytes_left() == 0,
        // The figures above are the check's, not the torrent's.
        "checking": checking,
    })
}

/// Rename files on the copies of a torrent that `engine` names (every copy
/// when `all`, else exactly one: an unnamed engine is refused when several
/// hold it). `paths` turns the request into the `(from, to)` pairs below the
/// save path that one copy is asked (`Err` is a 400): one for a file, one per
/// file under it for a folder.
///
/// The 409s are the engine's (`RenameError::Conflict`); `Err` carries the
/// status and the sentence.
// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
fn rename_file_on_copies(
    state: &AppState,
    hash: &str,
    engine: &str,
    all: bool,
    paths: &dyn Fn(
        &typhon_engine::torrent::meta::TorrentMeta,
    ) -> Result<Vec<(String, String)>, String>,
) -> Result<std::sync::Arc<typhon_engine::torrent::meta::TorrentState>, (StatusCode, String)> {
    use typhon_engine::torrent::RenameError;
    let copies = torrent_copies(state, hash, engine);
    if copies.is_empty() {
        return Err((StatusCode::NOT_FOUND, "torrent not found".into()));
    }
    if copies.len() > 1 && !all {
        let held: Vec<&str> = copies.iter().map(|(id, _)| id.as_str()).collect();
        return Err((
            StatusCode::CONFLICT,
            format!(
                "the torrent is held by several engines ({}): name one with ?engine=",
                held.join(", ")
            ),
        ));
    }
    let refused = |e: RenameError| match e {
        RenameError::NotFound => (StatusCode::NOT_FOUND, e.to_string()),
        RenameError::Invalid(m) => (StatusCode::BAD_REQUEST, m),
        RenameError::Conflict(m) => (StatusCode::CONFLICT, m),
    };
    // Every file of every copy is checked before one is renamed: if any
    // would refuse, none changes.
    let mut todo = Vec::new();
    for (id, copy) in &copies {
        let Some(engine) = state.engines.get(id) else {
            continue;
        };
        for (from, to) in paths(&copy.meta).map_err(|m| (StatusCode::BAD_REQUEST, m))? {
            engine
                .manager
                .can_rename_file(&copy.info_hash, &from, &to)
                .map_err(refused)?;
            todo.push((engine, copy.info_hash, from, to));
        }
    }
    for (engine, ih, from, to) in todo {
        engine
            .manager
            .rename_file(&ih, &from, &to)
            .map_err(refused)?;
    }
    Ok(copies[0].1.clone())
}

/// File `i` as the native list shows it: (folder, path below it). A
/// multi-file torrent's folder is the first component of where the file is
/// (the .torrent's name until the file is renamed into another folder); a
/// single-file torrent has none.
pub(crate) fn file_folder_and_path(
    meta: &typhon_engine::torrent::meta::TorrentMeta,
    i: usize,
) -> (Option<String>, String) {
    // Joined with `/` whatever the platform's separator is.
    let join = |p: &std::path::Path| {
        p.components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    };
    let (folder, rest) = meta.folder_split(i);
    (folder.map(|f| join(&f)), join(&rest))
}

#[derive(serde::Deserialize)]
struct FileRenameBody {
    from: String,
    to: String,
    /// The folder the new path is in; the file's current one when absent.
    #[serde(default)]
    folder: Option<String>,
    /// Which file `from` means when two files, in different folders, share it.
    #[serde(default)]
    from_folder: Option<String>,
}

/// The save-path-relative `(from, to)` a native request means.
///
/// `from` is a file's `path` in `GET .../files` (with `from_folder` if two
/// share it); `to` is its new path below `folder`, which is the file's own
/// folder unless the request names another, so a file goes to another folder
/// only by naming it. A single-file torrent has no folder: `to` is the new
/// path itself.
fn native_rename_paths(
    meta: &typhon_engine::torrent::meta::TorrentMeta,
    req: &FileRenameBody,
) -> Result<(String, String), String> {
    let n = meta.files.len();
    if !meta.multi_file {
        if req.folder.is_some() || req.from_folder.is_some() {
            return Err("a single-file torrent has no folder".into());
        }
        let from = file_folder_and_path(meta, 0).1;
        if n != 1 || from != req.from {
            return Err(format!("{:?} is not a file of this torrent", req.from));
        }
        return Ok((from, req.to.clone()));
    }
    let hits: Vec<usize> = (0..n)
        .filter(|&i| {
            let (folder, path) = file_folder_and_path(meta, i);
            path == req.from
                && req
                    .from_folder
                    .as_deref()
                    .is_none_or(|f| folder.as_deref() == Some(f))
        })
        .collect();
    let i = match hits.as_slice() {
        [i] => *i,
        [] => return Err(format!("{:?} is not a file of this torrent", req.from)),
        _ => {
            return Err(format!(
                "{:?} is in several folders: name one with \"from_folder\"",
                req.from
            ))
        }
    };
    let (folder, _) = file_folder_and_path(meta, i);
    let folder = req.folder.clone().or(folder).unwrap_or_default();
    let (cur_folder, cur_path) = file_folder_and_path(meta, i);
    let from_full = format!("{}/{cur_path}", cur_folder.unwrap_or_default());
    Ok((from_full, format!("{folder}/{}", req.to)))
}

#[derive(serde::Deserialize)]
struct FileRecheckBody {
    /// The file's `index` in `GET .../files`.
    index: usize,
}

/// `POST /api/torrents/:info_hash/files/recheck` `{"index": n}`: hash-check
/// one file, the pieces it shares with its neighbours included, and leave
/// the verdict on every other piece as it was. `?engine=` names the copy, the
/// first found otherwise. Answers the file list with `"scope"`: `"file"`, or
/// `"torrent"` when the whole torrent is checked instead because what its
/// other pieces hold is not known (`TorrentManager::recheck_file`) or it
/// shares files with another torrent (`pathclaim::guarded_recheck_file`).
async fn post_torrent_file_recheck(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let refuse = |code: StatusCode, msg: &str| {
        (code, Json(serde_json::json!({"error": msg}))).into_response()
    };
    let Ok(req) = serde_json::from_str::<FileRecheckBody>(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            r#"the body is {"index": <file index>}"#,
        );
    };
    let Some((engine_id, torrent)) = find_selected(&state, &query, &info_hash) else {
        return not_found();
    };
    if req.index >= torrent.meta.files.len() {
        return refuse(
            StatusCode::BAD_REQUEST,
            &format!("this torrent has no file {}", req.index),
        );
    }
    match crate::pathclaim::guarded_recheck_file(&state, &engine_id, &torrent, req.index) {
        Ok(scope) => {
            tracing::info!(engine = %engine_id, hash = %info_hash, file = req.index,
                scope = ?scope, "file recheck asked");
            let mut v = torrent_files_json(&torrent);
            v["ok"] = true.into();
            v["scope"] = match scope {
                typhon_engine::torrent::FileCheck::File => "file",
                typhon_engine::torrent::FileCheck::Torrent => "torrent",
            }
            .into();
            Json(v).into_response()
        }
        Err(msg) => refuse(StatusCode::CONFLICT, &msg),
    }
}

/// `POST /api/torrents/:info_hash/files/rename`
/// `{"from","to","folder"?,"from_folder"?}`: point a file of a stopped torrent
/// at another path, in the same folder or in the one `folder` names. Nothing
/// is moved on disk; see `TorrentManager::rename_file` for what is refused.
async fn post_torrent_file_rename(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let refuse = |code: StatusCode, msg: &str| {
        (code, Json(serde_json::json!({"error": msg}))).into_response()
    };
    let Ok(req) = serde_json::from_str::<FileRenameBody>(&body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            r#"the body is {"from": "<path>", "to": "<new path>"}"#,
        );
    };
    let engine = engine_param(&query, "");
    match rename_file_on_copies(&state, &info_hash, &engine, false, &|meta| {
        native_rename_paths(meta, &req).map(|p| vec![p])
    }) {
        Ok(torrent) => {
            let mut v = torrent_files_json(&torrent);
            v["ok"] = true.into();
            Json(v).into_response()
        }
        Err((code, msg)) => refuse(code, &msg),
    }
}

/// The `(from, to)` of every file below `old`, a folder as `torrents/files`
/// names it (the torrent's own folder or one inside it, `/`-separated, a
/// trailing `/` allowed), moved below `new` with the rest of its path.
fn folder_rename_paths(
    meta: &typhon_engine::torrent::meta::TorrentMeta,
    old: &str,
    new: &str,
) -> Result<Vec<(String, String)>, String> {
    let old = old.trim_end_matches('/');
    let new = new.trim_end_matches('/');
    let prefix = format!("{old}/");
    let pairs: Vec<(String, String)> = (0..meta.files.len())
        .filter_map(|i| {
            let path = meta
                .disk_rel(i)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let rest = path.strip_prefix(&prefix)?.to_string();
            Some((path, format!("{new}/{rest}")))
        })
        .collect();
    if old.is_empty() || pairs.is_empty() {
        return Err(format!("{old:?} is not a folder of this torrent"));
    }
    Ok(pairs)
}

/// Bytes of each file already held, in `meta.files` order.
///
/// Counted from the pieces held, by overlap: a piece that straddles two
/// files counts for each only the bytes that are in it, so a file's figure
/// is exact rather than "pieces held / pieces touched", which rounded a
/// small file sharing one piece with a large one to all or nothing. `None`
/// for every file when the torrent is incomplete and has no piece map to
/// read: unknown is not zero.
fn file_done_bytes(
    torrent: &std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
) -> Vec<Option<u64>> {
    let meta = &torrent.meta;
    // Every piece held, by the same rule as the list (a seed, or a seed-mode
    // add that carries no piece map). Not its progress: that reads 100 % with
    // files skipped.
    if typhon_engine::rpc::dispatch::torrent_core(torrent).num_have >= meta.num_pieces() {
        return meta.files.iter().map(|f| Some(f.length)).collect();
    }
    let Some(picker) = torrent.picker.get() else {
        return vec![None; meta.files.len()];
    };
    let p = picker.lock().unwrap_or_else(|e| e.into_inner());
    let piece_len = meta.piece_length.max(1) as u64;
    meta.files
        .iter()
        .map(|f| {
            if f.length == 0 {
                return Some(0);
            }
            Some(held_bytes(f.offset, f.length, piece_len, |i| {
                p.has_piece(i as u32)
            }))
        })
        .collect()
}

/// Bytes of the stream range `[offset, offset + len)` covered by held pieces.
fn held_bytes(offset: u64, len: u64, piece_len: u64, has: impl Fn(u64) -> bool) -> u64 {
    let (first, last) = file_piece_range(offset, len, piece_len);
    let end = offset + len;
    (first..=last)
        .filter(|i| has(*i))
        .map(|i| {
            end.min((i + 1) * piece_len)
                .saturating_sub(offset.max(i * piece_len))
        })
        .sum()
}

/// Trackers of one torrent, grouped by tier, plus the engine holding it.
/// A peer id as a human reads it: printable bytes kept, the rest escaped.
///
/// The tail is random binary, so a plain from_utf8 would either fail or render
/// as replacement characters and make two different ids look identical.
fn printable_peer_id(id: &[u8; 20]) -> String {
    id.iter()
        .map(|&b| {
            if (0x20..0x7f).contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02x}")
            }
        })
        .collect()
}

async fn get_torrent_trackers(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let Some((engine, torrent)) = find_selected(&state, &query, &info_hash) else {
        return not_found();
    };
    // The LIVE list, not the one baked into the .torrent: an operator who edited
    // the trackers expects to see what will actually be announced to.
    let tiers = torrent.live_trackers.read().clone();

    // The identity a tracker was last actually told, beside the one the current
    // policy would send. An override applies at the NEXT announce, so these two
    // disagree for a while -- and without showing both, the only way to know
    // which torrents have caught up is to wait and hope.
    let (announced, announced_at) = match *torrent.announced_peer_id.read() {
        Some((id, at)) => (Some(printable_peer_id(&id)), Some(at)),
        None => (None, None),
    };
    let next = state
        .engines
        .engines()
        .iter()
        .find(|e| e.id == engine)
        .and_then(|e| e.announce_policy.get())
        .map(|handle| {
            let p = handle
                .read()
                .map(|p| p.clone())
                .unwrap_or_else(|e| e.into_inner().clone());
            // The torrent's own id (`peer_id_or`).
            printable_peer_id(
                &torrent.peer_id_or(crate::announce::policy::announced_peer_id(&p, &tiers)),
            )
        });

    Json(serde_json::json!({
        "engine": engine,
        "trackers": tiers,
        // None until this torrent has announced at least once since startup.
        "announced_peer_id": announced,
        "announced_at": announced_at,
        "next_peer_id": next,
        "peer_id_pending": match (&announced, &next) {
            (Some(a), Some(n)) => a != n,
            // Never announced yet: nothing has been told to anyone, so there is
            // nothing stale to warn about.
            _ => false,
        },
    }))
    .into_response()
}

/// First and last piece a file touches.
///
/// From the file's own offset in the stream, not a running sum of the listed
/// lengths: BEP 47 padding files are dropped from `meta.files` but still take
/// room in the stream, so a running sum drifts back by every pad before it.
fn file_piece_range(offset: u64, len: u64, piece_len: u64) -> (u64, u64) {
    let first = offset / piece_len;
    let last = if len == 0 {
        first
    } else {
        (offset + len - 1) / piece_len
    };
    (first, last)
}

/// The `** [DHT] **` and `** [PeX] **` rows of a torrent's trackers, by
/// qBittorrent's rule: disabled (status 0) when the torrent is private or its
/// engine runs without that source, else working.
fn dht_pex_pseudo_rows(
    state: &AppState,
    engine_id: &str,
    torrent: &typhon_engine::torrent::meta::TorrentState,
) -> [serde_json::Value; 2] {
    let engines = state.engines.engines();
    let manager = engines
        .iter()
        .find(|e| e.id == engine_id)
        .map(|e| &e.manager);
    let private = !torrent.meta.allows_peer_discovery();
    let msg = if private {
        "This torrent is private"
    } else {
        ""
    };
    let row = |url: &str, on: bool| {
        let status = if on && !private { 2 } else { 0 };
        serde_json::json!({
            "msg": msg, "num_downloaded": 0, "num_leeches": 0, "num_peers": 0,
            "num_seeds": 0, "status": status, "tier": "", "url": url,
        })
    };
    [
        row("** [DHT] **", manager.is_some_and(|m| m.dht().is_some())),
        row("** [PeX] **", manager.is_some_and(|m| m.policy().pex())),
    ]
}

/// The `** [LSD] **` row of a torrent's trackers, as LSD really stands for it:
/// disabled (status 0) when its engine runs no LSD or the torrent is private,
/// else working with the LAN peers LSD found for it in `num_peers`.
fn lsd_pseudo_row(
    state: &AppState,
    engine_id: &str,
    torrent: &typhon_engine::torrent::meta::TorrentState,
) -> serde_json::Value {
    let lsd = state
        .engines
        .engines()
        .iter()
        .find(|e| e.id == engine_id)
        .and_then(|e| e.manager.lsd().cloned());
    let (status, peers, msg) = match lsd {
        _ if !torrent.meta.allows_peer_discovery() => (0, 0, "This torrent is private"),
        None => (0, 0, "LSD is off for this engine"),
        Some(s) => (2, s.found_for(&torrent.info_hash), ""),
    };
    serde_json::json!({
        "msg": msg, "num_downloaded": 0, "num_leeches": 0, "num_peers": peers,
        "num_seeds": 0, "status": status, "tier": "", "url": "** [LSD] **",
    })
}

/// Pause or resume one race torrent.
///
/// Separate from the hoard routes because the lookup is scoped to the session:
/// the same info hash can legitimately exist in both engines, and acting on the
/// wrong one is invisible until a race torrent stops seeding.
async fn race_pause_one(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;
    set_one_paused(&state, "race", &info_hash, true)
}

async fn race_resume_one(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;
    set_one_paused(&state, "race", &info_hash, false)
}

fn set_one_paused(state: &AppState, engine: &str, prefix: &str, paused: bool) -> Response {
    let resolved = {
        let store = state.store.lock().unwrap();
        match store.resolve_hash_in(engine, prefix) {
            Some(hash) => {
                if let Err(e) = store.set_paused_everywhere(&hash, paused) {
                    drop(store);
                    return store_refused(state, "pause", e);
                }
                Some(hash)
            }
            None => None,
        }
    };
    match resolved {
        Some(hash) => {
            // The intent covers every copy, so the stop has to as well.
            apply_pause_everywhere(state, &hash, paused);
            Json(serde_json::json!({"status": "ok"})).into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "torrent not found"})),
        )
            .into_response(),
    }
}

/// ⚠⚠ `deny_unknown_fields` IS THE POINT OF THIS STRUCT, NOT A DETAIL.
///
/// Until 2026-09-16 the error message for this body read
/// `expected {action, filter, exclude, hashes}` while the struct declared no
/// `filter` at all. The browser believed the message and sent the filter for
/// any selection over 500 rows, serde dropped the unknown key without a word,
/// `hashes` defaulted to empty -- and empty meant THE WHOLE ENGINE. A start
/// aimed at 70k torrents of one tracker started all 293k instead, and nothing in the
/// request, the response or the logs said so.
///
/// A field this API does not implement must now be a 400. Silence is what made
/// the incident invisible.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BulkBody {
    #[serde(default)]
    action: String,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    hashes: Vec<String>,
    /// Opt IN to "every torrent in this engine". Never inferred from an empty
    /// list: that inference is exactly what turned a filtered selection into
    /// the whole library.
    #[serde(default)]
    all: bool,
}

/// Apply start/stop to a named set, minus an exclusion list.
///
/// The matched COUNT is answered on purpose: the filter exists both here and in
/// the browser, so the only real risk is the two drifting apart, and a visible
/// number turns that from a silent wrong-set into something somebody notices.
async fn bulk_action(state: &AppState, engine: &str, body: &str) -> Response {
    let req: BulkBody = match serde_json::from_str::<BulkBody>(body) {
        Ok(req) => req,
        // The parse error is echoed back. `deny_unknown_fields` names the
        // offending key, which is the whole point: a caller sending `filter`
        // now learns that this endpoint has never implemented one.
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "expected {action, hashes, exclude, all}",
                    "detail": e.to_string(),
                })),
            )
                .into_response()
        }
    };
    let stop = match req.action.as_str() {
        "stop" => true,
        "start" => false,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "action must be \"stop\" or \"start\""})),
            )
                .into_response()
        }
    };

    let excluded: std::collections::HashSet<String> =
        req.exclude.iter().map(|h| h.to_lowercase()).collect();

    // ⚠⚠ AN EMPTY `hashes` IS A REFUSAL, NOT A WILDCARD.
    //
    // 3.x read an empty list as "every torrent in the engine", and that is what
    // fired on 2026-09-16: the browser sent a filter this endpoint never
    // implemented, serde dropped it, and the empty default started all 293k
    // torrents instead of the 70k the operator had selected. The old contract
    // is reachable, but only by SAYING so with `"all": true`.
    //
    // "Everything" is the ENGINE's list, not the front store's. The two differ
    // -- 486 torrents in the race engine against 148 rows in the store, the gap
    // recorded in project_hydra_api_db_count_gap -- and counting from the store
    // would silently leave 338 torrents running.
    let targets: Vec<String> = if req.hashes.is_empty() {
        if !req.all {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "hashes is empty; pass \"all\": true to mean every torrent in this engine",
                })),
            )
                .into_response();
        }
        match state.engines.get(engine) {
            Some(e) => e
                .manager
                .all()
                .iter()
                .filter_map(|t| {
                    typhon_engine::rpc::dispatch::torrent_to_json(t)
                        .get("info_hash")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                })
                .collect(),
            None => Vec::new(),
        }
    } else {
        req.hashes.iter().map(|h| h.to_lowercase()).collect()
    };

    let selected: Vec<String> = targets
        .into_iter()
        .filter(|h| !excluded.contains(h))
        .collect();
    let matched = selected.len();

    // ONE transaction, off the async runtime.
    //
    // Both halves matter. The loop used to call a single-statement update per
    // hash -- 293k autocommits, ~17 rows/s measured -- while holding a
    // std::sync::Mutex across every await-free iteration of it. Every other
    // worker that wanted the store blocked its whole thread, so the API stopped
    // accepting connections entirely for half an hour. The batch makes the work
    // short; spawn_blocking keeps what is left off the tokio workers.
    let applied = {
        let state = state.clone();
        let hashes = selected.clone();
        let engine = engine.to_string();
        match tokio::task::spawn_blocking(move || {
            let store = state.store.lock().unwrap();
            // This engine's copy alone, the one started or stopped below.
            store.set_paused_batch(&hashes, &engine, stop)
        })
        .await
        {
            Ok(Ok(n)) => n,
            // The store row may not exist -- see the count gap above. A failed
            // write is reported, not swallowed: `let _ =` on this path is what
            // let a half-applied bulk look like a clean one. The engine is
            // left alone then: it would do one thing and the store say
            // another until the next restart.
            Ok(Err(e)) => {
                tracing::error!("[api] bulk {} failed to write: {e}", req.action);
                return bulk_not_written();
            }
            Err(e) => {
                tracing::error!("[api] bulk {} panicked: {e}", req.action);
                return bulk_not_written();
            }
        }
    };

    // The intent is written; now stop or start the transfers it describes.
    // `bulk_action` used to skip this entirely, so a bulk start marked 293k rows
    // as running in the database and left the engine seeding none of them --
    // the rows said one thing and the engine did another until the next restart.
    for hash in &selected {
        apply_pause_to_engine(state, engine, hash, stop);
    }
    Json(serde_json::json!({
        "status": "ok",
        "action": req.action,
        "matched": matched,
        "applied": applied,
        "failed": matched.saturating_sub(applied),
    }))
    .into_response()
}

/// A bulk start or stop the store refused: nothing was changed.
fn bulk_not_written() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({"error": "the store refused the change: nothing was started or stopped"})),
    )
        .into_response()
}

async fn hoard_bulk(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;
    bulk_action(&state, "hoard", &body).await
}

async fn race_bulk(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;
    bulk_action(&state, "race", &body).await
}

#[derive(serde::Deserialize, Default)]
struct TrackerEdit {
    #[serde(default)]
    op: String,
    #[serde(default)]
    urls: Vec<String>,
    #[serde(default)]
    from: String,
    #[serde(default)]
    to: String,
    /// An explicit tier structure for op=set. The editor sends this: a flat
    /// list would flatten every fallback URL into its own tier and change the
    /// order trackers are tried in.
    #[serde(default)]
    tiers: Vec<Vec<String>>,
}

/// Edit the tracker list of one torrent.
fn edit_trackers(state: &AppState, info_hash: &str, req: &TrackerEdit) -> Response {
    match edit_trackers_core_selected(state, info_hash, req, "") {
        Ok((next, changed)) => {
            Json(serde_json::json!({"trackers": next, "changed": changed})).into_response()
        }
        Err((StatusCode::NOT_FOUND, _)) => not_found(),
        Err((code, message)) => (code, Json(serde_json::json!({"error": message}))).into_response(),
    }
}

/// Add announce URLs to one torrent through the editor's own path. For a
/// workflow action; answers whether anything changed.
pub(crate) fn add_trackers_to(
    state: &AppState,
    info_hash: &str,
    urls: &[String],
) -> Result<bool, String> {
    let req = TrackerEdit {
        op: "add".into(),
        urls: urls.to_vec(),
        ..Default::default()
    };
    edit_trackers_core(state, info_hash, &req)
        .map(|(_, changed)| changed)
        .map_err(|(_, m)| m)
}

/// Move one torrent's announce URLs from host `from` to host `to` through the
/// editor's own path (stored-blob check, persisted resume record, reconnect
/// ring). The error carries the status the route would have answered.
pub(crate) fn rehost_torrent(
    state: &AppState,
    info_hash: &str,
    from: &str,
    to: &str,
) -> Result<bool, (StatusCode, String)> {
    let req = TrackerEdit {
        op: "rehost".into(),
        from: from.to_string(),
        to: to.to_string(),
        ..Default::default()
    };
    edit_trackers_core(state, info_hash, &req).map(|(_, changed)| changed)
}

/// The same for a format move: `from` and `to` are the two templates.
pub(crate) fn reformat_torrent(
    state: &AppState,
    info_hash: &str,
    from: &str,
    to: &str,
) -> Result<bool, (StatusCode, String)> {
    let req = TrackerEdit {
        op: "reformat".into(),
        from: from.to_string(),
        to: to.to_string(),
        ..Default::default()
    };
    edit_trackers_core(state, info_hash, &req).map(|(_, changed)| changed)
}

// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
fn edit_trackers_core(
    state: &AppState,
    info_hash: &str,
    req: &TrackerEdit,
) -> Result<(Vec<Vec<String>>, bool), (StatusCode, String)> {
    edit_trackers_core_selected(state, info_hash, req, "")
}

#[allow(clippy::type_complexity)]
fn edit_trackers_core_selected(
    state: &AppState,
    info_hash: &str,
    req: &TrackerEdit,
    query: &str,
) -> Result<(Vec<Vec<String>>, bool), (StatusCode, String)> {
    let Some((engine_id, torrent)) = find_selected(state, query, info_hash) else {
        return Err((StatusCode::NOT_FOUND, "torrent not found".into()));
    };

    // The row carries its tracker host, so an edit changes what the list
    // paints. Tell the reconnect ring, or a client returning on its cursor
    // keeps showing the old tracker until it reloads everything.
    state.reconnect.record_changed(&[info_hash.to_string()]);

    let current = torrent.live_trackers.read().clone();
    let outcome = if req.op == "set" && !req.tiers.is_empty() {
        crate::trackeredit::from_tiers(&req.tiers).map(|next| {
            let changed = !crate::trackeredit::same(&current, &next);
            (next, changed)
        })
    } else {
        crate::trackeredit::apply(&current, &req.op, &req.urls, &req.from, &req.to)
    };

    match outcome {
        Ok((next, changed)) => {
            // The persistence check comes AFTER the edit is computed, and only
            // when something actually changed. Order matters twice over: a URL
            // with a bad scheme must report the bad scheme rather than a
            // storage problem, and an edit that changes nothing needs no
            // storage at all -- removing a tracker the torrent does not have
            // answers 200, not 400.
            if changed {
                let saveable = {
                    let store = state.store.lock().unwrap();
                    store.has_torrent_blob(info_hash)
                };
                if !saveable {
                    // Editing only the live list would look like success and
                    // revert at the next restart: the operator would believe a
                    // tracker was added and find out weeks later, when the
                    // credit did not arrive.
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "this torrent has no stored .torrent yet, so the edit could not be saved. \
A torrent added moments ago is written to the store on the next state sync; try again shortly"
                            .to_string(),
                    ));
                }
                // Through the engine, which writes the resume record now. 4.3
                // set the live list only, so the edit lived in memory until
                // the next periodic save, and a kill before it lost the edit
                // the UI had called "kept across restarts".
                match state.engines.get(&engine_id) {
                    Some(engine) => engine
                        .manager
                        .set_trackers(&torrent.info_hash, next.clone())
                        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?,
                    None => *torrent.live_trackers.write() = next.clone(),
                }
            }
            Ok((next, changed))
        }
        Err(message) => Err((StatusCode::BAD_REQUEST, message)),
    }
}

async fn post_torrent_trackers(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let Ok(req) = serde_json::from_str::<TrackerEdit>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid body"})),
        )
            .into_response();
    };
    match edit_trackers_core_selected(&state, &info_hash.to_lowercase(), &req, &query) {
        Ok((trackers, changed)) => {
            Json(serde_json::json!({"trackers": trackers, "changed": changed})).into_response()
        }
        Err((code, message)) => (code, Json(serde_json::json!({"error": message}))).into_response(),
    }
}

/// Add one tracker.
///
/// Goes through the same edit path as everything else. It used to call a no-op
/// on both engines and answer 200, so every caller since believed it had added
/// a tracker -- it now either works or says why.
async fn post_add_tracker(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let url = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("url").and_then(|u| u.as_str()).map(str::to_string))
        .unwrap_or_default();
    if url.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "url is required"})),
        )
            .into_response();
    }
    let req = TrackerEdit {
        op: "add".into(),
        urls: vec![url],
        ..Default::default()
    };
    edit_trackers(&state, &info_hash.to_lowercase(), &req)
}

#[derive(serde::Deserialize)]
struct SettingChange {
    #[serde(default)]
    section: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    value: serde_json::Value,
}

#[derive(serde::Deserialize)]
struct SettingsBody {
    #[serde(default)]
    changes: Vec<SettingChange>,
}

/// What the text of a config sets as credentials: the API key, and the account.
/// `None` when it is not TOML.
fn credentials_in(doc: &str) -> Option<(Option<toml::Value>, Option<toml::Value>)> {
    let t = toml::from_str::<toml::Value>(doc).ok()?;
    let key = t.get("daemon").and_then(|d| d.get("api_key")).cloned();
    Some((key, t.get("auth").cloned()))
}

/// Apply a batch of edits to default.toml.
///
/// Every change goes through set_toml_value, which REFUSES a key that is not
/// already there. That is the guard that keeps a typo from creating a second
/// setting nobody reads while the real one keeps its old value.
async fn post_settings(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let Ok(mut req) = serde_json::from_str::<SettingsBody>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid body"})),
        )
            .into_response();
    };
    if req.changes.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "no changes"})),
        )
            .into_response();
    }

    // One spelling of a key from here on: the editor finds a key whether it is
    // quoted or not, so every check by name below has to see the bare one.
    for c in &mut req.changes {
        c.key = crate::tomledit::bare_key(&c.key);
    }

    // The credentials are the key's to change. A session cookie reads the
    // settings and edits the rest of them, but sets neither the control-plane
    // key nor the login: that takes the key, or the password route.
    let by_key = key_authorised(&state, &headers, &query);
    let credentials_refused = || {
        (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "credentials are changed with the API key"})),
        )
            .into_response()
    };
    if !by_key
        && req.changes.iter().any(|c| {
            !is_kept_secret(&c.key, &c.value)
                && ((c.section == "daemon" && c.key == "api_key")
                    || c.section == "auth"
                    || c.section.starts_with("auth."))
        })
    {
        return credentials_refused();
    }

    let writer = crate::cfgfile::lock();
    let Ok(mut doc) = std::fs::read_to_string(&state.config_path) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "cannot read the config"})),
        )
            .into_response();
    };
    // Already in the file: said in the log, and no reason to refuse the rest.
    let unreadable_before = toml::from_str::<Config>(&doc)
        .map(|c| c.unreadable_engine_keys())
        .unwrap_or_default();
    let before = credentials_in(&doc);

    for change in &req.changes {
        if is_kept_secret(&change.key, &change.value)
            || (change.section == "announce_passkeys" && change.value.as_str() == Some(SECRET_MASK))
        {
            continue;
        }
        let unmasked;
        let value = match change.value.as_str() {
            Some(sent) if PROXY_URL_KEYS.contains(&change.key.as_str()) => {
                // The table set_toml_value edits: the first one under that
                // header, so the first entry of an [[engine]] array.
                let lookup = || {
                    let t = toml::from_str::<toml::Value>(&doc).ok()?;
                    let table = change
                        .section
                        .split('.')
                        .filter(|s| !s.is_empty())
                        .try_fold(&t, |t, s| {
                            let v = t.get(s)?;
                            v.as_array().map_or(Some(v), |a| a.first())
                        })?;
                    table.get(&change.key)?.as_str().map(String::from)
                };
                let masked = proxy_password_span(sent).is_some_and(|r| &sent[r] == SECRET_MASK);
                let stored = match (masked, lookup()) {
                    (false, _) => String::new(),
                    (true, Some(s)) => s,
                    // A mask whose password cannot be found: keep the file.
                    (true, None) => continue,
                };
                unmasked = serde_json::Value::String(unmask_proxy_url(sent, &stored));
                &unmasked
            }
            _ => &change.value,
        };
        let literal = match crate::tomledit::toml_scalar(value) {
            Ok(v) => v,
            Err(message) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error":
                        format!("[{}] {}: {}", change.section, change.key, message)})),
                )
                    .into_response()
            }
        };
        // The one exception to "the key must already be there": the live
        // engine keys, in [race] / [hoard]. Every file from before 4.4 lacks
        // the rate caps and `choking`, and a refusal would make them settable
        // nowhere; a name on this short list cannot be a typo.
        // `enable_lsd` too: no file from before 4.4 has it, and its switch is
        // offered in the settings tab all the same (applied at restart).
        // `[daemon] preallocate` likewise: the key is commented out in the
        // template, so it is absent from nearly every file, and its switch is
        // offered next to the duplicate-data method (applied at restart).
        // The recheck limits too: commented out, shown at their default.
        let creatable = ((change.section == "race" || change.section == "hoard")
            && (LIVE_SESSION_KEYS.contains(&change.key.as_str()) || change.key == "enable_lsd"))
            || (change.section == "daemon"
                && (change.key == "preallocate"
                    || LIVE_DAEMON_KEYS.contains(&change.key.as_str())));
        let edited =
            match crate::tomledit::set_toml_value(&doc, &change.section, &change.key, &literal) {
                Err(_) if creatable => crate::tomledit::set_toml_table(
                    &doc,
                    &change.section,
                    &[(change.key.clone(), literal.clone())],
                ),
                other => other,
            };
        match edited {
            Ok(next) => doc = next,
            Err(message) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": message})),
                )
                    .into_response()
            }
        }
    }

    // The same refusal on the result: a file may spell a key in ways the names
    // above do not (`daemon.api_key = ...` at its top).
    if !by_key && credentials_in(&doc).is_some_and(|after| Some(after) != before) {
        return credentials_refused();
    }

    // Never commit a config that no longer parses: the next restart would fail
    // and the UI that wrote it would have no idea. "Parses" is the Config type,
    // not just TOML: a string for a port is valid TOML and a daemon that will
    // not boot.
    match toml::from_str::<Config>(&doc) {
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "edited config no longer parses"})),
            )
                .into_response();
        }
        // Refused at startup, so refused here: the next start would fail.
        Ok(c) => {
            // An engine's own block is not typed by `Config`: a value of the
            // wrong type there would be ignored at the next start.
            if let Some(key) = c
                .unreadable_engine_keys()
                .into_iter()
                .find(|k| !unreadable_before.contains(k))
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": format!("{key} has a value of the wrong type")
                    })),
                )
                    .into_response();
            }
            if let Err(e) = c.check() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": e})),
                )
                    .into_response();
            }
        }
    }
    if let Err(e) = crate::cfgfile::write_edit(&state.config_path, &doc) {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({"error": crate::cfgfile::ROOTS_REFUSED})),
            )
                .into_response();
        }
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "cannot write the config"})),
        )
            .into_response();
    }
    if let Ok(reloaded) = toml::from_str::<Config>(&doc) {
        state.set_cfg(reloaded);
    }
    drop(writer);
    // Rate caps, peer timeout and choker reach the running engines now.
    let applied_live = state.engines.apply_config(&state.cfg());
    let needs_restart = |c: &&SettingChange| {
        let live = if c.section == "daemon" {
            LIVE_DAEMON_KEYS
        } else {
            LIVE_SESSION_KEYS
        };
        !live.contains(&c.key.as_str())
    };
    for c in req.changes.iter().filter(needs_restart) {
        if !crate::restartwait::read_live(&c.section, &c.key) {
            state
                .restart_wait
                .add(format!("{}.{}", c.section, c.key).trim_start_matches('.'));
        }
    }

    Json(serde_json::json!({
        "status": "ok",
        "changed": req.changes.len(),
        // One notification per local engine, as with the announce settings.
        "agents_notified": state.engines.engines().len(),
        "applied_live": applied_live,
        // Most config edits land in the file, not in the running engines: the
        // UI says so rather than letting an operator believe the change is
        // live. A batch made only of keys `apply_config` carries is live.
        "restart_required": req.changes.iter().any(|c| needs_restart(&c)),
    }))
    .into_response()
}

#[derive(serde::Deserialize)]
struct BaselineBody {
    #[serde(default)]
    total_uploaded: i64,
    #[serde(default)]
    total_downloaded: i64,
}

/// Set the lifetime carry-over figures.
///
/// This is how an operator tells Hydra what the library had transferred before
/// it started counting -- after a migration from another client, typically. It
/// overwrites rather than adds, which is why the endpoint echoes back what it
/// stored: a mistyped figure is visible immediately instead of quietly becoming
/// the new truth.
async fn post_baseline(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let Ok(req) = serde_json::from_str::<BaselineBody>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid body"})),
        )
            .into_response();
    };
    let written =
        state
            .store
            .lock()
            .unwrap()
            .set_counter("global", req.total_uploaded, req.total_downloaded);
    if let Err(e) = written {
        return store_refused(&state, "baseline", e);
    }
    Json(serde_json::json!({
        "status": "ok",
        "total_uploaded": req.total_uploaded,
        "total_downloaded": req.total_downloaded,
    }))
    .into_response()
}

/// One background job.
async fn get_job(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let job = {
        let store = state.store.lock().unwrap();
        store.job(&id)
    };
    match job {
        Some(job) => Json(job_view(&job)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no such job"})),
        )
            .into_response(),
    }
}

/// The changelog, embedded in the binary.
///
/// 3.x embeds it too (embed.go) rather than reading a file: a release is one
/// binary, and a changelog that lives beside it is a changelog that goes
/// missing in a container. Compiled in, it cannot.
///
/// Not the file as it is: `build.rs` writes CHANGELOG.md, with the fragments of
/// `changelog.d/` that no release has assembled yet above it as a
/// `## Unreleased` section, to OUT_DIR. A binary built between two releases
/// says what it carries; one built from a release is the file itself.
const CHANGELOG: &str = include_str!(concat!(env!("OUT_DIR"), "/CHANGELOG.md"));

async fn get_changelog() -> Response {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/markdown; charset=utf-8",
        )],
        CHANGELOG,
    )
        .into_response()
}

#[derive(serde::Deserialize)]
struct DialLimits {
    #[serde(default)]
    max_dials_per_sec: Option<f64>,
    #[serde(default)]
    max_connections: Option<i64>,
}

// ---------------------------------------------------------------------------
// Rate caps
//
// Three levels, see `typhon_engine::torrent::ratelimit`: the client (qBit's
// "global" limit, in the store), the engine (`upload_rate_limit` /
// `download_rate_limit` in the TOML, bytes/s), the torrent (its resume record).
// The native routes take KiB/s, in fields that say so (`up_kib`): it is what
// a person types, and the name keeps the two units from being confused.
// ---------------------------------------------------------------------------

/// Store key of the client-wide caps, `{"up": bytes/s, "down": bytes/s}`.
const CLIENT_RATE_LIMITS_KEY: &str = "client_rate_limits";

/// The config keys a save applies to the running engines without a restart.
/// The queue and the share limits are on the list because their workers read
/// the live config on every pass (`workers::spawn_download_slots`,
/// `workers::spawn_share_limits`), not because `apply_config` carries them.
const LIVE_SESSION_KEYS: &[&str] = &[
    "default_save_path",
    "upload_rate_limit",
    "download_rate_limit",
    "peer_timeout",
    "peer_encryption",
    "max_unknown_infohash_per_ip",
    "choking",
    "max_uploads_per_torrent",
    "max_uploads",
    "active_downloads",
    "queueing",
    "active_seeds",
    "active_limit",
    "dont_count_slow_torrents",
    "slow_torrent_dl_rate_threshold",
    "slow_torrent_ul_rate_threshold",
    "slow_torrent_inactive_timer",
    "max_ratio",
    "max_seeding_time",
    "max_inactive_seeding_time",
    "share_limit_action",
    // Read by the scheduler on every cycle (`Engine::announce_sort`).
    "announce_sort",
];

/// The `[daemon]` keys a save applies without a restart (`apply_config`
/// carries them to the engine).
const LIVE_DAEMON_KEYS: &[&str] = &[
    "recheck_torrents",
    "recheck_per_disk",
    "recheck_pieces",
    "read_cache_mb",
    "verify_on_upload",
];

/// Put the stored client-wide caps back on the engines. Called once at boot.
pub fn restore_client_rate_limits(state: &AppState) {
    let stored = state
        .store
        .read()
        .ok()
        .and_then(|s| s.setting(CLIENT_RATE_LIMITS_KEY).ok().flatten());
    let v: serde_json::Value = stored
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let client = state.engines.client_rates();
    client
        .up
        .set_rate(v.get("up").and_then(|x| x.as_u64()).unwrap_or(0));
    client
        .down
        .set_rate(v.get("down").and_then(|x| x.as_u64()).unwrap_or(0));
}

/// Set one direction of the client-wide cap (bytes/s, 0 = none) and persist
/// both. False when the store refused the write: the cap is live, but would
/// not survive a restart, and the caller says so.
fn set_client_rate_limit(
    state: &AppState,
    dir: typhon_engine::torrent::ratelimit::Dir,
    bytes: u64,
) -> bool {
    let client = state.engines.client_rates();
    client.get(dir).set_rate(bytes);
    let doc = serde_json::json!({"up": client.up.rate(), "down": client.down.rate()}).to_string();
    match state.store.lock() {
        Ok(s) => s.put_setting(CLIENT_RATE_LIMITS_KEY, &doc).is_ok(),
        Err(_) => false,
    }
}

/// Every local copy of a torrent, or the one `engine` names.
fn torrent_copies(
    state: &AppState,
    hash: &str,
    engine: &str,
) -> Vec<(
    String,
    std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
)> {
    let Ok(key) = typhon_engine::torrent::hex_decode(&hash.to_lowercase()) else {
        return Vec::new();
    };
    state
        .engines
        .engines()
        .iter()
        .filter(|e| engine.is_empty() || e.id == engine)
        .filter_map(|e| e.manager.get(&key).map(|t| (e.id.clone(), t)))
        .collect()
}

fn torrent_limits_json(
    engine: &str,
    t: &typhon_engine::torrent::meta::TorrentState,
) -> serde_json::Value {
    let (up, down) = t.rate_limits();
    serde_json::json!({
        "engine": engine,
        "upload_limit": up,
        "download_limit": down,
        "up_kib": up / 1024,
        "down_kib": down / 1024,
    })
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TorrentLimitsBody {
    #[serde(default)]
    up_kib: Option<i64>,
    #[serde(default)]
    down_kib: Option<i64>,
}

/// One torrent's own rate caps, per local copy (`?engine=` for one).
async fn get_torrent_limits(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let hash = {
        let store = state.store.read().unwrap_or_else(|p| p.into_inner());
        store
            .resolve_hash(&info_hash)
            .unwrap_or_else(|| info_hash.to_lowercase())
    };
    let copies = torrent_copies(&state, &hash, &engine_param(&query, ""));
    if copies.is_empty() {
        return not_found();
    }
    let list: Vec<_> = copies
        .iter()
        .map(|(e, t)| torrent_limits_json(e, t))
        .collect();
    Json(serde_json::json!({"info_hash": hash, "copies": list})).into_response()
}

/// Set one torrent's own rate caps: `{"up_kib": n, "down_kib": n}`, KiB/s,
/// either optional, 0 (or negative) lifts it. Every local copy unless
/// `?engine=` names one. Live and persisted with the torrent's resume record
/// at once; answers what the engine now holds, read back.
async fn post_torrent_limits(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let req: TorrentLimitsBody = match serde_json::from_str(&body) {
        Ok(r) => r,
        Err(e) => return bad_request(&format!("invalid body: {e}")),
    };
    if req.up_kib.is_none() && req.down_kib.is_none() {
        return bad_request("need up_kib and/or down_kib (KiB/s, 0 = unlimited)");
    }
    let hash = {
        let store = state.store.read().unwrap_or_else(|p| p.into_inner());
        store
            .resolve_hash(&info_hash)
            .unwrap_or_else(|| info_hash.to_lowercase())
    };
    let copies = torrent_copies(&state, &hash, &engine_param(&query, ""));
    if copies.is_empty() {
        return not_found();
    }
    let up = req
        .up_kib
        .map(typhon_engine::torrent::ratelimit::kib_to_bytes);
    let down = req
        .down_kib
        .map(typhon_engine::torrent::ratelimit::kib_to_bytes);
    let mut list = Vec::new();
    for (engine, t) in &copies {
        if let Some(e) = state.engines.get(engine) {
            if let Err(msg) = e.manager.set_torrent_rate_limits(&t.info_hash, up, down) {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": msg})),
                )
                    .into_response();
            }
        }
        list.push(torrent_limits_json(engine, t));
    }
    Json(serde_json::json!({"info_hash": hash, "copies": list})).into_response()
}

// --- Download order: file priorities, sequential, first/last piece ----------
//
// The order pieces are fetched in, and with priority 0 the files that are not
// fetched at all.

/// Apply `edit` to the download order of each copy, through its engine, which
/// persists it at once. A failure means the copy left between the lookup and
/// the edit: nothing to order any more.
fn edit_download_order(
    state: &AppState,
    copies: &[(
        String,
        std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
    )],
    edit: impl Fn(&mut typhon_engine::torrent::piece_picker::DownloadOrder),
) -> Result<(), String> {
    let mut failed = Vec::new();
    for (engine, t) in copies {
        if let Some(e) = state.engines.get(engine) {
            if let Err(msg) = e.manager.update_download_order(&t.info_hash, |o| edit(o)) {
                tracing::error!(engine = %engine, "download order not applied: {msg}");
                failed.push(format!("{engine}: {msg}"));
            }
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("; "))
    }
}

/// Is one of these copies in a race engine, where no file can be skipped?
fn any_in_race(
    state: &AppState,
    copies: &[(
        String,
        std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
    )],
) -> bool {
    copies
        .iter()
        .any(|(id, _)| state.engines.get(id).is_some_and(|e| e.role == "race"))
}

fn download_order_json(
    engine: &str,
    t: &typhon_engine::torrent::meta::TorrentState,
) -> serde_json::Value {
    let o = t.download_order();
    let prio: Vec<u8> = (0..t.meta.files.len())
        .map(|i| o.file_priority(i))
        .collect();
    serde_json::json!({
        "engine": engine,
        "sequential": o.sequential,
        "first_last_piece": o.first_last,
        "file_priorities": prio,
        // A complete torrent keeps its order and shows it, with nothing left
        // to fetch for it to act on.
        "complete": t.bytes_left() == 0,
    })
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DownloadOrderBody {
    #[serde(default)]
    sequential: Option<bool>,
    #[serde(default)]
    first_last_piece: Option<bool>,
    /// Indices in the torrent's file list, with `priority` for all of them.
    #[serde(default)]
    file_ids: Option<Vec<usize>>,
    #[serde(default)]
    priority: Option<i64>,
}

/// One torrent's download order, per local copy (`?engine=` for one).
async fn get_torrent_download_order(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let hash = {
        let store = state.store.read().unwrap_or_else(|p| p.into_inner());
        store
            .resolve_hash(&info_hash)
            .unwrap_or_else(|| info_hash.to_lowercase())
    };
    let copies = torrent_copies(&state, &hash, &engine_param(&query, ""));
    if copies.is_empty() {
        return not_found();
    }
    let list: Vec<_> = copies
        .iter()
        .map(|(e, t)| download_order_json(e, t))
        .collect();
    Json(serde_json::json!({"info_hash": hash, "copies": list})).into_response()
}

/// Set one torrent's download order: `sequential`, `first_last_piece`, and
/// `file_ids` + `priority` (0 skip, 1 normal, 6 high, 7 maximal), each
/// optional. Every local copy unless `?engine=` names one;
/// live and persisted at once. Answers what the engine now holds.
async fn post_torrent_download_order(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let req: DownloadOrderBody = match serde_json::from_str(&body) {
        Ok(r) => r,
        Err(e) => return bad_request(&format!("invalid body: {e}")),
    };
    if req.file_ids.is_some() != req.priority.is_some() {
        return bad_request("file_ids and priority go together");
    }
    if req.sequential.is_none() && req.first_last_piece.is_none() && req.file_ids.is_none() {
        return bad_request("need sequential, first_last_piece and/or file_ids + priority");
    }
    let prio = match req.priority {
        None => None,
        Some(p)
            if (0..=255).contains(&p)
                && typhon_engine::torrent::piece_picker::is_valid_file_priority(p as u8) =>
        {
            Some(p as u8)
        }
        Some(_) => {
            return bad_request("priority must be 0 (skip), 1 (normal), 6 (high) or 7 (maximal)")
        }
    };
    let hash = {
        let store = state.store.read().unwrap_or_else(|p| p.into_inner());
        store
            .resolve_hash(&info_hash)
            .unwrap_or_else(|| info_hash.to_lowercase())
    };
    let copies = torrent_copies(&state, &hash, &engine_param(&query, ""));
    if copies.is_empty() {
        return not_found();
    }
    if prio == Some(typhon_engine::torrent::piece_picker::PRIO_SKIP) && any_in_race(&state, &copies)
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": crate::engines::RACE_SKIPS_NO_FILE})),
        )
            .into_response();
    }
    let ids = req.file_ids.unwrap_or_default();
    let n = copies[0].1.meta.files.len();
    if let Some(bad) = ids.iter().find(|&&i| i >= n) {
        return bad_request(&format!("file {bad} does not exist (this torrent has {n})"));
    }
    let mut list = Vec::new();
    for (engine, t) in &copies {
        if let Some(e) = state.engines.get(engine) {
            let edit = |o: &mut typhon_engine::torrent::piece_picker::DownloadOrder| {
                if let Some(s) = req.sequential {
                    o.sequential = s;
                }
                if let Some(f) = req.first_last_piece {
                    o.first_last = f;
                }
                if let Some(p) = prio {
                    for &id in &ids {
                        o.set_file_priority(id, n, p);
                    }
                }
            };
            if let Err(msg) = e.manager.update_download_order(&t.info_hash, edit) {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": msg})),
                )
                    .into_response();
            }
        }
        list.push(download_order_json(engine, t));
    }
    Json(serde_json::json!({"info_hash": hash, "copies": list})).into_response()
}

// --- Seed only: serve what is held, never fetch the rest --------------------

fn seed_only_json(
    engine: &str,
    t: &typhon_engine::torrent::meta::TorrentState,
) -> serde_json::Value {
    serde_json::json!({
        "engine": engine,
        "seed_only": t.is_seed_only(),
        "complete": t.bytes_left() == 0,
    })
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SeedOnlyBody {
    seed_only: bool,
}

/// One torrent's seed-only flag, per local copy (`?engine=` for one).
async fn get_torrent_seed_only(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let hash = {
        let store = state.store.read().unwrap_or_else(|p| p.into_inner());
        store
            .resolve_hash(&info_hash)
            .unwrap_or_else(|| info_hash.to_lowercase())
    };
    let copies = torrent_copies(&state, &hash, &engine_param(&query, ""));
    if copies.is_empty() {
        return not_found();
    }
    let list: Vec<_> = copies.iter().map(|(e, t)| seed_only_json(e, t)).collect();
    Json(serde_json::json!({"info_hash": hash, "copies": list})).into_response()
}

/// Set or clear one torrent's seed-only flag, `{"seed_only": true|false}`:
/// the torrent keeps serving what it holds and never asks for a piece nor
/// writes its data. Allowed on a stopped torrent that never ran. Every local
/// copy unless `?engine=` names one; live and persisted at once, and not
/// acknowledged when the store refuses it (500).
async fn post_torrent_seed_only(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let req: SeedOnlyBody = match serde_json::from_str(&body) {
        Ok(r) => r,
        Err(e) => return bad_request(&format!("invalid body: {e}")),
    };
    let hash = {
        let store = state.store.read().unwrap_or_else(|p| p.into_inner());
        store
            .resolve_hash(&info_hash)
            .unwrap_or_else(|| info_hash.to_lowercase())
    };
    let copies = torrent_copies(&state, &hash, &engine_param(&query, ""));
    if copies.is_empty() {
        return not_found();
    }
    let mut list = Vec::new();
    for (engine, t) in &copies {
        if let Some(e) = state.engines.get(engine) {
            // Lifting the bar goes back through the path claim: a running
            // torrent must not start downloading over a shared file.
            let set = if req.seed_only {
                e.manager.set_seed_only(&t.info_hash, true).map(|_| ())
            } else {
                crate::pathclaim::clear_seed_only(&state, engine, t)
            };
            if let Err(msg) = set {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": msg})),
                )
                    .into_response();
            }
        }
        list.push(seed_only_json(engine, t));
    }
    Json(serde_json::json!({"info_hash": hash, "copies": list})).into_response()
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EngineRateLimitsBody {
    #[serde(default)]
    upload_kib: Option<i64>,
    #[serde(default)]
    download_kib: Option<i64>,
}

fn engine_rate_limits_json(state: &AppState, id: &str) -> Option<serde_json::Value> {
    let e = state.engines.get(id)?;
    let rates = e.manager.rates();
    let session = state
        .cfg()
        .local_engines()
        .into_iter()
        .find(|l| l.id == id)
        .map(|l| l.session);
    Some(serde_json::json!({
        "engine": id,
        // What the config says (bytes/s there), in KiB/s.
        "upload_kib": session.as_ref().map_or(0, |s| s.upload_rate_limit.max(0) / 1024),
        "download_kib": session.as_ref().map_or(0, |s| s.download_rate_limit.max(0) / 1024),
        // What the engine holds right now, bytes/s.
        "upload_limit": rates.engine.up.rate(),
        "download_limit": rates.engine.down.rate(),
        // The client-wide cap above every engine (qBit's global limit).
        "client_upload_limit": state.engines.client_rates().up.rate(),
        "client_download_limit": state.engines.client_rates().down.rate(),
    }))
}

/// One engine's rate caps.
async fn get_engine_rate_limits(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    match engine_rate_limits_json(&state, &id) {
        Some(v) => Json(v).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no such engine"})),
        )
            .into_response(),
    }
}

/// Set one engine's rate caps, KiB/s, 0 = unlimited. Unlike the dial limits
/// this IS a config write: the cap is a setting, and one that fell off at the
/// next restart would be a cap nobody can rely on. Written where the engine
/// reads it -- `[race]` / `[hoard]`, or the `session` of an `[[engine]]`
/// block -- and created if the file has no such key yet (every file from
/// before 4.4), then put on the running engine.
async fn post_engine_rate_limits(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let req: EngineRateLimitsBody = match serde_json::from_str(&body) {
        Ok(r) => r,
        Err(e) => return bad_request(&format!("invalid body: {e}")),
    };
    if req.upload_kib.is_none() && req.download_kib.is_none() {
        return bad_request("need upload_kib and/or download_kib (KiB/s, 0 = unlimited)");
    }
    if state.engines.get(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no such engine"})),
        )
            .into_response();
    }
    let mut kv: Vec<(String, String)> = Vec::new();
    if let Some(v) = req.upload_kib {
        kv.push((
            "upload_rate_limit".into(),
            typhon_engine::torrent::ratelimit::kib_to_bytes(v).to_string(),
        ));
    }
    if let Some(v) = req.download_kib {
        kv.push((
            "download_rate_limit".into(),
            typhon_engine::torrent::ratelimit::kib_to_bytes(v).to_string(),
        ));
    }
    let ok = edit_config(&state, |doc| {
        if id == "race" || id == "hoard" {
            return crate::tomledit::set_toml_table(doc, &id, &kv);
        }
        let mut out = doc.to_string();
        for (k, v) in &kv {
            out = crate::tomledit::set_agent_session_key(&out, &id, k, v)
                .ok_or_else(|| format!("no [[engine]] block for {id}"))?;
        }
        Ok(out)
    });
    if !ok {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "the config could not be written"})),
        )
            .into_response();
    }
    state.engines.apply_config(&state.cfg());
    match engine_rate_limits_json(&state, &id) {
        Some(v) => Json(v).into_response(),
        None => not_found(),
    }
}

// --- qBittorrent shim: speed limits -----------------------------------------
//
// qBit's units, from its WebUI API: bytes/s everywhere. Setting takes `limit`
// with 0 (or anything negative) for "no limit"; `torrents/uploadLimit` and the
// `transfer/*Limit` reads answer 0 for none, while `torrents/info` and
// `properties` say -1. "Global" is the client-wide level: one cap over every
// engine of this host, as qBittorrent has one session.

/// The shim's form, from the body and the query alike: cross-seed and some
/// scripts send the parameters in the URL even on a POST.
fn shim_form(query: &str, body: &str) -> Fields {
    let mut f: Fields = BTreeMap::new();
    for src in [body, query] {
        for pair in src.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                let v = percent_decode(v);
                if !v.is_empty() {
                    f.insert(percent_decode(k), v);
                }
            }
        }
    }
    f
}

fn shim_limit(form: &Fields) -> Option<u64> {
    let raw = form.get("limit")?;
    let n: f64 = raw.trim().parse().ok()?;
    Some(if n.is_finite() && n > 0.0 {
        n as u64
    } else {
        0
    })
}

/// The full hashes a shim call names, resolved; `all` is every torrent.
fn shim_resolved_hashes(state: &AppState, form: &Fields) -> Vec<String> {
    let wanted = qbit_hashes(state, form);
    let store = state.store.read().unwrap_or_else(|p| p.into_inner());
    wanted
        .iter()
        .filter_map(|p| store.resolve_hash(p))
        .collect()
}

/// Cap every local copy of each torrent, as the shim's other per-torrent
/// verbs do: a qBit client names a hash, never an engine.
/// What an add asked of a torrent once it exists: speed caps (bytes/s) and
/// download order. Shared by the `.torrent` add and a magnet's resolution.
pub(crate) fn apply_add_options(
    state: &AppState,
    hash: &str,
    up: Option<u64>,
    down: Option<u64>,
    sequential: bool,
    first_last: bool,
) {
    if up.is_some() || down.is_some() {
        // The add itself is done and answered; a cap the store could not keep
        // is logged, and the operator sets it again.
        if let Err(e) = shim_cap_torrents(state, &[hash.to_string()], up, down) {
            tracing::warn!(hash = %hash, "speed cap given at add not kept: {e}");
        }
    }
    if sequential || first_last {
        let _ = edit_download_order(state, &torrent_copies(state, hash, ""), |o| {
            o.sequential |= sequential;
            o.first_last |= first_last;
        });
    }
}

/// Every copy is tried; the error names the ones whose engine did not keep the cap.
fn shim_cap_torrents(
    state: &AppState,
    hashes: &[String],
    up: Option<u64>,
    down: Option<u64>,
) -> Result<(), String> {
    let mut failed = Vec::new();
    for hash in hashes {
        for (engine, t) in torrent_copies(state, hash, "") {
            if let Some(e) = state.engines.get(&engine) {
                if let Err(msg) = e.manager.set_torrent_rate_limits(&t.info_hash, up, down) {
                    tracing::error!(engine = %engine, "speed cap not applied: {msg}");
                    failed.push(format!("{engine}: {msg}"));
                }
            }
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("; "))
    }
}

// --- Share limits (see `sharelimits`) ---------------------------------------
//
// qBittorrent's units: a ratio, and MINUTES for both times. Per torrent -2
// follows the engine and -1 is no limit; the engine level is -1 = off.

fn torrent_share_limits_json(
    state: &AppState,
    hash: &str,
    copies: &[(
        String,
        std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
    )],
) -> serde_json::Value {
    let own = state
        .store
        .read()
        .map(|s| s.share_limits_of(hash))
        .unwrap_or_default();
    let list: Vec<_> = copies
        .iter()
        .map(|(e, _)| {
            crate::sharelimits::native_json(e, &own, &crate::sharelimits::engine_limits(state, e))
        })
        .collect();
    serde_json::json!({"info_hash": hash, "copies": list})
}

/// One torrent's share limits: its own (-2 = its engine's, -1 = none) and,
/// per local copy, the ones in force and the engine's action.
async fn get_torrent_share_limits(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let hash = {
        let store = state.store.read().unwrap_or_else(|p| p.into_inner());
        store
            .resolve_hash(&info_hash)
            .unwrap_or_else(|| info_hash.to_lowercase())
    };
    let copies = torrent_copies(&state, &hash, &engine_param(&query, ""));
    if copies.is_empty() {
        return not_found();
    }
    Json(torrent_share_limits_json(&state, &hash, &copies)).into_response()
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TorrentShareLimitsBody {
    #[serde(default)]
    ratio_limit: Option<f64>,
    #[serde(default)]
    seeding_time_limit: Option<i64>,
    #[serde(default)]
    inactive_seeding_time_limit: Option<i64>,
}

/// Set one torrent's own share limits: `{"ratio_limit": 2.0,
/// "seeding_time_limit": 1440, "inactive_seeding_time_limit": -2}`, each
/// optional (absent = unchanged), -2 = follow the engine, -1 = no limit,
/// times in minutes. The limits belong to the torrent, so every copy has
/// them. Answers what is now stored, read back.
async fn post_torrent_share_limits(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let req: TorrentShareLimitsBody = match serde_json::from_str(&body) {
        Ok(r) => r,
        Err(e) => return bad_request(&format!("invalid body: {e}")),
    };
    if req.ratio_limit.is_none()
        && req.seeding_time_limit.is_none()
        && req.inactive_seeding_time_limit.is_none()
    {
        return bad_request("need ratio_limit, seeding_time_limit and/or inactive_seeding_time_limit (-2 = the engine's, -1 = none)");
    }
    let hash = {
        let store = state.store.read().unwrap_or_else(|p| p.into_inner());
        store
            .resolve_hash(&info_hash)
            .unwrap_or_else(|| info_hash.to_lowercase())
    };
    let copies = torrent_copies(&state, &hash, "");
    if copies.is_empty() {
        return not_found();
    }
    if let Err(e) = crate::sharelimits::set_torrent_limits(
        &state,
        std::slice::from_ref(&hash),
        req.ratio_limit,
        req.seeding_time_limit,
        req.inactive_seeding_time_limit,
    ) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e})),
        )
            .into_response();
    }
    Json(torrent_share_limits_json(&state, &hash, &copies)).into_response()
}

/// One engine's share limits (-1 = off) and the action taken at a limit.
async fn get_engine_share_limits(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    if state.engines.get(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no such engine"})),
        )
            .into_response();
    }
    Json(crate::sharelimits::engine_json(
        &id,
        &crate::sharelimits::engine_limits(&state, &id),
    ))
    .into_response()
}

/// Set one engine's share limits: `max_ratio`, `max_seeding_time`,
/// `max_inactive_seeding_time` (minutes, -1 = off) and `share_limit_action`
/// (`stop` | `remove` | `remove_with_files`), each optional. A config write,
/// read by the worker on its next pass.
async fn post_engine_share_limits(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let change: crate::sharelimits::EngineChange = match serde_json::from_str(&body) {
        Ok(r) => r,
        Err(e) => return bad_request(&format!("invalid body: {e}")),
    };
    if change.is_empty() {
        return bad_request(
            "need max_ratio, max_seeding_time, max_inactive_seeding_time and/or share_limit_action",
        );
    }
    if state.engines.get(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no such engine"})),
        )
            .into_response();
    }
    if let Err(e) = change.pairs() {
        return bad_request(&e);
    }
    if let Err(e) = crate::sharelimits::write_engine_limits(&state, &id, &change) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e})),
        )
            .into_response();
    }
    Json(crate::sharelimits::engine_json(
        &id,
        &crate::sharelimits::engine_limits(&state, &id),
    ))
    .into_response()
}

/// Outbound dial pacing for one engine, applied live and kept.
///
/// The limiter takes the new ceilings at once, and they are written to the
/// engine's `max_dials_per_sec` / `max_connections`, so a restart keeps them.
/// 4.3 answered OK and wrote nothing (and read no `max_dials_per_sec` from
/// the file at all), so every change was lost at the next start.
///
/// ⚠⚠ This answered 500 "dial limits unsupported on this engine client" until
/// now, and the comment explaining why said the typhon client did not implement
/// it. That was true of the 3.x RPC client and FALSE of this build: the engine
/// has carried `limiter().set_max_dials_per_sec()` all along, and
/// `rpc/dispatch.rs::set_dial_limits` was already calling it. The V4 port simply
/// never re-wired the HTTP route to the in-process engine -- the subsystem was
/// not missing, the last inch of wiring was. cf `project_hydra_v4_full_rust`.
async fn set_dial_limits(state: &AppState, engine: &str, body: &str) -> Response {
    let Ok(req) = serde_json::from_str::<DialLimits>(body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid body"})),
        )
            .into_response();
    };
    if req.max_dials_per_sec.is_none() && req.max_connections.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":
                "need at least one of max_dials_per_sec or max_connections"})),
        )
            .into_response();
    }
    // 0 means unlimited here, so only a negative value is refused.
    if req.max_dials_per_sec.is_some_and(|v| v < 0.0) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":
                "max_dials_per_sec cannot be negative (0 = unlimited)"})),
        )
            .into_response();
    }
    if req.max_connections.is_some_and(|v| v < 0) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":
                "max_connections cannot be negative (0 = unlimited)"})),
        )
            .into_response();
    }
    let Some(eng) = state.engines.get(engine) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "agent unavailable"})),
        )
            .into_response();
    };

    // Apply to the live limiter, then read BACK from it. Echoing the request
    // would report what was asked for; reading the limiter reports what the
    // engine now holds, which is the only number worth answering with.
    let limiter = eng.manager.limiter();
    if let Some(r) = req.max_dials_per_sec {
        limiter.set_max_dials_per_sec(r);
    }
    if let Some(c) = req.max_connections {
        limiter.set_max_connections(c as usize);
    }
    let mut kv = Vec::new();
    if let Some(r) = req.max_dials_per_sec {
        // `{:?}` keeps the decimal point: TOML reads `5` as an integer.
        kv.push(("max_dials_per_sec".to_string(), format!("{r:?}")));
    }
    if let Some(c) = req.max_connections {
        kv.push(("max_connections".to_string(), c.to_string()));
    }
    let persisted = write_engine_session(state, engine, &kv);
    if let Err(e) = &persisted {
        tracing::warn!(engine, error = %e, "dial limits applied but not saved");
    }
    Json(serde_json::json!({
        "ok": true,
        "engine": engine,
        "max_dials_per_sec": limiter.max_dials_per_sec(),
        "max_connections": limiter.max_connections(),
        // False only when the file could not be written: the ceilings are
        // live, and a restart would return to the old ones.
        "persisted": persisted.is_ok(),
    }))
    .into_response()
}

async fn hoard_dial_limits(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;
    set_dial_limits(&state, "hoard", &body).await
}

async fn race_dial_limits(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;
    set_dial_limits(&state, "race", &body).await
}

// ---------------------------------------------------------------------------
// Engine maintenance
// ---------------------------------------------------------------------------
//
// Each of these was classified by asking the reference first -- the 30-second
// test that would have saved three rounds on listen-port, download-slots and
// dial-limits. What they answer here is what they answer in production: the
// bench runs the same two hydra-engine processes.

// `POST /api/hoard/verify-downloading` and `POST /api/hoard/restart-stuck` were
// here until 4.4. Both answered a count of 0 without touching a torrent, a
// shape that reads like a result; no screen called them. Removed (404): a
// recheck is `POST /api/selection/recheck`, a restart is stop then start
// through `/api/selection/*`.

/// Run the race drain now instead of waiting for its interval.
///
/// WARNING Until 2026-09-13 this route answered `no_drain_needed` without
/// looking at a disk: the button had never drained anything and said so in a
/// way that read like a result. Same shape as the Verify and reannounce stubs.
///
/// Scoped to one volume through `?volume=`, because that is the whole point of
/// the panel: pressing the button on the full SSD must not touch the other one.
/// Without the parameter it passes over every volume that is over its mark,
/// except those whose drain is turned off. A volume whose saved settings
/// cannot be read is not drained, named or not.
async fn drain_now(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let want = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("volume="))
        .map(percent_decode)
        .unwrap_or_default();
    let cfg = state.cfg();
    // Off the async runtime: this deletes files and queues copies, and a race
    // panel is not worth stalling every other request for.
    let st = state.clone();
    let out = tokio::task::spawn_blocking(move || {
        let mut total = crate::workers::DrainOutcome::default();
        let mut touched: Vec<String> = Vec::new();
        let mut unread: Vec<String> = Vec::new();
        for engine in st.engines.engines().iter() {
            if engine.role != "race" {
                continue;
            }
            for volume in crate::volumes::discover(&st, &engine.manager, &cfg.race_drain) {
                if !want.is_empty() && volume.id != want {
                    continue;
                }
                if volume.unread.is_some() {
                    unread.push(volume.id.clone());
                    continue;
                }
                if want.is_empty()
                    && (!volume.policy.enabled || volume.alloc_pct() < volume.policy.high as f64)
                {
                    continue;
                }
                let o = crate::workers::drain_once(&st, &engine.manager, &volume, &cfg, &engine.id);
                total.deleted += o.deleted;
                total.graduated += o.graduated;
                total.stuck += o.stuck;
                total.unfinished += o.unfinished;
                total.freed_bytes += o.freed_bytes;
                touched.push(volume.id.clone());
            }
        }
        (total, touched, unread)
    })
    .await;
    let Ok((total, touched, unread)) = out else {
        return bad_request("drain panicked");
    };
    if touched.is_empty() && !unread.is_empty() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": format!("the drain settings saved for {} cannot be read: nothing was drained", unread.join(", ")),
            })),
        )
            .into_response();
    }
    if touched.is_empty() {
        return Json(serde_json::json!({"status": "no_volume", "volumes": touched}))
            .into_response();
    }
    let did = total.deleted + total.graduated;
    Json(serde_json::json!({
        "status": if did > 0 { "ok" } else { "no_drain_needed" },
        "volumes": touched,
        "deleted": total.deleted,
        "graduated": total.graduated,
        "stuck": total.stuck,
        "unfinished": total.unfinished,
        "freed_bytes": total.freed_bytes,
    }))
    .into_response()
}

/// Verify one torrent. Scoped to hoard, like the other per-torrent routes.
///
/// WARNING Until 2026-09-12 this route resolved the hash and answered `ok`
/// without hash-checking anything: the Verify button in the UI had never
/// checked a torrent, and said it had. Same shape as the reannounce stub
/// below, and the same reason it went unnoticed -- nothing contradicts a
/// success that was never going to be measured. `TorrentManager::recheck`
/// already existed and already does the right thing; it was simply never
/// called from here.
///
/// A paused torrent is rechecked and STAYS paused: `run_recheck` stores
/// Stopped rather than Downloading when `is_paused` is set, so the operator
/// learns what is missing without putting the torrent on the network. That is
/// the whole point of verifying before starting.
async fn hoard_verify_one(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let Some((engine_id, torrent)) = find_selected(&state, &query, &info_hash) else {
        return not_found();
    };
    let Some(_engine) = state.engines.get(&engine_id) else {
        return not_found();
    };
    // The engine owns the hash, so take the typed one off the torrent instead
    // of re-parsing the prefix the caller typed. Guarded: a recheck fetches
    // what fails, and a file another torrent names with other bytes must be
    // proven before anything is fetched into it.
    match crate::pathclaim::guarded_recheck(&state, &engine_id, &torrent) {
        // Answer what happened, not that the request was well-formed: the
        // check runs in the background, and "checking" is what the caller
        // needs to know to start polling progress.
        Ok(()) => Json(serde_json::json!({
            "status": "ok",
            "checking": true,
            "paused": torrent.is_paused.load(std::sync::atomic::Ordering::Relaxed),
        }))
        .into_response(),
        // recheck refuses a torrent it cannot check. A refusal is a 409,
        // never a silent ok.
        Err(e) => (StatusCode::CONFLICT, Json(serde_json::json!({"error": e}))).into_response(),
    }
}

/// Announce to the trackers now.
///
/// ⚠ The announce itself is not implemented in this build: there is no
/// announcer yet. The refusal path is, and it is the one the bench exercises --
/// a torrent that is not here answers exactly as 3.x does. The success path
/// lands with the network slice.
async fn reannounce_one(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    // Until 4.17.2 this route found the torrent and answered ok without
    // announcing anything: there was no way to ask for an announce at all, so
    // the button in the Trackers tab had never done a thing. The scheduler owns
    // the queue, so asking is sending it a message.
    let Some((engine_id, torrent)) = find_selected(&state, &query, &info_hash) else {
        return not_found();
    };
    let Some(engine) = state.engines.get(&engine_id) else {
        return not_found();
    };
    let Some(bump) = engine.bump.get() else {
        // Loaded but not on the network: no announce loop to jump.
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "engine is not announcing"})),
        )
            .into_response();
    };
    // try_send, never send: this runs on a request, and a scheduler too busy to
    // read is a reason to refuse the click, not to hold the connection open.
    //
    // ⭐ The reply channel is the whole point of this shape. Answering ok the
    // moment the message entered the queue is what let a bulk reannounce of 540
    // torrents report success and do nothing on 2026-09-12: the scheduler
    // refuses a bump inside its sixty-second cooldown, and the refusal was
    // dropped on the floor. What the caller is told now is what happened.
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    if bump
        .try_send(crate::announce::scheduler::BumpReq {
            info_hash: torrent.info_hash,
            reply: Some(reply_tx),
            // A person pressed it: past `min interval`, like qBittorrent.
            forced: true,
        })
        .is_err()
    {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "announce queue is busy, try again"})),
        )
            .into_response();
    }
    // Bounded wait: a scheduler in the middle of reconciling 300k torrents may
    // take a moment, and "queued" is the honest answer if it does. The bump is
    // not lost -- we simply cannot say yet what became of it, and saying "ok"
    // is exactly the lie this change removes.
    match tokio::time::timeout(std::time::Duration::from_secs(5), reply_rx).await {
        Ok(Ok(crate::announce::scheduler::BumpOutcome::Bumped)) => Json(serde_json::json!({
            "status": "ok",
            "engine": engine_id,
            "bumped": true,
        }))
        .into_response(),
        // Not a failure: the announce being asked for is the one already in
        // progress. The caller gets what it wanted, just not because of it.
        Ok(Ok(crate::announce::scheduler::BumpOutcome::InFlight)) => Json(serde_json::json!({
            "status": "in_flight",
            "engine": engine_id,
            "bumped": false,
        }))
        .into_response(),
        Ok(Ok(crate::announce::scheduler::BumpOutcome::Cooldown { retry_in })) => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({
                "status": "cooldown",
                "engine": engine_id,
                "bumped": false,
                "retry_after_secs": retry_in.as_secs() + 1,
            })),
        )
            .into_response(),
        // The scheduler dropped its end: there is no announce loop left to jump.
        Ok(Err(_)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "engine is not announcing"})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "status": "queued",
                "engine": engine_id,
                "bumped": false,
            })),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
struct PathsBody {
    #[serde(default)]
    paths: Vec<String>,
}

/// Does each path exist, and is it a directory?
///
/// Only under the folders this node may name (`pathroots`), where an import
/// could use it: any other path is answered like one that does not exist.
///
/// Used by the import wizard before it offers to move anything: a path that
/// does not exist is the difference between an import and a pile of errors.
async fn import_check_paths(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let req: PathsBody = serde_json::from_str(&body).unwrap_or(PathsBody { paths: vec![] });
    // It reads the disk, which a dead network mount can hold up: off the async
    // workers, in one of the places of the folder listings.
    let Some(slot) = crate::fslist::slot(&state).await else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": crate::fslist::BUSY})),
        )
            .into_response();
    };
    let st = state.clone();
    let checked = crate::fslist::holding(slot, move || {
        req.paths
            .iter()
            .map(|p| {
                let meta = crate::pathroots::within_roots(&st, p)
                    .ok()
                    .and_then(|real| std::fs::metadata(real).ok());
                serde_json::json!({
                    "path": p,
                    "exists": meta.is_some(),
                    "is_dir": meta.is_some_and(|m| m.is_dir()),
                })
            })
            .collect::<Vec<serde_json::Value>>()
    })
    .await;
    match checked {
        Ok(results) => Json(serde_json::json!({"results": results})).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

/// Measure the tunnel. Refuses when no server is configured rather than
/// picking one: an unconfigured speedtest that silently used a default would
/// send traffic somewhere the operator never chose.
async fn vpn_speedtest_run(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    // Runs while the request waits (2 x duration_secs): the screen prints
    // the result it gets back. Disabled counts as unconfigured.
    match crate::speedtest::run(&state).await {
        Ok(m) => Json(m).into_response(),
        Err(e) if e.contains("not configured") || e.contains("SOCKS5") => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e})),
        )
            .into_response(),
        Err(e) if e.contains("already running") => {
            (StatusCode::CONFLICT, Json(serde_json::json!({"error": e}))).into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({"error": e})),
        )
            .into_response(),
    }
}

// Apply one client identity to several trackers at once.

// The validation-only block that stood here is gone: its last two routes, the
// managed WireGuard uploads, have their success path (`post_wireguard_*`).
// The agent routes and move-remote answer 410 (`agents_gone`,
// `move_remote_gone`): their success path exists under /api/engines,
// /api/nodes and /api/selection.

/// Per-tracker announce state, in the shape the detail panel expects.
///
/// One entry per URL, NOT per tier: reporting only the first URL of a tier hid
/// every fallback a torrent had, and a caller doing read-modify-write on this
/// list would have written the hidden ones out of existence.
///
/// The announce fields (last_error, last_announce, next_announce) are written
/// by the announce runner onto the torrent as of 4.4.5. Before that nothing
/// wrote them and this panel reported "never" on a node announcing normally.
///
/// ⭐ Three states, not two. `last_error.is_empty()` used to mean "Success",
/// which made a torrent nobody had announced yet -- every torrent, for the
/// first hour of a 300k boot -- report a healthy tracker it had never spoken
/// to. "No error" and "it went well" are not the same claim, and the panel had
/// no way to tell them apart because this function did not send one.
///
/// `admission` is the engine's own scheduler progress, used only to say how
/// long a torrent still waiting its turn might wait. It is an upper bound for
/// the queue as a whole -- see `Admission::drain_seconds` -- so it is reported
/// as a separate field the UI can hedge, never as `next_announce`.
fn tracker_rows(
    torrent: &std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
    admission: &crate::announce::scheduler::Admission,
) -> Vec<serde_json::Value> {
    use std::sync::atomic::Ordering;

    let last_error = torrent
        .last_announce_error
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let seeders = torrent.scrape_seeders.load(Ordering::Relaxed) as i64;
    let leechers = torrent.scrape_leechers.load(Ordering::Relaxed) as i64;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let last_at = torrent.last_announce_at.load(Ordering::Relaxed);
    let next_at = torrent.next_announce_at.load(Ordering::Relaxed);
    // -1 is "never / not known", which the UI draws as a dash. 0 is a real
    // answer meaning "due now" and has to stay distinguishable from it.
    let last_announce = if last_at > 0 {
        (now - last_at).max(0)
    } else {
        -1
    };
    let next_announce = if next_at > 0 {
        (next_at - now).max(0)
    } else {
        -1
    };

    // An announce that has never happened cannot have succeeded and cannot
    // have failed. A tracker that answered with an error keeps saying so even
    // once the attempt is old, which is why the error is checked first.
    let status = if !last_error.is_empty() {
        "error"
    } else if last_at > 0 {
        "ok"
    } else {
        "never"
    };
    let ok = status == "ok";

    // Only for a torrent with no announce and no deadline: it is waiting for
    // the scheduler to reach it. Anything else already has a real answer, and
    // an estimate next to a fact reads as though the fact were an estimate.
    let eta = if status == "never" && next_at == 0 {
        admission.drain_seconds()
    } else {
        -1
    };

    let mut rows = Vec::new();
    for (tier, urls) in torrent.live_trackers.read().iter().enumerate() {
        for url in urls {
            rows.push(serde_json::json!({
                "url": url,
                "tier": tier,
                "verified": ok,
                "endpoints": [{
                    // "" rather than "Success" when nothing has happened:
                    // an older client reading last_error sees "no error",
                    // which is true, instead of a success that never was.
                    "last_error": if ok { "Success".to_string() } else { last_error.clone() },
                    "message": if ok { String::new() } else { last_error.clone() },
                    "status": status,
                    "last_announce": last_announce,
                    "next_announce": next_announce,
                    "next_announce_eta_max": eta,
                    "scrape_complete": seeders,
                    "scrape_incomplete": leechers,
                }],
            }));
        }
    }
    rows
}

/// One torrent in detail, native shape.
///
/// Richer than the list row: it adds what the panel needs and the table does
/// not -- piece geometry, per-tracker state, the peer list. Note that
/// `total_upload` is read correctly here, unlike the qBittorrent shim, which
/// reads the "-ed" spelling and reports zero. Same data, two readers, one bug.
async fn get_race_torrent(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let hash = info_hash.to_lowercase();
    let Some((engine_id, torrent)) = find_selected(&state, &query, &hash) else {
        return not_found();
    };
    // By ROLE, not by id. `race` is a behaviour, and a node may run several
    // engines that have it -- one per tunnel. Comparing the id refused the
    // detail panel of every copy held by any of them, which is the same
    // mistake `connect` made when it handed those engines hoard's network.
    let is_race = state
        .engines
        .engines()
        .iter()
        .any(|e| e.id == engine_id && e.role == "race");
    if !is_race {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "torrent not in race"})),
        )
            .into_response();
    }

    Json(detail_payload(
        &state,
        &engine_id,
        &hash,
        &torrent,
        &admission_of(&state, &engine_id),
    ))
    .into_response()
}

/// This engine's scheduler progress, by its real id.
///
/// By ID and not by role: a node runs one engine per tunnel and they admit at
/// their own pace, so the wrong handle would answer with another engine's
/// backlog. An engine that is offline, or one that has gone since the lookup,
/// has admitted nothing, and a default `Admission` says exactly that.
fn admission_of(
    state: &AppState,
    engine_id: &str,
) -> std::sync::Arc<crate::announce::scheduler::Admission> {
    state
        .engines
        .engines()
        .iter()
        .find(|e| e.id == engine_id)
        .map(|e| e.admission.clone())
        .unwrap_or_default()
}

/// The detail panel's view of one torrent, for either engine.
///
/// Shared so the two engines cannot drift: the hoard route used to answer a
/// bare `{"status":"ok"}`, which rendered an empty panel for the 300k torrents
/// that live there while race showed a full one.
fn detail_payload(
    state: &AppState,
    engine_id: &str,
    hash: &str,
    torrent: &std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
    admission: &crate::announce::scheduler::Admission,
) -> serde_json::Value {
    let raw = typhon_engine::rpc::dispatch::torrent_to_json(torrent);
    // This torrent's row only. The whole session used to be read into a map
    // to keep one entry of it, which on a big library held the store for
    // seconds -- and let any unreadable neighbour blank this panel's category
    // and save path.
    let facts = {
        let store = state.store.read().unwrap();
        store
            .facts_for_hashes(&[hash.to_string()], engine_id)
            .unwrap_or_default()
    };
    let empty = crate::row::StoreFacts::default();
    let row = crate::row::build(&raw, facts.get(hash).unwrap_or(&empty), "");

    let i = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_i64()).unwrap_or(0);
    let total_download = i(&row, "total_download");
    let total_upload = i(&row, "total_upload");
    // The row's ratio, not a second computation of it: this panel used to
    // divide by the download on its own, and the UI papered over it.
    let ratio = row.get("ratio").and_then(|v| v.as_f64()).unwrap_or(0.0);

    let (pieces_have, pieces_total) = typhon_engine::rpc::dispatch::pieces_held(torrent);
    // The same averages as the qBittorrent properties: lifetime upload over the
    // time since added, download over the time until completion. They were a
    // constant 0 here, a leftover of 3.x.
    let added = i(&row, "added_time");
    let now = now_secs();
    let dl_end = crate::row::download_end(added, i(&row, "completed_time"), now);

    serde_json::json!({
        // 0, not the engine's real figure: 3.x fills this from its IPC status,
        // which does not carry active_time, so it publishes zero. Sending the
        // true value would be an improvement AND a difference -- one to make on
        // purpose later, not here.
        "active_time": 0,
        "added_time": added,
        "avg_download_rate": crate::row::average_rate(total_download, added, dl_end),
        "avg_upload_rate": crate::row::average_rate(total_upload, added, now),
        "category": row.get("category").cloned().unwrap_or_else(|| "".into()),
        "completed_time": i(&row, "completed_time"),
        "connections_limit": 0,
        "download_rate": i(&row, "download_rate"),
        "engine_save_path": row.get("engine_save_path").cloned().unwrap_or_else(|| "".into()),
        "info_hash": hash,
        // The folder it was asked for, when another torrent's files there had
        // it placed beside them instead: a file put back by hand goes in
        // `save_path`, not here. null when it sits where it was put.
        "isolated_from": crate::pathclaim::isolated_from(
            &torrent.save_path.read(),
            &torrent.meta.name,
            hash,
        )
        .map(|p| serde_json::Value::String(p.to_string_lossy().into_owned()))
        .unwrap_or(serde_json::Value::Null),
        "list_peers": i(&raw, "list_peers"),
        "list_seeds": i(&raw, "list_seeds"),
        "multi_file": row.get("multi_file").cloned().unwrap_or(serde_json::Value::Bool(false)),
        "name": row.get("name").cloned().unwrap_or_else(|| "".into()),
        "num_peers": i(&row, "num_peers"),
        "num_pieces": i(&raw, "num_pieces"),
        "num_seeds": i(&row, "num_seeds"),
        // Empty rather than absent: the panel iterates it, and null would make
        // it render nothing at all instead of "no peers".
        "peers": typhon_engine::rpc::dispatch::peers_json(torrent),
        "piece_length": torrent.meta.piece_length,
        // null, not []: "not computed" and "computed, all zero" are different
        // things to the availability bar.
        "pieces_avail": serde_json::Value::Null,
        // The pieces the engine counts as held (the picker's count, or all of
        // them for a seeder), out of `pieces_total`. A scan of the picker: this
        // is the panel of one torrent, the list does not carry it.
        "pieces_have": pieces_have,
        "pieces_total": pieces_total,
        "progress": row.get("progress").cloned().unwrap_or(serde_json::json!(0)),
        // How far a running recheck has got; null when none is.
        "checking_progress": row.get("checking_progress").cloned().unwrap_or(serde_json::Value::Null),
        // A check still waiting for its turn on the disk.
        "check_queued": row.get("check_queued").cloned().unwrap_or(serde_json::Value::Bool(false)),
        "ratio": crate::row::num_json(ratio),
        "ratio_efficiency": 0,
        "save_path": row.get("save_path").cloned().unwrap_or_else(|| "".into()),
        "seeding_time": i(&row, "seeding_time"),
        "state": row.get("state").cloned().unwrap_or_else(|| "".into()),
        "swarm_leechers": i(&row, "swarm_leechers"),
        "swarm_seeds": i(&row, "swarm_seeds"),
        // The DHT's estimate of the swarm (BEP 33), for display only: its own
        // fields, never folded into the tracker figures above. null when the
        // engine has no fresh estimate (no DHT, a private torrent, none yet).
        "dht_swarm_seeds": row.get("dht_swarm_seeds").cloned().unwrap_or(serde_json::Value::Null),
        "dht_swarm_leechers": row.get("dht_swarm_leechers").cloned().unwrap_or(serde_json::Value::Null),
        // The estimate is a floor ("at least") when a filter is full.
        "dht_swarm_saturated": row.get("dht_swarm_saturated").cloned().unwrap_or(serde_json::Value::Bool(false)),
        // A tracker has answered with a count: swarm_seeds / swarm_leechers
        // above are then a measure, 0 included, and not "nobody asked".
        "swarm_counted": torrent.scrape_known.load(std::sync::atomic::Ordering::Relaxed),
        "torrent_error": row.get("torrent_error").cloned().unwrap_or(serde_json::Value::Bool(false)),
        // The panel prints it under the error badge; without it every error
        // read "unknown error", the path that would fix it included.
        "torrent_error_msg": row.get("torrent_error_msg").cloned().unwrap_or_else(|| "".into()),
        "total_done": i(&raw, "total_done"),
        "total_download": total_download,
        "total_size": i(&row, "total_size"),
        "total_upload": total_upload,
        "tracker_error": row.get("tracker_error").cloned().unwrap_or(serde_json::Value::Bool(false)),
        "tracker_host": row.get("tracker_host").cloned().unwrap_or_else(|| "".into()),
        "trackers": tracker_rows(torrent, admission),
        "upload_rate": i(&row, "upload_rate"),
        "uploads_limit": 0,
        // Rate caps, bytes/s, 0 = none: this torrent's own, and the engine's
        // above it -- the panel shows which one actually binds.
        "upload_limit": torrent.rate_limits().0,
        "download_limit": torrent.rate_limits().1,
        "engine_upload_limit": torrent.engine_rates().engine.up.rate(),
        "engine_download_limit": torrent.engine_rates().engine.down.rate(),
        // Download order (file priorities are on the files route).
        "sequential": torrent.download_order_flags().0,
        "first_last_piece": torrent.download_order_flags().1,
        // Barred from downloading: serves what it holds, asks for nothing.
        "seed_only": torrent.is_seed_only(),
        // Share limits: its own, the ones in force, and the engine's action.
        "share_limits": crate::sharelimits::native_json(
            engine_id,
            &state.store.read().map(|s| s.share_limits_of(hash)).unwrap_or_default(),
            &crate::sharelimits::engine_limits(state, engine_id),
        ),
        // When each tag was set, epoch seconds. A tag older than the dates
        // reads as the instant they began to be kept.
        "tag_since": state
            .store
            .read()
            .ok()
            .and_then(|s| s.tag_since(hash).ok())
            .unwrap_or_default(),
    })
}

/// One hoard torrent in detail. Scoped to hoard: a race torrent is not found
/// here, and answering with it would let a hoard-only action reach a race one.
async fn get_hoard_torrent(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;
    // The store resolves a prefix to a full hash and proves the torrent is
    // hoard's; the engine then supplies the live half of the panel.
    let hash = match resolve_in_hoard(
        &state,
        &engine_param(&query, "hoard"),
        &info_hash,
        "torrent not found",
    ) {
        Ok(hash) => hash,
        Err(response) => return response,
    };
    let Some((engine_id, torrent)) = find_selected(&state, &query, &hash) else {
        return not_found();
    };
    // By ROLE, as on the race side: a node may run several hoard engines, one
    // per tunnel, and only one of them is called "hoard".
    let is_hoard = state
        .engines
        .engines()
        .iter()
        .any(|e| e.id == engine_id && e.role == "hoard");
    if !is_hoard {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "torrent not in hoard"})),
        )
            .into_response();
    }
    Json(detail_payload(
        &state,
        &engine_id,
        &hash,
        &torrent,
        &admission_of(&state, &engine_id),
    ))
    .into_response()
}

/// Add a torrent, native API: a `torrent_path` already on this node's disk, a
/// `torrent_url` to fetch, or a `magnet_uri`.
///
/// Options, all optional:
/// - `engine` (an engine id) or `mode` (`race` / `hoard`): where it goes.
///   Without either, the category decides.
/// - `stopped`: add it without starting.
/// - `seed_mode` (or `skip_recheck`): trust the data already on disk.
/// - `create_subfolder`: a single-file torrent gets a folder of its own,
///   named after the torrent. Defaults to `[daemon] create_torrent_folder`.
///
/// 4.3 read none of `mode`, `skip_recheck` and `create_subfolder` -- the Add
/// tab sent them and they changed nothing -- had no URL form, and answered
/// every refusal with a 500 whose message started with "race: " whichever
/// engine refused. A refusal is now 400 (bad request), 404 (no such file),
/// 409 (already added) or 500 (the engine failed), and names what refused.
/// A magnet is answered 202: it is resolved in the background (`magnets`).
pub(crate) async fn post_torrent_add(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let refuse = |code: StatusCode, message: String| {
        (
            code,
            Json(serde_json::json!({
                "error": message,
                "targets": [{"agent": "local", "error": message}],
            })),
        )
            .into_response()
    };
    // 500 is for what failed on this side: the store. Everything else the add
    // path refuses is a decision about this request -- the race disk is full,
    // `path_collision = refuse`, a v2-only magnet -- and 4.4 answered those
    // 500 too, so a client retried what would never succeed and an operator
    // went looking for a crash.
    let refusal_code = |e: &str| {
        if e.starts_with("store:") {
            StatusCode::INTERNAL_SERVER_ERROR
        } else if e.contains("did not parse")
            || e.contains("no save path")
            || e.contains("not a magnet")
            || e.contains("no engine")
            || e.contains("info hash")
        {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::CONFLICT
        }
    };

    let Ok(payload) = serde_json::from_str::<serde_json::Value>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "the body is not JSON".into());
    };
    let s = |k: &str| {
        payload
            .get(k)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let flag = |k: &str| payload.get(k).and_then(|v| v.as_bool());
    let paused = flag("stopped").or_else(|| flag("paused")).unwrap_or(false);
    let seed_mode = flag("seed_mode")
        .or_else(|| flag("skip_recheck"))
        .unwrap_or(false);
    let seed_only = flag("seed_only").unwrap_or(false);
    let choice = match crate::skipfiles::read_priorities(payload.get("file_priorities")) {
        Ok(priorities) => crate::skipfiles::Choice {
            priorities,
            rules: Vec::new(),
        },
        Err(e) => return refuse(StatusCode::BAD_REQUEST, e),
    };
    let subfolder =
        flag("create_subfolder").unwrap_or_else(|| state.cfg().daemon.create_torrent_folder);

    // `engine` names an engine; `mode` names a role and takes the engine that
    // carries it (the one named after the role first).
    let engine = match add_target_engine(&state, &s("engine"), &s("mode")) {
        Ok(e) => e,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, e),
    };

    let torrent_path = s("torrent_path");
    let torrent_url = s("torrent_url");
    let magnet_uri = s("magnet_uri");
    let given = [
        !torrent_path.is_empty(),
        !torrent_url.is_empty(),
        !magnet_uri.is_empty(),
    ]
    .iter()
    .filter(|g| **g)
    .count();
    if given != 1 {
        return refuse(
            StatusCode::BAD_REQUEST,
            "give exactly one of torrent_path, torrent_url or magnet_uri".into(),
        );
    }

    // The category's spread, for an add that names no engine: the engine it
    // picked, or a node's. Decided here, once, so the answer can say where the
    // torrent went.
    let spread = engine.is_empty() && !s("category").is_empty();
    let mut engine = engine;

    if !magnet_uri.is_empty() {
        if spread {
            let magnet_hash = crate::magnets::parse(&magnet_uri).ok().map(|m| m.info_hash);
            match crate::spread::resolve(&state, &s("category"), 0, magnet_hash.as_ref()).await {
                Ok(crate::spread::Chosen::Local(Some(e))) => engine = e,
                Ok(crate::spread::Chosen::Local(None)) => {}
                Ok(crate::spread::Chosen::Remote {
                    node,
                    engine: remote,
                }) => {
                    if !choice.priorities.is_empty() {
                        return refuse(StatusCode::CONFLICT, CHOICE_IS_LOCAL.into());
                    }
                    let opts = crate::nodes::RemoteAdd {
                        category: &s("category"),
                        engine: &remote,
                        paused,
                        seed_mode,
                        seed_only: born_seed_only(&state, &s("category"), seed_only),
                        tags: &s("tags"),
                        save_path: &s("save_path"),
                    };
                    return match crate::nodes::add_magnet(
                        &node.url,
                        &node.api_key,
                        &magnet_uri,
                        &opts,
                    )
                    .await
                    {
                        crate::nodes::RemoteOutcome::Added(v) => (
                            StatusCode::ACCEPTED,
                            Json(serde_json::json!({
                                "info_hash": v.get("info_hash").cloned().unwrap_or_default(),
                                "status": "resolving",
                                "engine": remote,
                                "node": node.name,
                            })),
                        )
                            .into_response(),
                        crate::nodes::RemoteOutcome::Present(e) => {
                            refuse(StatusCode::CONFLICT, format!("node {}: {e}", node.name))
                        }
                        crate::nodes::RemoteOutcome::Refused(e) => {
                            refuse(StatusCode::BAD_GATEWAY, format!("node {}: {e}", node.name))
                        }
                    };
                }
                Err(e) => return refuse(refusal_code(&e), e),
            }
        }
        if let Some(why) = category_path_refusal(&state, &s("save_path"), None).await {
            return refuse(StatusCode::FORBIDDEN, why);
        }
        let st = state.clone();
        let (cat, sp, tags) = (s("category"), s("save_path"), s("tags"));
        let res = tokio::task::spawn_blocking(move || {
            crate::magnets::request_with_options(
                &st,
                &magnet_uri,
                &cat,
                &sp,
                &tags,
                paused,
                seed_mode,
                &engine,
                &crate::magnets::AddOptions {
                    seed_only,
                    file_priorities: choice.priorities,
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        // 202: accepted, not added. The torrent appears once its metadata
        // is in; until then it is listed under /api/magnets.
        return match res {
            Ok(hash) => (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({"info_hash": hash, "status": "resolving"})),
            )
                .into_response(),
            Err(e) => refuse(refusal_code(&e), e),
        };
    }

    let bytes = if !torrent_url.is_empty() {
        match crate::mcp::fetch_torrent(&torrent_url).await {
            Ok(b) => b,
            // A tracker's .torrent URL carries the passkey: not echoed back.
            Err(e) => {
                return refuse(
                    StatusCode::BAD_REQUEST,
                    e.replace(torrent_url.as_str(), "<url>"),
                )
            }
        }
    } else {
        // Only from under a download root, a regular file, size-capped, off
        // the async runtime; one refusal for every reason (missing, outside,
        // not a file), so the answer is no way to ask what the disk holds.
        let (st, path) = (state.clone(), torrent_path.clone());
        let read = tokio::task::spawn_blocking(move || {
            crate::pathroots::read_torrent_under_roots(&st, &path, crate::mcp::MAX_TORRENT_BYTES)
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        match read {
            Ok(b) => b,
            Err(why) => return refuse(StatusCode::FORBIDDEN, why),
        }
    };

    if spread {
        let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes).ok();
        let size = meta.as_ref().map(|m| m.total_size).unwrap_or(0);
        let held = meta.as_ref().map(|m| m.info_hash);
        match crate::spread::resolve(&state, &s("category"), size, held.as_ref()).await {
            Ok(crate::spread::Chosen::Local(Some(e))) => engine = e,
            Ok(crate::spread::Chosen::Local(None)) => {}
            Ok(crate::spread::Chosen::Remote {
                node,
                engine: remote,
            }) => {
                if !choice.priorities.is_empty() {
                    return refuse(StatusCode::CONFLICT, CHOICE_IS_LOCAL.into());
                }
                let hash = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes)
                    .map(|m| typhon_engine::torrent::hex_encode(&m.info_hash))
                    .unwrap_or_default();
                let opts = crate::nodes::RemoteAdd {
                    category: &s("category"),
                    engine: &remote,
                    paused,
                    seed_mode,
                    seed_only: born_seed_only(&state, &s("category"), seed_only),
                    tags: &s("tags"),
                    save_path: &s("save_path"),
                };
                return match crate::nodes::add_torrent(
                    &node.url,
                    &node.api_key,
                    bytes.to_vec(),
                    &hash,
                    &opts,
                )
                .await
                {
                    crate::nodes::RemoteOutcome::Added(v) => Json(serde_json::json!({
                        "info_hash": hash,
                        "name": v.get("name").cloned().unwrap_or_default(),
                        "engine": remote,
                        "mode": v.get("mode").cloned().unwrap_or_default(),
                        "node": node.name,
                    }))
                    .into_response(),
                    crate::nodes::RemoteOutcome::Present(e) => {
                        refuse(StatusCode::CONFLICT, format!("node {}: {e}", node.name))
                    }
                    crate::nodes::RemoteOutcome::Refused(e) => {
                        refuse(StatusCode::BAD_GATEWAY, format!("node {}: {e}", node.name))
                    }
                };
            }
            Err(e) => return refuse(refusal_code(&e), e),
        }
    }

    if let Some(why) = category_path_refusal(&state, &s("save_path"), None).await {
        return refuse(StatusCode::FORBIDDEN, why);
    }
    let save_path = match add_save_path(
        &state,
        &bytes,
        &s("category"),
        &engine,
        &s("save_path"),
        subfolder,
    ) {
        Ok(p) => p,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, e),
    };

    match add_torrent_bytes_flagged(
        &state,
        &bytes,
        &s("category"),
        &save_path,
        &s("tags"),
        paused,
        seed_mode,
        &engine,
        seed_only,
        &choice,
    ) {
        Ok((hash, name)) => {
            let (engine_id, _) = placement(&state, &s("category"), &engine);
            Json(serde_json::json!({"info_hash": hash, "name": name, "engine": engine_id, "mode": engine_role(&state, &engine_id)}))
                .into_response()
        }
        Err(e) => refuse(refusal_code(&e), e),
    }
}

/// The engine an add goes to: `engine` by id, or `mode` by role (the engine
/// named after the role first). Empty = let the category decide.
pub(crate) fn add_target_engine(
    state: &AppState,
    engine: &str,
    mode: &str,
) -> Result<String, String> {
    let engine = engine.trim();
    let mode = mode.trim().to_ascii_lowercase();
    if !engine.is_empty() {
        return match state.engines.get(engine) {
            Some(_) => Ok(engine.to_string()),
            None => Err(format!("no engine {engine}")),
        };
    }
    if mode.is_empty() {
        return Ok(String::new());
    }
    if mode != "race" && mode != "hoard" {
        return Err(format!("mode must be race or hoard, not {mode:?}"));
    }
    let engines = state.engines.engines();
    engines
        .iter()
        .find(|e| e.id == mode && e.role == mode)
        .or_else(|| engines.iter().find(|e| e.role == mode))
        .map(|e| e.id.clone())
        .ok_or_else(|| format!("no engine has the {mode} role"))
}

/// The save path of an add, with `create_subfolder` applied: a single-file
/// torrent gets the folder a multi-file torrent already brings, named after
/// the torrent without its extension. 4.3 never applied it, nor
/// `[daemon] create_torrent_folder`.
pub(crate) fn add_save_path(
    state: &AppState,
    bytes: &[u8],
    category: &str,
    engine: &str,
    save_path: &str,
    subfolder: bool,
) -> Result<String, String> {
    if !subfolder {
        return Ok(save_path.to_string());
    }
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(bytes)
        .map_err(|e| format!("torrent file did not parse: {e}"))?;
    if meta.multi_file {
        return Ok(save_path.to_string());
    }
    let base = if save_path.is_empty() {
        placement(state, category, engine).1
    } else {
        save_path.to_string()
    };
    if base.is_empty() {
        return Err("no save path: give one, or a category that has one".into());
    }
    let stem = std::path::Path::new(&meta.name)
        .file_stem()
        .map(|x| x.to_string_lossy().to_string())
        .unwrap_or_else(|| meta.name.clone());
    Ok(std::path::Path::new(&base).join(stem).display().to_string())
}

/// The role of an engine, for the answer the Add tab prints.
fn engine_role(state: &AppState, engine_id: &str) -> String {
    state
        .engines
        .engines()
        .iter()
        .find(|e| e.id == engine_id)
        .map(|e| e.role.clone())
        .unwrap_or_default()
}

/// How large one `.torrent` add request may be, whole body included, on both
/// add routes. Published as `upload_limit_bytes` in `/api/status`.
///
/// Per request, not per torrent, on purpose: the request is held in memory
/// until it has been read whole (nothing is added from a request cut short),
/// so this bounds what one add can hold, while a torrent of any size still
/// gets in -- a client sends files in groups that fit under it, a large one
/// alone if need be. axum's 2 MB default ended a batch part way, and a read
/// loop that stopped quietly added the first torrents and answered as though
/// it had them all.
///
/// If groups ever cost too much, the ways out are spooling the parts to disk
/// while reading (any size, little memory, same all-or-nothing reading) or
/// adding each file as it arrives (one file in memory, but the fields would
/// have to come first and a cut request would leave the files before the cut
/// added). Neither is done: a limit a client can read is the smallest change.
pub(crate) const ADD_BODY_LIMIT: usize = 64 << 20;

/// Why an add request could not be read, and the status to answer: 413 with
/// the limit and what to do when it is past `ADD_BODY_LIMIT`, the reader's own
/// status (400 for a malformed or cut-off body) otherwise.
fn unreadable_upload(e: &axum::extract::multipart::MultipartError) -> (StatusCode, String) {
    let status = e.status();
    let why = if status == StatusCode::PAYLOAD_TOO_LARGE {
        format!(
            "this request is over the upload limit of {ADD_BODY_LIMIT} bytes \
             (upload_limit_bytes in /api/status); nothing was added: send the files \
             in smaller groups"
        )
    } else {
        format!("the upload could not be read whole; nothing was added: {e}")
    };
    (status, why)
}

/// What became of one file of a native upload, as the batch answer writes it:
/// `{"status":"added"|"present"|"refused", ...}`.
#[derive(Debug, serde::Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
enum UploadOutcome {
    Added {
        info_hash: String,
        name: String,
        engine: String,
        mode: String,
        /// The node the torrent was sent to, when a category's spread chose an
        /// engine of a node (`engine` is then that node's engine id).
        #[serde(skip_serializing_if = "Option::is_none")]
        node: Option<String>,
    },
    /// Held already by the engine the add was routed to.
    Present { info_hash: String, error: String },
    /// `info_hash` is `None` for bytes that are no torrent.
    Refused {
        info_hash: Option<String>,
        error: String,
    },
}

/// A node may be too old to know of the choice, and would download everything.
const CHOICE_IS_LOCAL: &str = "files are chosen in an engine of this node: name one, \
     or add the torrent on the other node";

/// The fields of a native upload, applied to every file of it.
#[derive(Clone)]
struct UploadFields {
    category: String,
    save_path: String,
    tags: String,
    paused: bool,
    seed_mode: bool,
    seed_only: bool,
    /// Resolved by `add_target_engine`; empty lets the category decide.
    engine: String,
    subfolder: bool,
    /// Of the one file of the request.
    choice: crate::skipfiles::Choice,
}

/// One file of a native upload: its folder, then the add.
///
/// Blocking: the add takes the store's lock and touches the disk, so it runs
/// on a blocking thread, never on the async runtime.
fn upload_one(state: &AppState, f: &UploadFields, bytes: &[u8]) -> UploadOutcome {
    // The hash of a file the add did not take, for the answer to name it. Only
    // then: a successful add hands the hash back, and a `.torrent` can be
    // megabytes long.
    let hash_of = || {
        typhon_engine::torrent::metainfo::parse_torrent_bytes(bytes)
            .ok()
            .map(|m| typhon_engine::torrent::hex_encode(&m.info_hash))
    };
    if !f.save_path.is_empty() {
        if let Err(error) = crate::pathroots::confine_save_path(state, &f.save_path) {
            return UploadOutcome::Refused {
                info_hash: hash_of(),
                error,
            };
        }
    }
    let save_path = match add_save_path(
        state,
        bytes,
        &f.category,
        &f.engine,
        &f.save_path,
        f.subfolder,
    ) {
        Ok(p) => p,
        Err(error) => {
            return UploadOutcome::Refused {
                info_hash: hash_of(),
                error,
            }
        }
    };
    match add_torrent_bytes_flagged(
        state,
        bytes,
        &f.category,
        &save_path,
        &f.tags,
        f.paused,
        f.seed_mode,
        &f.engine,
        f.seed_only,
        &f.choice,
    ) {
        Ok((info_hash, name)) => {
            let engine = placement(state, &f.category, &f.engine).0;
            let mode = engine_role(state, &engine);
            UploadOutcome::Added {
                info_hash,
                name,
                engine,
                mode,
                node: None,
            }
        }
        // The engines' refusal is a string; this is how every add route tells
        // a duplicate from a failure.
        Err(error) if error.contains("already added") => match hash_of() {
            Some(info_hash) => UploadOutcome::Present { info_hash, error },
            None => UploadOutcome::Refused {
                info_hash: None,
                error,
            },
        },
        Err(error) => UploadOutcome::Refused {
            info_hash: hash_of(),
            error,
        },
    }
}

/// One file of a native upload, sent to the node a category's spread chose.
///
/// The node places it by its own category (its folder, its defaults); only an
/// explicit `save_path` of the request travels. The answer says where it went:
/// `engine` is the node's engine, `node` its name.
async fn upload_remote(
    state: &AppState,
    f: &UploadFields,
    node: &crate::store::Node,
    engine: &str,
    bytes: &[u8],
) -> UploadOutcome {
    let hash = typhon_engine::torrent::metainfo::parse_torrent_bytes(bytes)
        .ok()
        .map(|m| typhon_engine::torrent::hex_encode(&m.info_hash));
    let Some(hash_hex) = hash.clone() else {
        return UploadOutcome::Refused {
            info_hash: None,
            error: "torrent file did not parse".into(),
        };
    };
    if !f.choice.priorities.is_empty() {
        return UploadOutcome::Refused {
            info_hash: hash,
            error: CHOICE_IS_LOCAL.into(),
        };
    }
    let opts = crate::nodes::RemoteAdd {
        category: &f.category,
        engine,
        paused: f.paused,
        seed_mode: f.seed_mode,
        seed_only: born_seed_only(state, &f.category, f.seed_only),
        tags: &f.tags,
        save_path: &f.save_path,
    };
    match crate::nodes::add_torrent(&node.url, &node.api_key, bytes.to_vec(), &hash_hex, &opts)
        .await
    {
        crate::nodes::RemoteOutcome::Added(v) => {
            let text = |k: &str| {
                v.get(k)
                    .and_then(|x| x.as_str())
                    .unwrap_or_default()
                    .to_string()
            };
            UploadOutcome::Added {
                info_hash: hash_hex,
                name: text("name"),
                engine: engine.to_string(),
                mode: text("mode"),
                node: Some(node.name.clone()),
            }
        }
        crate::nodes::RemoteOutcome::Present(error) => UploadOutcome::Present {
            info_hash: hash_hex,
            error: format!("node {}: {error}", node.name),
        },
        crate::nodes::RemoteOutcome::Refused(error) => UploadOutcome::Refused {
            info_hash: hash,
            error: format!("node {}: {error}", node.name),
        },
    }
}

/// The answer to a batch upload: the counts, then one result per file in the
/// order sent.
#[derive(Debug, Default, serde::Serialize)]
struct BatchAnswer {
    added: usize,
    present: usize,
    refused: usize,
    results: Vec<UploadOutcome>,
}

impl FromIterator<UploadOutcome> for BatchAnswer {
    fn from_iter<I: IntoIterator<Item = UploadOutcome>>(outcomes: I) -> Self {
        let mut answer = Self::default();
        for outcome in outcomes {
            match &outcome {
                UploadOutcome::Added { .. } => answer.added += 1,
                UploadOutcome::Present { .. } => answer.present += 1,
                UploadOutcome::Refused { info_hash, error } => {
                    answer.refused += 1;
                    tracing::warn!(info_hash = ?info_hash, error = %error, "upload: one file of a batch refused");
                }
            }
            answer.results.push(outcome);
        }
        answer
    }
}

/// Add one or several torrents from uploaded .torrent files.
///
/// Was a `refuse!` stub, which is what broke the farm's `sw_fill` and left a
/// handoff no way to name the engine it wants: the qBit shim routes by
/// category, and a category names a MODE, not one of the engines a node hosts.
/// This route takes an explicit `engine`, so a torrent can be placed in `vpn1`.
///
/// One file part answers as it always has: the torrent, or an error with its
/// status (409 already added). Several (or `batch=true`) answer `200` with one
/// result per file part, in the order sent -- `added`, `present` or `refused`
/// -- so a client knows what became of each without listing the torrents
/// again. The fields apply to every file; only a bad `engine`/`mode`, an
/// unreadable request or no file at all refuse the request as a whole.
async fn post_torrent_upload(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    mut multipart: axum::extract::Multipart,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let bad = |e: String| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e})),
        )
            .into_response()
    };
    let unreadable = |e: axum::extract::multipart::MultipartError| {
        let (status, why) = unreadable_upload(&e);
        tracing::warn!(error = %why, "upload refused");
        (
            status,
            Json(serde_json::json!({"error": why, "upload_limit_bytes": ADD_BODY_LIMIT})),
        )
            .into_response()
    };

    // `Bytes` as the reader hands them: a request of up to `ADD_BODY_LIMIT` is
    // not copied a second time.
    let mut files: Vec<axum::body::Bytes> = Vec::new();
    let (mut category, mut save_path, mut tags, mut engine) =
        (String::new(), String::new(), String::new(), String::new());
    let (mut paused, mut seed_mode, mut batch) = (false, false, false);
    let mut seed_only = false;
    let mut priorities = String::new();
    let mut mode = String::new();
    let mut subfolder = state.cfg().daemon.create_torrent_folder;

    // Read whole before anything is added: a request cut short (past the body
    // limit, a dropped connection) is refused, not half applied.
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return unreadable(e),
        };
        let name = field.name().unwrap_or_default().to_string();
        if name == "torrents" || name == "torrent" || name == "file" {
            // An empty part is kept: it gets its own "refused" result, so the
            // results still line up with the parts sent.
            match field.bytes().await {
                Ok(b) => files.push(b),
                Err(e) => return unreadable(e),
            }
            continue;
        }
        let value = match field.text().await {
            Ok(v) => v,
            Err(e) => return unreadable(e),
        };
        match name.as_str() {
            "category" => category = value,
            "savepath" | "save_path" => save_path = value,
            "tags" => tags = value,
            "engine" => engine = value,
            "paused" | "stopped" => paused = value == "true" || value == "1",
            "skip_checking" | "seed_mode" | "skip_recheck" => {
                seed_mode = value == "true" || value == "1"
            }
            "seed_only" => seed_only = value == "true" || value == "1",
            "mode" => mode = value,
            "create_subfolder" => subfolder = value == "true" || value == "1",
            "batch" => batch = value == "true" || value == "1",
            "file_priorities" => priorities = value,
            _ => {}
        }
    }
    if files.iter().all(axum::body::Bytes::is_empty) {
        return bad("no torrent file in request".into());
    }
    // A named engine that does not exist is refused rather than quietly
    // falling back: silently landing in race is how a hoard torrent changes
    // tier without anyone noticing.
    let engine = match add_target_engine(&state, &engine, &mode) {
        Ok(e) => e,
        Err(e) => return bad(e),
    };
    let choice = match crate::skipfiles::parse_priorities(&priorities) {
        Ok(p) if !p.is_empty() && files.len() > 1 => {
            return bad("file_priorities goes with one torrent file at a time".into())
        }
        Ok(priorities) => crate::skipfiles::Choice {
            priorities,
            rules: Vec::new(),
        },
        Err(e) => return bad(e),
    };
    let fields = UploadFields {
        category,
        save_path,
        tags,
        paused,
        seed_mode,
        seed_only,
        engine,
        subfolder,
        choice,
    };
    let single = files.len() == 1 && !batch;

    // Each file is placed on its own: a category that spreads over several
    // engines sends two files of one request to two of them. An explicit
    // `engine`/`mode` is never second-guessed.
    let spread = fields.engine.is_empty() && !fields.category.is_empty();
    let mut outcomes: Vec<UploadOutcome> = Vec::with_capacity(files.len());
    for bytes in files {
        let route = if spread {
            let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes).ok();
            let size = meta.as_ref().map(|m| m.total_size).unwrap_or(0);
            let held = meta.as_ref().map(|m| m.info_hash);
            crate::spread::resolve(&state, &fields.category, size, held.as_ref()).await
        } else {
            Ok(crate::spread::Chosen::Local(None))
        };
        let outcome = match route {
            Err(error) => UploadOutcome::Refused {
                info_hash: typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes)
                    .ok()
                    .map(|m| typhon_engine::torrent::hex_encode(&m.info_hash)),
                error,
            },
            Ok(crate::spread::Chosen::Local(engine)) => {
                let mut f = fields.clone();
                if let Some(e) = engine {
                    f.engine = e;
                }
                let st = state.clone();
                // Off the async runtime: each add takes the store's lock,
                // writes SQLite, stats the save path and may wait on a path
                // reservation.
                match tokio::task::spawn_blocking(move || upload_one(&st, &f, &bytes)).await {
                    Ok(o) => o,
                    Err(e) => {
                        tracing::error!(error = %e, "upload: the add task ended abnormally");
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({"error": "the add did not complete; list the torrents to see what went in"})),
                        )
                            .into_response();
                    }
                }
            }
            Ok(crate::spread::Chosen::Remote { node, engine }) => {
                upload_remote(&state, &fields, &node, &engine, &bytes).await
            }
        };
        outcomes.push(outcome);
    }
    if single {
        return match outcomes.pop() {
            Some(UploadOutcome::Added {
                info_hash,
                name,
                engine,
                mode,
                node,
            }) => {
                let mut v = serde_json::json!({
                    "info_hash": info_hash, "name": name, "engine": engine, "mode": mode
                });
                if let Some(node) = node {
                    v["node"] = serde_json::Value::String(node);
                }
                Json(v).into_response()
            }
            Some(UploadOutcome::Present { error, .. }) => (
                StatusCode::CONFLICT,
                Json(serde_json::json!({"error": error})),
            )
                .into_response(),
            Some(UploadOutcome::Refused { error, .. }) => bad(error),
            None => bad("no torrent file in request".into()),
        };
    }
    Json(outcomes.into_iter().collect::<BatchAnswer>()).into_response()
}

/// Remove a torrent from Hydra.
///
/// The payload is NOT touched here: this drops the torrent from the engine and
/// the store, and deleting files is a separate, explicit ask. Reproducing that
/// separation matters more than most contracts -- a delete that quietly took
/// the data with it is not recoverable.
async fn delete_torrent(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let hash = info_hash.to_lowercase();
    let mut timings = DeleteTimings::start();
    let resolved = timed_store(
        &state,
        &mut timings.lookup_wait,
        &mut timings.lookup_hold,
        |store| store.resolve_hash(&hash),
    );
    // An engine can run a torrent the store no longer lists (13/10/2026: a row
    // dropped by the reconcile mid-add). Answering 404 left it unremovable by
    // any route -- the shim's delete resolves through the store too -- and a
    // re-add is refused as "already added": only a restart got rid of it.
    let resolved = resolved.or_else(|| find_torrent(&state, &hash).map(|_| hash.clone()));
    let Some(hash) = resolved else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "torrent not found"})),
        )
            .into_response();
    };

    // ⚠ INVERTED POLARITY, and it is the dangerous direction: the API asks
    // whether to DELETE the files, the engine is told whether to KEEP them.
    // Passing this through unflipped drains the payload of every torrent the
    // user meant to keep.
    let delete_files = query_param(&query, "delete_files")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);

    // WHICH copy. Removing every engine's copy when the operator selected one
    // row would delete the other tunnels' seeds too, and the files with them if
    // delete_files is set. An unqualified request still means all of them --
    // that is what the qBit shim asks for, and what "remove this torrent" meant
    // before a torrent could be in two places.
    let want = engine_param(&query, "");
    let sessions: Vec<String> = if want.is_empty() {
        let listed = timed_store(
            &state,
            &mut timings.lookup_wait,
            &mut timings.lookup_hold,
            |store| store.sessions_of(&hash),
        );
        if listed.is_empty() {
            // No row: the engines that hold it are the copies.
            state
                .engines
                .engines()
                .iter()
                .filter(|e| find_copy(&state, &e.id, &hash).is_some())
                .map(|e| e.id.clone())
                .collect()
        } else {
            listed
        }
    } else {
        vec![want.clone()]
    };
    if !want.is_empty() && find_copy(&state, &want, &hash).is_none() {
        return not_found();
    }

    match remove_one_torrent_timed(&state, &hash, &sessions, &want, delete_files, timings) {
        Ok(dropped) => {
            tracing::info!(hash = %hash, delete_files, copies = dropped, "torrent removed");
            Json(serde_json::json!({"status": "ok"})).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e})),
        )
            .into_response(),
    }
}

/// Move a removed torrent's lifetime bytes into the durable carry-over, and
/// drop its store row, in one transaction.
///
/// Every total the interface publishes is a sum over the torrents currently
/// loaded plus a stored baseline. Removing a torrent takes its bytes out of the
/// sum; this is what puts them into the baseline, so the published figure does
/// not move. The V4 port dropped this call and kept only the row deletion,
/// which is why deleting a torrent silently erased everything it had ever
/// uploaded -- from the all-time figure as well as the day's.
///
/// Per tracker as well as globally: the Trackers tab reads the same counters,
/// and a ratio that forgets what a removed torrent gave back is the number an
/// operator is judged on.
///
/// Returns (store lock wait, store lock hold), for `DeleteTimings`.
// No caller today. Kept, not deleted: clearing lints is not the moment to drop code.
#[allow(dead_code)]
pub(crate) fn absorb_on_remove(
    state: &AppState,
    engine_id: &str,
    torrent: &std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
    hash: &str,
    session: Option<&str>,
) -> (std::time::Duration, std::time::Duration) {
    let (wait, hold, _) = absorb_checked(state, engine_id, torrent, hash, session);
    (wait, hold)
}

/// `absorb_on_remove`, saying whether the store took it.
fn absorb_checked(
    state: &AppState,
    engine_id: &str,
    torrent: &std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
    hash: &str,
    session: Option<&str>,
) -> (std::time::Duration, std::time::Duration, Result<(), String>) {
    use std::sync::atomic::Ordering;
    let ul = torrent.total_uploaded.load(Ordering::Relaxed) as i64;
    let dl = torrent.total_downloaded.load(Ordering::Relaxed) as i64;

    // The host baked into the torrent, read the way the Trackers tab reads it,
    // and bucketed under the same name it uses for a torrent carrying no
    // announce URL -- otherwise the absorbed bytes land on a row only this path
    // knows about, and the tab keeps showing the figure without them.
    let host = torrent
        .live_trackers
        .read()
        .iter()
        .flatten()
        .next()
        .map(|u| typhon_engine::rpc::dispatch::tracker_host_of(u))
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "(no tracker)".to_string());

    let keys = vec![
        "global".to_string(),
        crate::store::Store::tracker_counter_key(engine_id, &host),
    ];

    // Nothing to tell the odometer: session and day count what the engines
    // MOVE, and the engine settled this torrent's last bytes as it let go.
    // Lowering a mark here as well is what used to count a delete twice.
    let (mut wait, mut hold) = Default::default();
    let r = timed_store(state, &mut wait, &mut hold, |store| {
        store.delete_absorb(hash, session, &keys, ul, dl)
    });
    let mut outcome = Ok(());
    if let Err(e) = r {
        // Loud on purpose: lifetime upload is the one figure here that
        // cannot be recomputed from anything else, so a fold that did not
        // land must never pass for a clean delete.
        tracing::error!(
            hash = %hash, engine = %engine_id, ul, dl,
            "absorb-on-remove failed, lifetime bytes not carried over: {e}"
        );
        outcome = Err(format!("{e}"));
    }
    (wait, hold, outcome)
}

/// Run `f` under the store lock, adding the time spent waiting for the lock
/// and the time spent holding it to the two counters.
fn timed_store<R>(
    state: &AppState,
    wait: &mut std::time::Duration,
    hold: &mut std::time::Duration,
    f: impl FnOnce(&crate::store::Store) -> R,
) -> R {
    let store = state.store.lock().unwrap();
    *wait += store.waited();
    let held = std::time::Instant::now();
    let r = f(&store);
    drop(store);
    *hold += held.elapsed();
    r
}

/// Where one torrent's delete spent its time, the API's stages and the
/// engine's together, so a slow delete is ONE log line that names the stage.
///
/// On 01/10/2026 a selection job deleted 1,813 torrents in ~10 min: ~330 ms
/// each, sequential. The SQLite statements on this path measure under 1 ms and
/// unlinking a 12 GB file on ZFS ~6 ms, so ~320 ms per torrent is waiting on
/// something in-process. Every lock is split into wait and hold: a store held
/// long by someone else and a store held long by us are different bugs.
#[derive(Default)]
pub(crate) struct DeleteTimings {
    started: Option<std::time::Instant>,
    /// The handler's own lookups (resolve_hash, sessions_of).
    lookup_wait: std::time::Duration,
    lookup_hold: std::time::Duration,
    find: std::time::Duration,
    engine: typhon_engine::torrent::RemoveTimings,
    announce_forget: std::time::Duration,
    absorb_wait: std::time::Duration,
    absorb_hold: std::time::Duration,
    absorb_total: std::time::Duration,
    final_wait: std::time::Duration,
    final_hold: std::time::Duration,
}

impl DeleteTimings {
    pub(crate) fn start() -> Self {
        Self {
            started: Some(std::time::Instant::now()),
            ..Default::default()
        }
    }

    fn report(&self, hash: &str) {
        use typhon_engine::torrent::{ms, SLOW_REMOVE};
        let total = self.started.map(|t| t.elapsed()).unwrap_or_default();
        if total < SLOW_REMOVE {
            tracing::debug!(hash = %hash, total_ms = ms(total), "delete");
            return;
        }
        let e = &self.engine;
        tracing::warn!(
            hash = %hash,
            total_ms = ms(total),
            lookup_lock_wait_ms = ms(self.lookup_wait),
            lookup_lock_hold_ms = ms(self.lookup_hold),
            find_ms = ms(self.find),
            engine_total_ms = ms(e.total),
            statedb_wait_ms = ms(e.statedb_wait),
            statedb_hold_ms = ms(e.statedb_hold),
            resume_json_ms = ms(e.resume_json),
            map_wait_ms = ms(e.map_wait),
            map_hold_ms = ms(e.map_hold),
            map_remove_ms = ms(e.map_remove),
            publish_ms = ms(e.publish),
            unlink_ms = ms(e.unlink),
            files = e.files,
            evict_wait_ms = ms(e.evict_wait),
            evict_hold_ms = ms(e.evict_hold),
            dirs_ms = ms(e.dirs),
            announce_forget_ms = ms(self.announce_forget),
            absorb_ms = ms(self.absorb_total),
            absorb_lock_wait_ms = ms(self.absorb_wait),
            absorb_lock_hold_ms = ms(self.absorb_hold),
            final_lock_wait_ms = ms(self.final_wait),
            final_lock_hold_ms = ms(self.final_hold),
            "slow delete"
        );
    }
}

/// Remove a torrent from the engines that hold it, and from the store.
///
/// Shared by the native DELETE and the qBit shim: the shim used to read
/// `deleteFiles` and honour none of it, so an *arr removing a torrent with its
/// data left both the row and the payload in place -- which is how /race filled
/// to 100% while every client believed it had cleaned up after itself.
///
/// Returns how many copies were dropped.
pub(crate) fn remove_one_torrent(
    state: &AppState,
    hash: &str,
    sessions: &[String],
    want: &str,
    delete_files: bool,
) -> Result<usize, String> {
    remove_one_torrent_outcome(state, hash, sessions, want, delete_files).map(|o| o.dropped)
}

/// `remove_one_torrent`, answering also which files a delete with files kept
/// because they lie outside the download roots: the race drain counts no byte
/// of them as freed, a workflow says so in its activity.
pub(crate) fn remove_one_torrent_outcome(
    state: &AppState,
    hash: &str,
    sessions: &[String],
    want: &str,
    delete_files: bool,
) -> Result<RemoveOutcome, String> {
    let mut tm = DeleteTimings::start();
    let r = remove_one_inner(state, hash, sessions, want, delete_files, &mut tm);
    tm.report(hash);
    r
}

/// Why a delete with files left files on disk that the torrent names: the
/// line in the log and the detail in a workflow's activity. No path.
pub(crate) const KEPT_OUTSIDE_ROOTS: &str = "files kept on disk: they lie outside [daemon] \
download_roots or in the daemon's own folders";

/// What a removal did, besides dropping the torrent.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RemoveOutcome {
    /// How many copies were dropped.
    pub(crate) dropped: usize,
    /// Files a delete with files kept because they are not under the
    /// download roots, and their declared size.
    pub(crate) kept_outside: usize,
    pub(crate) kept_outside_bytes: u64,
}

/// The files of `t` that a delete with files must leave on disk because they
/// do not lie under the download roots, with their declared size.
///
/// The same rule as every path a caller names (`pathroots::within_roots`):
/// under `[daemon] download_roots`, or with none, outside the daemon's own
/// folders. A save path is judged when it is set, but a torrent may have been
/// given its own before the roots existed, so a delete judges again.
///
/// Each file by the folder that holds it, resolved, plus its name, the file
/// itself not followed: deleting a link removes the link and never its
/// target, so a link under the roots goes wherever it points, while a linked
/// folder is judged by where it leads. Only files that exist are judged.
fn files_outside_roots(
    state: &AppState,
    t: &typhon_engine::torrent::meta::TorrentState,
) -> (std::collections::HashSet<std::path::PathBuf>, u64) {
    let mut kept = std::collections::HashSet::new();
    let mut bytes = 0u64;
    #[cfg(test)]
    if state.boot_roots.lenient_saves && state.boot_roots.explicit().is_empty() {
        return (kept, bytes);
    }
    let root = t.save_path.read().clone();
    let mut folders: std::collections::HashMap<std::path::PathBuf, bool> = Default::default();
    for (i, f) in t.meta.files.iter().enumerate() {
        let path = t.meta.disk_path(&root, i);
        if std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let allowed = match (path.parent(), path.file_name()) {
            (Some(dir), Some(_)) => *folders.entry(dir.to_path_buf()).or_insert_with(|| {
                crate::pathroots::within_roots(state, &dir.to_string_lossy()).is_ok()
            }),
            _ => false,
        };
        if !allowed {
            bytes += f.length;
            kept.insert(path);
        }
    }
    (kept, bytes)
}

/// `remove_one_torrent`, continuing a `DeleteTimings` the caller started, so
/// the stages it ran before are in the same line.
pub(crate) fn remove_one_torrent_timed(
    state: &AppState,
    hash: &str,
    sessions: &[String],
    want: &str,
    delete_files: bool,
    mut tm: DeleteTimings,
) -> Result<usize, String> {
    let r = remove_one_inner(state, hash, sessions, want, delete_files, &mut tm);
    tm.report(hash);
    r.map(|o| o.dropped)
}

fn remove_one_inner(
    state: &AppState,
    hash: &str,
    sessions: &[String],
    want: &str,
    delete_files: bool,
    tm: &mut DeleteTimings,
) -> Result<RemoveOutcome, String> {
    use std::time::Instant;
    // The engine first: dropping the store row alone leaves a torrent that
    // still seeds, still announces, and comes back at the next restart from the
    // engine's own state -- present to the network, invisible to the interface.
    let mut out = RemoveOutcome::default();
    // The first thing the store refused: the engines have let go by then, so
    // the rest of the copies still go, and the answer says what did not.
    let mut refused: Option<String> = None;
    for session in sessions {
        let Some(engine) = state.engines.get(session) else {
            continue;
        };
        let stage = Instant::now();
        let found = find_copy(state, session, hash);
        tm.find += stage.elapsed();
        let Some(torrent) = found else { continue };
        let keep = !delete_files;
        // Files another torrent reads stay: a cross-seed, an upload seeded
        // from the very files it was made from, or this torrent's copy in
        // another engine, points at the same path. On 2026-10-02 a bulk delete
        // took 1 376 uploads' books with their source torrents, and they went
        // on "seeding" empty folders.
        //
        // Decided by path, never by how many copies the store lists: a race
        // grab the *arr also fetched into the hoard has two rows and two
        // payloads, and "files go with the last copy" kept the race one for a
        // hoard copy that never read it -- 58 of the 62 orphans /race gathered
        // on 2026-10-06.
        //
        // And only files under the download roots go at all.
        //
        // The folder is held from the moment the files to spare are worked
        // out until the engine has let go: an add of a cross-seed holds it
        // too, so it is either registered before this looks (and its files
        // are spared) or waits until the files are gone and finds them gone.
        let held = if keep {
            None
        } else {
            Some(crate::pathclaim::reserve_for_delete(&torrent))
        };
        let spare = if keep {
            Default::default()
        } else {
            let mut spare = crate::jobsrun::files_read_by_others(state, &torrent);
            let (outside, bytes) = files_outside_roots(state, &torrent);
            if !outside.is_empty() {
                tracing::warn!(hash = %hash, session, kept = outside.len(), "{KEPT_OUTSIDE_ROOTS}");
                out.kept_outside += outside.len();
                out.kept_outside_bytes += bytes;
                spare.extend(outside);
            }
            spare
        };
        // Before the engine lets go: the departure needs the torrent's own
        // book and counters, and nothing else would tell the trackers.
        state.engines.spawn_departure(session, torrent.clone());
        let (removed, engine_tm) =
            engine
                .manager
                .remove_torrent_sparing(&torrent.info_hash, keep, &spare);
        drop(held);
        if engine_tm.spared > 0 {
            tracing::info!(hash = %hash, session, spared = engine_tm.spared, "files kept: another torrent reads them");
        }
        tm.engine.accumulate(&engine_tm);
        if let Err(e) = removed {
            tracing::warn!(hash = %hash, session, "engine refused removal: {e}");
            return Err(e);
        }
        let stage = Instant::now();
        engine.announce_cache.forget(&torrent.info_hash);
        tm.announce_forget += stage.elapsed();
        // AFTER the engine let go, never before: absorbing a torrent the engine
        // then refuses to drop counts its bytes twice, once in the carry-over
        // and once in the live sum. This also drops the row for this copy.
        let stage = Instant::now();
        let (w, h, absorbed) = absorb_checked(state, session, &torrent, hash, Some(session));
        if let Err(e) = absorbed {
            refused.get_or_insert(e);
        }
        tm.absorb_total += stage.elapsed();
        tm.absorb_wait += w;
        tm.absorb_hold += h;
        out.dropped += 1;
    }

    let deleted = timed_store(state, &mut tm.final_wait, &mut tm.final_hold, |store| {
        if want.is_empty() {
            store.delete_torrent(hash).map(|_| ())
        } else {
            store.delete_copy(hash, want).map(|_| ())
        }
    });
    if let Err(e) = deleted {
        refused.get_or_insert(format!("{e}"));
    }
    if let Some(e) = refused {
        tracing::error!(hash = %hash, "removed from the engines, the store refused to drop it: {e}");
        return Err(format!(
            "removed from the engine, but the store refused: {e}"
        ));
    }
    Ok(out)
}

/// Seed the same torrent from a SECOND engine of this node.
///
/// No transfer and no second copy on disk: both engines are pointed at the same
/// files. What it buys is a second identity in the swarm -- its own peer_id, its
/// own listening port, its own tunnel -- which is worth having when the tunnel
/// is what saturates rather than the leechers. Three tunnels are three egress
/// paths, and the payload is paid for once.
///
/// Added in seed mode: the data is there and already verified, and rechecking a
/// large payload to learn what the first engine already knows would cost hours
/// of disk for nothing. Which is only true of a COMPLETE source: 4.4 trusted
/// any copy, so duplicating a torrent still downloading made the second engine
/// serve pieces nobody had fetched. An incomplete or checking source is refused.
async fn post_torrent_copy(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let target = v
        .get("engine")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    let hash = info_hash.to_lowercase();

    let bad = |m: String| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": m})),
        )
            .into_response()
    };
    if target.is_empty() {
        return bad("engine is required".into());
    }
    if !state.engines.engines().iter().any(|e| e.id == target) {
        return bad(format!("no engine named {target} on this node"));
    }
    if find_copy(&state, &target, &hash).is_some() {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": format!("{target} already seeds it")})),
        )
            .into_response();
    }

    // The source copy supplies the save path: two engines seeding one payload
    // must be pointed at the SAME files, or the second downloads its own and
    // the whole point is lost.
    let (existing, save_path, category, added) = {
        let store = state.store.lock().unwrap();
        let sessions = store.sessions_of(&hash);
        let Some(first) = sessions.first().cloned() else {
            return not_found();
        };
        let facts = store.facts_for_session(&first).unwrap_or_default();
        let f = facts.get(&hash).cloned().unwrap_or_default();
        (first, f.save_path, f.category, f.added_time as f64)
    };
    let blob = {
        let store = state.store.lock().unwrap();
        store.torrent_blob(&hash).ok().flatten()
    };
    let Some(blob) = blob else { return not_found() };
    let Some(dst) = state.engines.get(&target) else {
        return not_found();
    };
    if state
        .engines
        .get(&existing)
        .is_some_and(|src| !crate::engines::same_swarm_network(src, dst))
    {
        return bad(
            "I2P and standard engines cannot share a torrent; choose an engine on the same network"
                .into(),
        );
    }
    // Seed mode is a promise that every byte is on disk; only a whole source
    // copy can make it.
    // The source's renamed files: the copy reads the same bytes at the same
    // paths, not the .torrent's.
    let renames = find_copy(&state, &existing, &hash)
        .map(|t| t.meta.renamed_files())
        .unwrap_or_default();
    let whole = find_copy(&state, &existing, &hash).is_some_and(|t| {
        t.status.load(std::sync::atomic::Ordering::Relaxed)
            != typhon_engine::torrent::meta::TorrentStatus::Checking as u8
            && crate::workers::holds_everything(&t)
    });
    if !whole {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("{existing} does not hold all of it yet; duplicate it once it is complete")
            })),
        )
            .into_response();
    }
    let (ih, _) = match dst
        .manager
        .add_torrent_bytes_renamed(&blob, &save_path, false, true, &renames)
    {
        Ok(added) => added,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": format!("the engine refused it: {e}")})),
            )
                .into_response();
        }
    };
    let stored = state.store.lock().unwrap().insert_torrent(
        &hash, &target, &blob, &save_path, &category, added, false, "",
    );
    if let Err(e) = stored {
        // A copy the store does not know would be gone at the next restart,
        // seeding in the meantime: take it back out of the engine (the files
        // are the source's too, and stay).
        if let Err(u) = dst.manager.remove_torrent(&ih, true) {
            tracing::error!(hash = %hash, engine = %target, "could not take the copy back out of the engine: {u}");
        }
        return store_refused(&state, "copy to engine", e);
    }
    tracing::info!(hash = %hash, from = %existing, to = %target, "torrent now seeded from a second engine");
    Json(serde_json::json!({"status": "ok", "engine": target, "save_path": save_path}))
        .into_response()
}

/// Move a torrent to another engine OF THIS NODE.
///
/// No transfer: both engines read the same filesystem, so the payload stays
/// exactly where it is and only ownership changes. That is the difference with
/// a handoff, and it is why this is instant -- moving hoard to a VPN-bound
/// engine to change which tunnel it seeds from costs nothing.
///
/// Duplicating locally is NOT offered, and the reason is not tidiness: two
/// engines pointed at one set of files are two writers on the same bytes the
/// first time either repairs a piece.
/// Queue a graduation: move this torrent's DATA to another engine's storage.
///
/// Not the same thing as `POST /api/torrents/:hash/engine`, which reassigns the
/// engine and deliberately leaves every byte where it is. This one moves the
/// payload, which is the whole point when the race disk is what needs emptying.
/// It returns a job id rather than doing the work: at ~520 MB/s a 50 GB torrent
/// is a hundred seconds, and an HTTP request is not the place to spend them.
async fn post_torrent_graduate(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let hash = info_hash.to_lowercase();
    // The copy that moves: two engines can have this torrent.
    let Some((current, torrent)) = find_selected(&state, &query, &hash) else {
        return not_found();
    };
    let to = v
        .get("engine")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let category = v
        .get("category")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let mut save_path = v
        .get("save_path")
        .and_then(|x| x.as_str())
        // As it is written: a folder can end in a space.
        .filter(|x| !x.trim().is_empty())
        .unwrap_or("")
        .to_string();
    if to.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "engine is required"})),
        )
            .into_response();
    }
    if to == current {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": format!("already in {current}")})),
        )
            .into_response();
    }
    if state.engines.get(&to).is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": format!("no engine named {to}")})),
        )
            .into_response();
    }
    // The category's own save path when the caller did not name one: that is
    // where a graduation is supposed to land, and asking the operator to repeat
    // it is how the two drift apart.
    if save_path.is_empty() && !category.is_empty() {
        let cfg = state.cfg();
        let _ = &cfg;
        if let Some(c) = category_entry(&state, &category) {
            if !c.save_path.is_empty() {
                // A file in a folder of its own keeps it there.
                save_path = crate::jobsrun::category_destination(
                    &torrent,
                    std::path::Path::new(&c.save_path),
                )
                .to_string_lossy()
                .to_string();
            }
        }
    }
    if save_path.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(
                serde_json::json!({"error": "save_path is required (or a category that has one)"}),
            ),
        )
            .into_response();
    }
    // The same checks as a category change that graduates: an unsafe path,
    // files another torrent reads, hardlinks (unless allowed) and free space.
    // 4.3 queued this route's job with none of them.
    let allow = v
        .get("allow_breaking_hardlinks")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    let plan =
        crate::jobsrun::plan_move_checked(&state, &torrent, std::path::Path::new(&save_path));
    match queue_data_move_core(
        &state,
        &hash,
        &current,
        &category,
        plan,
        &torrent.meta.name,
        torrent.meta.total_size as i64,
        Some(to),
        allow,
    ) {
        Ok(v) => Json(serde_json::json!({"status": "queued", "job": v["job"], "plan": v["plan"]}))
            .into_response(),
        Err((code, v)) => (code, Json(v)).into_response(),
    }
}

/// What the drain may do with this torrent, per its category.
///
/// "keep" when the category says nothing, which is every category that existed
/// before this shipped.
fn is_false(b: &bool) -> bool {
    !*b
}

/// Every configured category.
///
/// Same source and same precedence as `category_entry`: the store document
/// first, the file only when the store has nothing. Reading them from two
/// different places is how the two would start to disagree.
fn all_categories(state: &AppState) -> Vec<Category> {
    let cfg = state.cfg();
    let raw = {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.meta_doc("categories")
    }
    .filter(|doc| !doc.is_empty())
    .or_else(|| {
        let path = std::path::Path::new(&cfg.daemon.data_dir).join("categories.json");
        std::fs::read_to_string(path).ok()
    });
    let Some(raw) = raw else { return Vec::new() };
    // ⚠ `name` is NOT in the stored document -- it is the map KEY, and the
    // struct defaults it to "". Returning the values as-is hands back a list of
    // nameless categories, and every caller that matches on the name silently
    // matches nothing. `category_entry` fills it in for the same reason.
    serde_json::from_str::<std::collections::BTreeMap<String, Category>>(&raw)
        .map(|m| {
            m.into_iter()
                .map(|(k, mut c)| {
                    c.name = k;
                    c
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The categories some other category graduates INTO.
///
/// A transit area, not a library: a torrent lands there to finish the seeding
/// time it still owes, and is deleted once it has. Scoped deliberately -- the
/// same sweep applied to every hoard category would delete the whole library.
pub(crate) fn graduation_target_categories(state: &AppState) -> std::collections::HashSet<String> {
    let cats = all_categories(state);
    // Named as a destination by somebody...
    let destinations: std::collections::HashSet<String> = cats
        .iter()
        .filter(|c| !c.graduate_to.is_empty())
        .map(|c| c.graduate_to.clone())
        .collect();
    // ...AND marked as a waiting room rather than a library. Both conditions,
    // on purpose: `transit` ticked on a category nothing graduates into is
    // then harmless, and the cost of being wrong here is someone's library.
    cats.into_iter()
        .filter(|c| c.transit && destinations.contains(&c.name))
        .map(|c| c.name)
        .collect()
}

/// The category THIS ENGINE's copy is filed under, or empty.
///
/// `engine_id` is required for the reason spelled out on `Store::category_of`:
/// a torrent held by two engines has one category per copy, and the caller
/// always knows which engine it is asking for.
pub(crate) fn category_of_hash(state: &AppState, hash: &str, engine_id: &str) -> String {
    let store = match state.store.lock() {
        Ok(s) => s,
        Err(e) => e.into_inner(),
    };
    store.category_of(hash, engine_id).unwrap_or_default()
}

/// The graduation target of THIS ENGINE's copy: (engine, category, path).
pub(crate) fn category_graduation(
    state: &AppState,
    hash: &str,
    engine_id: &str,
) -> Option<(String, String, String)> {
    let cat = {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.category_of(hash, engine_id).unwrap_or_default()
    };
    let entry = category_entry(state, &cat)?;
    if entry.graduate_to.is_empty() {
        return None;
    }
    let target = category_entry(state, &entry.graduate_to)?;
    if target.save_path.is_empty() {
        return None;
    }
    let (engine_id, _) = placement(state, &entry.graduate_to, "");
    Some((engine_id, entry.graduate_to, target.save_path))
}

/// A category's configured save path, and the engine role it files under.
///
/// Read the way `get_categories` reads them -- the store document first, the
/// on-disk `categories.json` as the fallback -- so the two cannot disagree
/// about where a category puts its data.
fn category_entry(state: &AppState, name: &str) -> Option<Category> {
    let cfg = state.cfg();
    let raw = {
        let store = match state.store.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        store.meta_doc("categories")
    }
    .filter(|doc| !doc.is_empty())
    .or_else(|| {
        let path = std::path::Path::new(&cfg.daemon.data_dir).join("categories.json");
        std::fs::read_to_string(path).ok()
    })?;
    let map: std::collections::BTreeMap<String, Category> = serde_json::from_str(&raw).ok()?;
    let mut c = map.get(name).cloned()?;
    c.name = name.to_string();
    Some(c)
}

pub(crate) async fn post_torrent_engine(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let target = v
        .get("engine")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();

    let hash = info_hash.to_lowercase();
    // WHICH copy moves. With the same torrent in two engines, "move it" without
    // naming the source would move whichever the lookup met first.
    let asked = engine_param(&query, "");
    let (current, torrent) = if asked.is_empty() {
        match find_torrent(&state, &hash) {
            Some(v) => v,
            None => return not_found(),
        }
    } else {
        match find_copy(&state, &asked, &hash) {
            Some(t) => (asked.clone(), t),
            None => return not_found(),
        }
    };
    if target.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "engine is required"})),
        )
            .into_response();
    }
    if target == current {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": format!("already in {current}")})),
        )
            .into_response();
    }
    if !state.engines.engines().iter().any(|e| e.id == target) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": format!("no engine named {target} on this node")})),
        )
            .into_response();
    }

    if let (Some(src), Some(dst)) = (state.engines.get(&current), state.engines.get(&target)) {
        if !crate::engines::same_swarm_network(src, dst) {
            return bad_request("I2P and standard engines cannot share a torrent; choose an engine on the same network");
        }
        if crate::engines::refuses_skipped_files(dst, &torrent) {
            return bad_request(crate::engines::RACE_SKIPS_NO_FILE);
        }
    }

    let (save_path, paused) = {
        let store = state.store.lock().unwrap();
        store
            .facts_for_session(&current)
            .ok()
            .and_then(|m| m.get(&hash).map(|f| (f.save_path.clone(), f.user_paused)))
            .unwrap_or_default()
    };
    let blob = {
        let store = state.store.lock().unwrap();
        store.torrent_blob(&hash).ok().flatten()
    };
    let Some(blob) = blob else {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "no metainfo in the store; cannot re-add it elsewhere"})),
        )
            .into_response();
    };

    // Target first, source second. 4.3 removed the source and then re-added
    // the .torrent in seed mode: a target that refused left the torrent in no
    // engine, an incomplete torrent came out marked complete, and the tracker
    // edits, byte counters and stopped state were lost on the way.
    //
    // The record that crosses is the source's own resume record -- pieces,
    // trackers, counters, seed time, paused -- adopted by the target the way
    // a restart reads it back. Both engines point at the same files for the
    // instant they overlap, which is what "duplicate to engine" does anyway.
    let ih = torrent.info_hash;
    let Some(src) = state.engines.get(&current) else {
        return not_found();
    };
    let Some(dst) = state.engines.get(&target) else {
        return not_found();
    };
    let Some(original) = src.manager.export_state(&ih) else {
        return not_found();
    };
    let mut record = original.clone();
    if !save_path.is_empty() {
        record.save_path = save_path.clone();
    }
    record.paused = record.paused || paused;
    if let Err(e) = dst.manager.import_state_bytes(&record, &blob) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("the target engine refused it; nothing was changed: {e}")
            })),
        )
            .into_response();
    }
    // A proof of its shared files still to run goes with it: it ends on the
    // copy that landed, which reads as waiting for its check from now
    // (`pathclaim::hand_over`). Before the source lets go, so a proof
    // finding the source gone always finds the copy handed over.
    let proving = torrent.held_for_proof();
    let adopted = dst.manager.get(&ih);
    if proving {
        if let Some(adopted) = &adopted {
            // None left to follow it: the proof ended between the record
            // being taken and now, and checked and started the copy that is
            // leaving. The copy that landed is proven here instead.
            if crate::pathclaim::hand_over(&torrent, adopted) == 0 {
                // Started there if the proof started it: what its add asked.
                let start = !torrent.is_paused.load(std::sync::atomic::Ordering::Relaxed);
                let _ = crate::pathclaim::guarded_recheck_then(&state, &target, adopted, start);
            }
        }
    }
    if let Err(e) = src.manager.remove_torrent(&ih, true) {
        // Undo the adoption rather than leave the torrent in both engines
        // with one store row.
        let _ = dst.manager.remove_torrent(&ih, true);
        if let (true, Some(adopted)) = (proving, &adopted) {
            crate::pathclaim::hand_over(adopted, &torrent);
        }
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": format!("the source engine refused to let go; nothing was changed: {e}")})),
        )
            .into_response();
    }
    src.announce_cache.forget(&ih);
    let stored = state
        .store
        .lock()
        .unwrap()
        .set_session(&hash, &current, &target);
    if let Err(e) = stored {
        // The store still says `current`: put the torrent back there, so the
        // engines and the store agree again.
        let back = src
            .manager
            .import_state_bytes(&original, &blob)
            .map_err(|u| u.to_string());
        if let (true, Some(adopted), Some(put_back)) = (proving, &adopted, src.manager.get(&ih)) {
            crate::pathclaim::hand_over(adopted, &put_back);
        }
        let back = back.and_then(|_| {
            dst.manager
                .remove_torrent(&ih, true)
                .map_err(|u| u.to_string())
        });
        if let Err(u) = back {
            tracing::error!(hash = %hash, from = %current, to = %target, "could not undo the engine move after the store refused it: {u}");
        }
        return store_refused(&state, "move to engine", e);
    }
    tracing::info!(hash = %hash, from = %current, to = %target, "torrent moved between engines");
    Json(serde_json::json!({"status": "ok", "from": current, "to": target})).into_response()
}

/// Drop a torrent from this node, engine first then store.
///
/// Same order as `delete_torrent`, and for the same reason: removing the store
/// row alone leaves a torrent that still seeds, still announces, and comes back
/// at the next restart from the engine's own state -- present to the network,
/// invisible to the interface.
fn remove_torrent_everywhere(
    state: &AppState,
    info_hash: &str,
    delete_files: bool,
) -> Result<(), String> {
    let hash = info_hash.to_lowercase();
    let keep_data = !delete_files;
    let mut refused: Option<String> = None;
    if let Some((_, torrent)) = find_torrent(state, &hash) {
        let ih = torrent.info_hash;
        for engine in state.engines.engines() {
            // This engine's OWN copy: the counters are per copy, and absorbing
            // the first engine's figures for every engine would credit the
            // carry-over with bytes the others never moved.
            if let Some(copy) = engine.manager.get(&ih) {
                // Every copy goes, each with its own files, minus what a
                // torrent of another hash reads: copies need not share a path
                // (see `remove_one_inner`), so "the last copy deletes" left
                // the others' payloads behind.
                let held = if keep_data {
                    None
                } else {
                    Some(crate::pathclaim::reserve_for_delete(&copy))
                };
                let spare = if keep_data {
                    Default::default()
                } else {
                    let mut spare = crate::jobsrun::files_read_by_other_hashes(state, &copy);
                    let (outside, _) = files_outside_roots(state, &copy);
                    if !outside.is_empty() {
                        tracing::warn!(hash = %hash, session = %engine.id, kept = outside.len(), "{KEPT_OUTSIDE_ROOTS}");
                        spare.extend(outside);
                    }
                    spare
                };
                state.engines.spawn_departure(&engine.id, copy.clone());
                let removed = engine
                    .manager
                    .remove_torrent_sparing(&ih, keep_data, &spare)
                    .0;
                drop(held);
                if let Err(e) = removed {
                    tracing::warn!(hash = %hash, "engine refused removal: {e}");
                    return Err(e.to_string());
                }
                engine.announce_cache.forget(&ih);
                if let Err(e) = absorb_checked(state, &engine.id, &copy, &hash, Some(&engine.id)).2
                {
                    refused = Some(e);
                }
            }
        }
    }
    let deleted = state.store.lock().unwrap().delete_torrent(&hash);
    if let Err(e) = deleted {
        refused = Some(format!("{e}"));
    }
    if let Some(e) = refused {
        // The engines let go and the store still lists it: the torrent comes
        // back from the store at the next restart, which is the state the
        // store knows. Said, not acknowledged.
        tracing::error!(hash = %hash, "removed from the engines, the store refused to drop it: {e}");
        return Err(format!("the store refused: {e}"));
    }
    tracing::info!(hash = %hash, delete_files, "torrent removed");
    Ok(())
}

/// Purge a race torrent: remove it and free its slot.
async fn purge_race_torrent(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let hash = info_hash.to_lowercase();
    let found = {
        let store = state.store.lock().unwrap();
        store.resolve_hash_in("race", &hash)
    };
    match found {
        // The race copy only, engine first and with its files, sparing what
        // another copy or torrent reads -- the delete path's own rules. 4.3
        // deleted every store row of the hash and left the engine seeding:
        // the race copy came back at the next restart, and a hoard copy of
        // the same torrent lost its row for good.
        Some(hash) => {
            match remove_one_torrent(&state, &hash, &["race".to_string()], "race", true) {
                Ok(_) => Json(serde_json::json!({"status": "ok"})).into_response(),
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": format!("the race engine refused: {e}")})),
                )
                    .into_response(),
            }
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "torrent not in race"})),
        )
            .into_response(),
    }
}

/// Restart the daemon.
///
/// Answers FIRST, then exits after a short delay: the caller must receive the
/// confirmation before the socket closes, or the UI shows a network error for
/// something that worked. Exiting is the restart -- the supervisor brings the
/// process back, which is why this is safe in a container and pointless
/// without one.
async fn post_restart(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    // After the response is out: the stop drains the API, this request with it.
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        tracing::info!(
            "restart requested via API: stopping cleanly, then exiting for the supervisor"
        );
        crate::shutdown::request_restart();
    });
    Json(serde_json::json!({"ok": true, "restarting": true})).into_response()
}

/// Same, from the settings screen, which words it differently.
async fn post_settings_restart(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        tracing::info!(
            "restart requested from settings: stopping cleanly, then exiting for the supervisor"
        );
        crate::shutdown::request_restart();
    });
    Json(serde_json::json!({"status": "restarting"})).into_response()
}

/// Release the startup gate.
///
/// Until this runs, no engine announces or dials -- that is what protects an
/// instance whose network is not settled yet from telling trackers where it is.
/// Releasing is deliberate and reports which scopes it freed.
async fn post_startup_release(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let released = state.engines.release_startup();
    Json(serde_json::json!({
        "status": "ok",
        "released": released,
        "holding": !state.engines.held_startup_scopes().is_empty(),
    }))
    .into_response()
}

/// Timeline of one race torrent.
///
/// ⚠ events and snapshots come from the benchmark database, which this build
/// does not write yet: they are empty here where 3.x has entries. Empty arrays
/// rather than null, because the panel iterates them.
async fn get_race_timeline(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let hash = info_hash.to_lowercase();
    if hash.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "info_hash required"})),
        )
            .into_response();
    }
    let state_str = find_selected(&state, &query, &hash)
        .map(|(_, torrent)| {
            typhon_engine::rpc::dispatch::torrent_to_json(&torrent)
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        })
        .unwrap_or_default();

    // Read from bench.db, which has been recording this all along.
    //
    // This handler returned two hard-coded empty arrays from the V4 port until
    // 2026-09-16, so every race timeline drew "No timeline data" while the
    // events piled up underneath -- 2585 rows on the production node.
    //
    // An unreadable measurement database is not an error worth a 500: the
    // timeline is observability, and losing it must never cost the seedbox.
    // The empty answer the front already handles is the right one.
    let (events, snapshots) = match state.bench.as_ref() {
        Some(bench) => {
            let db = match bench.lock() {
                Ok(db) => db,
                Err(poisoned) => poisoned.into_inner(),
            };
            (
                db.events_for(&hash).unwrap_or_default(),
                db.snapshots_for(&hash).unwrap_or_default(),
            )
        }
        None => (Vec::new(), Vec::new()),
    };

    Json(serde_json::json!({
        "events": events, "snapshots": snapshots, "info_hash": hash, "state": state_str,
    }))
    .into_response()
}

/// The starting config template, embedded like 3.x embeds it.
///
/// A fresh install can write its own config with no file to hand, and a reset
/// has something to reset TO that cannot go missing.
const DEFAULT_CONFIG_TOML: &str = include_str!("../../../configs/default.toml");

/// Keys carried across a reset.
///
/// Credentials and the data directory: wiping those would lock the operator
/// out of the instance they were trying to fix, and point it at the wrong
/// disk. Everything else is meant to go back to the template.
///
/// No `daemon.agent_token`: it guards nothing in 4.x, and carrying it over
/// would write a dead key back into the template a reset is meant to restore.
const RESET_PRESERVED: &[(&str, &str)] = &[
    ("auth", "username"),
    ("auth", "password_hash"),
    ("daemon", "api_key"),
    ("daemon", "data_dir"),
];

/// A setting that protects the operator, carried across a reset when it is
/// set to the value that protects: losing it opens something, and only at the
/// next start. A value the start would refuse is not carried.
type Protects = fn(&toml::Value) -> bool;
const RESET_PROTECTIONS: &[(&str, &str, Protects)] = &[
    ("", "announce_cleartext_passkey", |v| {
        v.as_str() == Some("refuse")
    }),
    ("daemon", "dns_no_host_fallback", |v| {
        v.as_bool() == Some(true)
    }),
    ("daemon", "private_files", |v| v.as_bool() == Some(true)),
    ("daemon", "exit_probe", |v| v.as_bool() == Some(false)),
    ("daemon", "allowed_hosts", |_| true),
    ("race", "trusted_proxies", |_| true),
    ("hoard", "trusted_proxies", |_| true),
];

/// `doc` with these keys of `section` set ("" is the top of the file), if the
/// daemon would start on the result.
fn with_kept_keys(doc: &str, section: &str, kv: &[(String, String)]) -> Option<String> {
    let next = if section.is_empty() {
        let lines: String = kv.iter().map(|(k, v)| format!("{k} = {v}\n")).collect();
        format!("{lines}\n{doc}")
    } else {
        crate::tomledit::set_toml_table(doc, section, kv).ok()?
    };
    let cfg = toml::from_str::<Config>(&next).ok()?;
    cfg.check().ok().map(|()| next)
}

/// What `before` sets that `after` does not say the same of, by name: the keys
/// of a section the template has too, any other table by its own name (its
/// keys are tracker hosts). Never a value.
fn settings_not_kept(before: &toml::Value, after: &toml::Value) -> Vec<String> {
    let mut out = Vec::new();
    for (name, value) in before.as_table().into_iter().flatten() {
        let now = after.get(name);
        match (value.as_table(), now.and_then(|n| n.as_table())) {
            (Some(was), Some(now)) => out.extend(
                was.iter()
                    .filter(|(k, v)| now.get(*k) != Some(*v))
                    .map(|(k, _)| format!("{name}.{k}")),
            ),
            _ if now != Some(value) => out.push(name.clone()),
            _ => {}
        }
    }
    out.sort();
    out
}

/// Reset the configuration to the shipped template.
///
/// The current file is backed up first, under a name carrying the instant, so
/// a reset is always undoable by hand. A config that will not parse is exactly
/// when somebody reaches for this button, so an unreadable one is not a
/// refusal: the reset carries on with the defaults.
async fn post_settings_reset(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    let writer = crate::cfgfile::lock();
    let Ok(current) = std::fs::read_to_string(&state.config_path) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "cannot read the config"})),
        )
            .into_response();
    };
    let empty = || toml::Value::Table(Default::default());
    let parsed: Option<toml::Value> = toml::from_str(&current).ok();
    // What is carried over is read from the file, or, when it does not parse,
    // from the configuration that is running: taken from nothing, the reset
    // would drop the key, the login and the folders of the operator it is
    // meant to help.
    let live = match &parsed {
        Some(v) => v.clone(),
        None => match toml::Value::try_from(&*state.cfg()) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!("[api] settings reset: cannot read the running configuration: {e}");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "cannot read what the reset must keep: nothing was changed"})),
                )
                    .into_response();
            }
        },
    };

    // Marked like the file written at first start: the template chooses no
    // network mode (`config::Network::mode_unconfirmed`).
    let mut doc = crate::config::with_unconfirmed_mark(DEFAULT_CONFIG_TOML);
    let mut kept: Vec<String> = Vec::new();
    for (section, key) in RESET_PRESERVED {
        // Strings only, and non-empty ones: an empty credential is not worth
        // carrying over, and a non-string here would be a config we do not
        // understand well enough to preserve safely.
        let value = live
            .get(section)
            .and_then(|s| s.get(key))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if value.is_empty() {
            continue;
        }
        let literal = crate::tomledit::quote_toml_key(value);
        if let Ok(next) = crate::tomledit::set_toml_value(&doc, section, key, &literal) {
            doc = next;
            kept.push(format!("{section}.{key}"));
        }
    }
    // The folders the operator wrote for the agent endpoint are carried over
    // too: a reset is no way to change that list (see `cfgfile::write_edit`).
    let roots: Vec<&str> = live
        .get("mcp")
        .and_then(|m| m.get("torrent_roots"))
        .and_then(|r| r.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    if !roots.is_empty() {
        let list = roots
            .iter()
            .map(|r| crate::tomledit::quote_toml_key(r))
            .collect::<Vec<_>>()
            .join(", ");
        if let Ok(next) = crate::tomledit::set_toml_table(
            &doc,
            "mcp",
            &[("torrent_roots".to_string(), format!("[{list}]"))],
        ) {
            doc = next;
            kept.push("mcp.torrent_roots".to_string());
        }
    }

    let roots: Vec<&str> = live
        .get("daemon")
        .and_then(|m| m.get("download_roots"))
        .and_then(|r| r.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    if !roots.is_empty() {
        let list = roots
            .iter()
            .map(|r| crate::tomledit::quote_toml_key(r))
            .collect::<Vec<_>>()
            .join(", ");
        if let Ok(next) = crate::tomledit::set_toml_table(
            &doc,
            "daemon",
            &[("download_roots".to_string(), format!("[{list}]"))],
        ) {
            doc = next;
            kept.push("daemon.download_roots".to_string());
        }
    }

    let tls: Vec<(String, String)> = ["tls_cert", "tls_key"]
        .iter()
        .filter_map(|k| {
            let v = live.get("daemon")?.get(k)?.as_str()?;
            (!v.trim().is_empty()).then(|| (k.to_string(), crate::tomledit::quote_toml_key(v)))
        })
        .collect();
    // Both or neither: one alone stops the start.
    if tls.len() == 2 {
        if let Some(next) = with_kept_keys(&doc, "daemon", &tls) {
            doc = next;
            kept.extend(tls.iter().map(|(k, _)| format!("daemon.{k}")));
        }
    }
    for (section, key, protects) in RESET_PROTECTIONS {
        let value = if section.is_empty() {
            live.get(key)
        } else {
            live.get(section).and_then(|s| s.get(key))
        };
        let Some(value) = value.filter(|v| protects(v)) else {
            continue;
        };
        let kv = [(key.to_string(), value.to_string())];
        if let Some(next) = with_kept_keys(&doc, section, &kv) {
            doc = next;
            kept.push(format!("{section}.{key}").trim_start_matches('.').into());
        }
    }

    // An armed kill switch stays armed. The template is direct mode, where
    // the switch is deduced off, so the reset would otherwise open the way out
    // of the daemon's own requests the moment it is applied. Written
    // explicitly, the arming no longer depends on the mode that is gone.
    // A switch that was off, or never armed, changes nothing.
    let was_armed = toml::from_str::<Config>(&current)
        .map(|c| crate::killswitch::armed(&c))
        .unwrap_or_else(|_| crate::killswitch::armed(&state.cfg()));
    if was_armed {
        if let Ok(next) = crate::tomledit::set_toml_table(
            &doc,
            "daemon",
            &[("kill_switch".to_string(), "true".to_string())],
        ) {
            doc = next;
            kept.push("daemon.kill_switch".to_string());
        }
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let backup = format!("{}.bak-reset-{}", state.config_path.display(), now);
    if crate::privfiles::write_secret(std::path::Path::new(&backup), current.as_bytes()).is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "cannot write the backup"})),
        )
            .into_response();
    }
    // `write_edit` compares the folder lists with the file's, and an unreadable
    // file has none. They come from the running configuration then, which no
    // route changes either: the rule holds.
    let written = if parsed.is_some() {
        crate::cfgfile::write_edit(&state.config_path, &doc)
    } else {
        crate::cfgfile::write_atomic(&state.config_path, &doc)
    };
    if written.is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "cannot write the config"})),
        )
            .into_response();
    }
    if let Ok(reloaded) = toml::from_str::<Config>(&doc) {
        state.set_cfg(reloaded);
    }
    state.restart_wait.add("reset");
    drop(writer);

    // Everything else went back to the template: named, so that nothing the
    // operator relied on goes without a word.
    let written: toml::Value =
        toml::from_str(&doc).unwrap_or(toml::Value::Table(Default::default()));
    let mut answer = serde_json::json!({
        "backup": backup,
        "preserved": kept,
        // An unreadable file: what it set besides is not known.
        "reset": settings_not_kept(&parsed.unwrap_or_else(empty), &written),
        "status": "ok",
    });
    if was_armed {
        answer["note"] = serde_json::json!(
            "The kill switch was armed and stays armed ([daemon] kill_switch = true): the engines and the daemon's own requests stay off the network until the network mode is set again."
        );
    }
    Json(answer).into_response()
}

// Start a qBittorrent import.
//
// ⚠ The import itself is not ported: this records the job so the UI has
// something to poll, and the worker that fills it belongs to the import slice.
// The id carries nanoseconds, as 3.x does -- two imports started in the same
// second must not collide.
// --- Import from another client -------------------------------------------
//
// One job at a time, kept in `state.imports` under `imp-<nanos>`; the wizard
// watches the newest. The parsing, the preview and the per-torrent decisions
// live in `importer`; what is here is the plumbing to this node's store and
// engines.

/// The newest import job. Ids are `imp-<nanos>`, so the newest is the greatest.
fn latest_import(state: &AppState) -> Option<(String, Arc<crate::importer::Progress>)> {
    let jobs = state.imports.lock().unwrap();
    jobs.iter()
        .max_by(|a, b| a.0.cmp(b.0))
        .map(|(id, p)| (id.clone(), p.clone()))
}

/// Register a new job, or refuse while one is still running: two imports
/// walking the same library would race each other on every add.
// The error is an axum Response returned as it is; boxing it would touch every caller.
#[allow(clippy::result_large_err)]
fn import_begin(state: &AppState) -> Result<(String, Arc<crate::importer::Progress>), Response> {
    if let Some((id, p)) = latest_import(state) {
        if p.running() {
            return Err((
                StatusCode::CONFLICT,
                Json(serde_json::json!({"error": format!("an import is already running ({id})")})),
            )
                .into_response());
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let id = format!("imp-{nanos:020}");
    let progress = Arc::new(crate::importer::Progress::default());
    progress.set_phase("connect");
    let mut jobs = state.imports.lock().unwrap();
    jobs.insert(id.clone(), progress.clone());
    prune_imports(&mut jobs);
    Ok((id, progress))
}

/// How many import jobs are kept, the newest included. Only the newest is
/// ever read (status, events, retry); the few before it are there for a
/// debugger, not for the UI.
const IMPORTS_KEPT: usize = 3;

/// Drop the finished jobs beyond the newest `IMPORTS_KEPT`, and the retry kit
/// of every job but the newest: a retry only ever takes the newest job's kit,
/// so an older one is a qBittorrent password nothing can use. Without this,
/// every job and its kit stayed in memory for the life of the process.
fn prune_imports(jobs: &mut std::collections::HashMap<String, Arc<crate::importer::Progress>>) {
    // Ids are `imp-<nanos>`: newest first is the reverse order.
    let mut ids: Vec<String> = jobs.keys().cloned().collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    for (rank, id) in ids.iter().enumerate().skip(1) {
        let job = &jobs[id];
        if job.running() {
            continue;
        }
        job.retry.lock().unwrap().take();
        if rank >= IMPORTS_KEPT {
            jobs.remove(id);
        }
    }
}

/// The engine that receives an imported library: the hoard. A takeover is a
/// settled collection, not a race.
fn import_engine(state: &AppState) -> String {
    state
        .engines
        .engines()
        .iter()
        .find(|e| e.role == "hoard")
        .map(|e| e.id.clone())
        .unwrap_or_else(|| "hoard".to_string())
}

/// Create the categories an import needs, as hoard categories. One that
/// already exists is left exactly as the operator set it.
fn import_categories(state: &AppState) -> crate::importer::CategoryFn {
    let state = state.clone();
    Arc::new(move |cats| {
        crate::store::log_store(
            "import: create categories",
            edit_categories(&state, |doc| {
                for (name, path) in cats {
                    if !doc.contains_key(name) {
                        doc.insert(
                            name.clone(),
                            serde_json::json!({"name": name, "save_path": path, "mode": "hoard"}),
                        );
                    }
                }
            }),
        );
    })
}

/// Add one imported torrent through the same path every add takes.
fn import_add(state: &AppState) -> crate::importer::AddFn {
    use crate::importer::Added;
    let state = state.clone();
    let engine_id = import_engine(&state);
    Arc::new(move |r| {
        let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&r.bytes)
            .map_err(|e| format!("torrent file did not parse: {e}"))?;
        // In ANY engine: adding a race torrent's twin to the hoard would seed
        // one payload from two places.
        if state
            .engines
            .engines()
            .iter()
            .any(|e| e.manager.get(&meta.info_hash).is_some())
        {
            return Ok(Added::AlreadyThere);
        }
        // Quiet: an imported library is not a stream of new arrivals, and an
        // "on add" webhook firing once per torrent of it would be a flood.
        // Isolated (a cross-seed whose files at that path have other bytes,
        // a repack under the same name): kept stopped, since its own folder
        // would download what the import promised to find on disk.
        let placed = place_torrent_bytes(
            &state,
            &r.bytes,
            &r.category,
            &r.plan.save_path,
            &r.tags,
            r.plan.paused,
            r.plan.seed_mode,
            &engine_id,
            true,
            false,
            r.dates,
            &r.file_prio,
        )?;
        let note = placed.isolated_in.as_ref().map(|dir| {
            format!(
                "imported stopped: another torrent already holds files under {} with other bytes, so this one was placed in {dir}. Its files that verify there are linked in; starting it downloads the rest",
                r.plan.save_path
            )
        });
        let note = note.or_else(|| r.note.clone());
        // The source's speed caps, download order and share limits. Written
        // after the add, never part of it: a failure is logged and the
        // torrent stays added.
        let hash = typhon_engine::torrent::hex_encode(&meta.info_hash);
        let s = &r.settings;
        apply_add_options(
            &state,
            &hash,
            s.up_cap,
            s.dl_cap,
            s.sequential,
            s.first_last,
        );
        if s.ratio.is_some() || s.seeding_minutes.is_some() || s.inactive_minutes.is_some() {
            if let Err(e) = crate::sharelimits::set_torrent_limits(
                &state,
                std::slice::from_ref(&hash),
                s.ratio,
                s.seeding_minutes,
                s.inactive_minutes,
            ) {
                tracing::warn!(hash = %hash, "import: share limits not stored: {e}");
            }
        }
        let added = state
            .engines
            .get(&engine_id)
            .and_then(|e| e.manager.get(&meta.info_hash));
        if let Some(t) = &added {
            // The source client's lifetime counters come along, as history: not
            // this session's traffic, so not counted in the day or session totals.
            if r.uploaded > 0 || r.downloaded > 0 {
                t.restore_lifetime(r.uploaded, r.downloaded);
            }
            // Why it came in stopped, where its row shows a fault. In memory:
            // a restart forgets it, the torrent stays stopped.
            if let Some(note) = &note {
                t.set_recheck_note(note);
            }
        }
        // What the engine got, not what was asked: an isolated torrent lost
        // its skip_checking and is not "complete, data found".
        Ok(match placed.isolated_in {
            Some(save_path) => Added::Isolated { save_path },
            None if placed.seed_mode => Added::Seeded,
            None => Added::Resumed,
        })
    })
}

/// Run an import, then write down where the library came from.
///
/// `/api/provenance` reads the store's `provenance` document; in 4.3 nothing
/// wrote it, so the stats card never named the source and the import offer
/// kept coming back. Written once the job is over, from what actually went in.
async fn import_and_record(
    state: AppState,
    client: &'static str,
    progress: Arc<crate::importer::Progress>,
    upload: Option<std::path::PathBuf>,
    job: impl std::future::Future<Output = ()>,
) {
    job.await;
    record_provenance(&state, client, &progress);
    // The unpacked upload has served, unless a retry still reads from it.
    if let Some(tree) = upload {
        // Decided under the lock a retry takes the kit under, so a retry is
        // either already counted here or finds the folder gone before it
        // reads from it. The folder is renamed there, removed after.
        let aside = {
            let _held = UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
            let newest = latest_import(&state).is_some_and(|(_, p)| Arc::ptr_eq(&p, &progress));
            if newest
                && RETRIES_STARTING.load(std::sync::atomic::Ordering::SeqCst) == 0
                && progress.retry.lock().unwrap().is_none()
            {
                let mut aside = tree.clone().into_os_string();
                aside.push(".removing");
                let aside = std::path::PathBuf::from(aside);
                std::fs::rename(&tree, &aside).ok().map(|_| aside)
            } else {
                None
            }
        };
        if let Some(aside) = aside {
            let _ = tokio::fs::remove_dir_all(&aside).await;
        }
    }
}

/// Held while an upload's folder is decided on: by the cleanups that remove
/// one, and by a retry taking the kit that points into one.
static UPLOADS: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// Retries that have taken their kit and not yet registered their job.
static RETRIES_STARTING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Counts a retry as starting until it is dropped.
struct RetryStarting;

impl Drop for RetryStarting {
    fn drop(&mut self) {
        RETRIES_STARTING.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Whether `name` is a folder an upload was unpacked into: `transmission-`
/// and digits, nothing else. A config copied into the import folder by hand
/// is not ours to remove.
fn is_upload_folder(name: &str) -> bool {
    name.strip_prefix("transmission-")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// An upload's folder, or one set aside for removal (`.removing`) that the
/// removal did not finish: the sweep takes both, and either holds the passkeys.
fn is_upload_leftover(name: &str) -> bool {
    is_upload_folder(name.strip_suffix(".removing").unwrap_or(name))
}

/// The folder of the uploaded archive these candidates are read from, if they
/// come from one: `<data folder>/import/<name>`.
fn upload_of(state: &AppState, cands: &[crate::importer::Candidate]) -> Option<std::path::PathBuf> {
    let import =
        std::fs::canonicalize(std::path::Path::new(&state.cfg().daemon.data_dir).join("import"))
            .ok()?;
    cands.iter().find_map(|c| match &c.source {
        crate::importer::Source::File(p) => {
            let first = p.strip_prefix(&import).ok()?.components().next()?;
            is_upload_folder(&first.as_os_str().to_string_lossy()).then(|| import.join(first))
        }
        _ => None,
    })
}

/// Remove the folders earlier uploads left in `<data folder>/import`, so that
/// they do not pile up on the data volume. Nothing while an import runs, and
/// not the one the last import can still be retried from.
fn remove_old_uploads(state: &AppState) {
    let _held = UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
    // A retry on its way has the kit and no job yet: leave every folder.
    if RETRIES_STARTING.load(std::sync::atomic::Ordering::SeqCst) > 0 {
        return;
    }
    let retried = match latest_import(state) {
        Some((_, p)) if p.running() => return,
        Some((_, p)) => {
            let kit = p.retry.lock().unwrap();
            kit.as_ref().and_then(|k| upload_of(state, &k.cands))
        }
        None => None,
    };
    let import = std::path::Path::new(&state.cfg().daemon.data_dir).join("import");
    let Ok(entries) = std::fs::read_dir(&import) else {
        return;
    };
    for e in entries.flatten() {
        // A folder of ours only: an archive still being received is a file.
        if e.file_type().is_ok_and(|t| t.is_dir())
            && is_upload_leftover(&e.file_name().to_string_lossy())
            && Some(e.file_name().as_os_str()) != retried.as_deref().and_then(|p| p.file_name())
        {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

pub(crate) fn record_provenance(
    state: &AppState,
    client: &str,
    progress: &crate::importer::Progress,
) {
    use std::sync::atomic::Ordering;
    let added = progress.seeded.load(Ordering::Relaxed)
        + progress.downloading.load(Ordering::Relaxed)
        + progress.isolated.load(Ordering::Relaxed);
    let carried = progress.carried_uploaded.load(Ordering::Relaxed);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let store = state.store.lock().unwrap();
    let prev = store.meta_doc("provenance");
    if let Some(doc) = crate::importer::provenance_doc(prev.as_deref(), client, added, carried, now)
    {
        if let Err(e) = store.put_meta("provenance", &doc) {
            tracing::warn!(error = %e, "import: provenance not recorded");
        }
    }
}

/// What a qBittorrent import would do, before it does anything. The body is
/// the start's: the wizard's path mapping, when it sends one, is applied to
/// the data sample as the import will apply it.
async fn post_qbit_import_preview(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let (_, cands, listed) = match qbit_library(&body).await {
        Ok(x) => x,
        Err(resp) => return resp,
    };
    let choices: crate::importer::Choices = serde_json::from_str(&body).unwrap_or_default();
    let preview = tokio::task::spawn_blocking(move || {
        crate::importer::preview_listed(&cands, &listed, &choices, |p| p.exists())
    })
    .await
    .unwrap_or_default();
    Json(preview).into_response()
}

async fn post_qbit_import_start(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    // Logged in and listed BEFORE the job exists: a wrong password is an
    // answer to this request, not an error frame on a progress screen.
    let (qbit, cands, listed) = match qbit_library(&body).await {
        Ok(x) => x,
        Err(resp) => return resp,
    };
    let choices: crate::importer::Choices = serde_json::from_str(&body).unwrap_or_default();
    let (job_id, progress) = match import_begin(&state) {
        Ok(x) => x,
        Err(resp) => return resp,
    };
    tracing::info!(job = %job_id, torrents = cands.len(), stopped = choices.start_stopped, "qBittorrent import started");
    tokio::spawn(import_and_record(
        state.clone(),
        "qBittorrent",
        progress.clone(),
        None,
        crate::importer::run_job_listed(
            cands,
            listed,
            Some(qbit),
            choices,
            progress,
            import_categories(&state),
            import_add(&state),
        ),
    ));
    Json(serde_json::json!({"job_id": job_id})).into_response()
}

/// Run the failed torrents of the last import again, without asking for the
/// qBittorrent password a second time: the finished job kept what it needs.
///
/// The kit is TAKEN from the old job, so the password lives no longer than
/// one retry. Put back if the retry cannot start, so a typo in the network
/// does not cost the list.
///
/// The body may carry a new `path_map`, replacing the failed job's: a wrong
/// mapping is the usual reason to retry. A qBittorrent retry lists the library
/// again and rebuilds each torrent from its current row, so what changed in
/// qBittorrent since (moved data, a new category, a removed torrent) is
/// what the retry acts on, not the failed job's snapshot.
async fn post_import_retry(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let changes: crate::importer::RetryChoices = if body.trim().is_empty() {
        Default::default()
    } else {
        match serde_json::from_str(&body) {
            Ok(c) => c,
            Err(_) => return bad_request("invalid body: path_map"),
        }
    };
    let Some((prev_id, prev)) = latest_import(&state) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no import to retry"})),
        )
            .into_response();
    };
    if prev.running() {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": format!("an import is already running ({prev_id})")})),
        )
            .into_response();
    }
    let (kit, starting) = {
        let _held = UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(kit) = prev.retry.lock().unwrap().take() else {
            return bad_request("the last import has nothing left to retry");
        };
        RETRIES_STARTING.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (kit, RetryStarting)
    };
    let put_back = |kit: crate::importer::RetryKit| *prev.retry.lock().unwrap() = Some(kit);
    let (qbit, rows, listed) = match &kit.creds {
        Some(creds) => {
            let q = match crate::importer::Qbit::login(creds).await {
                Ok(q) => q,
                Err(e) => {
                    put_back(kit);
                    return bad_request(&e);
                }
            };
            let rows = match q.torrents().await {
                Ok(rows) => rows,
                Err(e) => {
                    put_back(kit);
                    return (
                        StatusCode::BAD_GATEWAY,
                        Json(serde_json::json!({"error": e})),
                    )
                        .into_response();
                }
            };
            let listed = q.categories().await;
            (Some(q), Some(rows), listed)
        }
        None => (None, None, std::collections::BTreeMap::new()),
    };
    let (job_id, progress) = match import_begin(&state) {
        Ok(x) => x,
        Err(resp) => {
            put_back(kit);
            return resp;
        }
    };
    // Registered: this job is the newest, which keeps the old one's cleanup
    // off the folder from here.
    drop(starting);
    let n = kit.cands.len();
    let client = if kit.creds.is_some() {
        "qBittorrent"
    } else {
        "Transmission"
    };
    let choices = changes.apply(kit.choices);
    let cands = match rows {
        Some(rows) => {
            let (fresh, gone) = crate::importer::refresh(kit.cands, &rows);
            progress.fail_before_start(gone);
            fresh
        }
        None => kit.cands,
    };
    tracing::info!(job = %job_id, from = %prev_id, torrents = n, still_there = cands.len(), "import retry started");
    tokio::spawn(import_and_record(
        state.clone(),
        client,
        progress.clone(),
        upload_of(&state, &cands),
        crate::importer::run_job_listed(
            cands,
            listed,
            qbit,
            choices,
            progress,
            import_categories(&state),
            import_add(&state),
        ),
    ));
    Json(serde_json::json!({"job_id": job_id, "torrents": n})).into_response()
}

#[derive(serde::Deserialize)]
struct TransmissionReq {
    #[serde(default)]
    dir: String,
    #[serde(default = "default_true")]
    categories_from_dirs: bool,
    #[serde(default = "default_true")]
    import_labels: bool,
}

fn default_true() -> bool {
    true
}

/// Read a Transmission config folder, off the async workers: it is one
/// `.torrent` and one `.resume` read per torrent.
// The error is an axum Response returned as it is; boxing it would touch every caller.
#[allow(clippy::result_large_err)]
async fn transmission_library(
    state: &AppState,
    body: &str,
) -> Result<crate::importer::TransmissionScan, Response> {
    let req: TransmissionReq =
        serde_json::from_str(body).map_err(|_| bad_request("invalid body: dir"))?;
    if req.dir.trim().is_empty() {
        return Err(bad_request("no folder given"));
    }
    let dir = std::path::PathBuf::from(req.dir.trim());
    let st = state.clone();
    let scanned = tokio::task::spawn_blocking(move || {
        // Under the download roots, like every folder the API is told to read,
        // or the folder an uploaded archive was unpacked into, which the data
        // folder holds. `None` for every other case (not there, outside, with
        // or without torrents in it): one refusal, so nothing about the disk
        // is learned from it.
        let dir = unpacked_import_dir(&st, &dir)
            .or_else(|| crate::pathroots::within_roots(&st, &dir.to_string_lossy()).ok())?;
        Some(crate::importer::scan_transmission(
            &dir,
            req.categories_from_dirs,
            req.import_labels,
        ))
    })
    .await
    .map_err(|e| bad_request(&e.to_string()))?;
    match scanned {
        None => Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": crate::pathroots::OUTSIDE_ROOTS})),
        )
            .into_response()),
        Some(scan) => scan.map_err(|e| bad_request(&e)),
    }
}

/// `dir` canonicalised, if it lies under `<data folder>/import`: where
/// [`post_transmission_upload`] unpacks an uploaded archive. The roots refuse
/// the data folder, and this one place in it is the import's own.
fn unpacked_import_dir(state: &AppState, dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let canon = std::fs::canonicalize(dir).ok()?;
    let import =
        std::fs::canonicalize(std::path::Path::new(&state.cfg().daemon.data_dir).join("import"))
            .ok()?;
    (canon != import && canon.starts_with(&import)).then_some(canon)
}

/// Unpack an uploaded zip of a Transmission config folder, for a Transmission
/// whose folder Hydranos cannot see. Answers the folder to preview.
async fn post_transmission_upload(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    mut multipart: axum::extract::Multipart,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let import = std::path::Path::new(&state.cfg().daemon.data_dir).join("import");
    let into = import.join(format!("transmission-{nanos}"));
    // To disk as it arrives, not into memory: the limit on this route is
    // 4 GiB, and the whole archive used to sit in RAM before a byte was
    // unpacked.
    let archive = import.join(format!("transmission-{nanos}.zip"));
    let received = receive_zip(&mut multipart, &archive).await;
    match received {
        Ok(n) if n > 0 => {}
        Ok(_) => {
            let _ = tokio::fs::remove_file(&archive).await;
            return bad_request("no zip in request");
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&archive).await;
            return bad_request(&format!("upload: {e}"));
        }
    }
    let st = state.clone();
    let unpacked = tokio::task::spawn_blocking(move || {
        // One upload at a time: the sweep must not take the folder another one
        // is still unpacking.
        static UNPACKING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = UNPACKING.lock().unwrap_or_else(|e| e.into_inner());
        remove_old_uploads(&st);
        std::fs::create_dir_all(&into).map_err(|e| format!("{}: {e}", into.display()))?;
        let got = crate::importer::unpack_zip_file(&archive, &into);
        let _ = std::fs::remove_file(&archive);
        if got.is_err() {
            let _ = std::fs::remove_dir_all(&into);
        }
        got
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    match unpacked {
        Ok(dir) => Json(serde_json::json!({"dir": dir.to_string_lossy()})).into_response(),
        Err(e) => bad_request(&e),
    }
}

/// Write the `file` field of an upload to `to`, chunk by chunk. Returns the
/// bytes written: 0 when the request had no such field.
async fn receive_zip(
    multipart: &mut axum::extract::Multipart,
    to: &std::path::Path,
) -> Result<u64, String> {
    use tokio::io::AsyncWriteExt;
    if let Some(dir) = to.parent() {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut written = 0u64;
    while let Some(mut field) = multipart.next_field().await.map_err(|e| e.to_string())? {
        if field.name() != Some("file") {
            continue;
        }
        // Its owner's only, like what is unpacked from it.
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut out = options
            .open(to)
            .await
            .map_err(|e| format!("{}: {e}", to.display()))?;
        written = 0;
        while let Some(chunk) = field.chunk().await.map_err(|e| e.to_string())? {
            out.write_all(&chunk).await.map_err(|e| e.to_string())?;
            written += chunk.len() as u64;
        }
        out.flush().await.map_err(|e| e.to_string())?;
    }
    Ok(written)
}

async fn post_transmission_preview(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let scan = match transmission_library(&state, &body).await {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let choices: crate::importer::Choices = serde_json::from_str(&body).unwrap_or_default();
    let preview = tokio::task::spawn_blocking(move || {
        let mut p = crate::importer::preview(&scan.cands, &choices, |p| p.exists());
        p.problems = scan.problems;
        p.without_resume = scan.without_resume;
        p
    })
    .await
    .unwrap_or_default();
    Json(preview).into_response()
}

async fn post_transmission_import_start(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let scan = match transmission_library(&state, &body).await {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let choices: crate::importer::Choices = serde_json::from_str(&body).unwrap_or_default();
    let (job_id, progress) = match import_begin(&state) {
        Ok(x) => x,
        Err(resp) => return resp,
    };
    tracing::info!(job = %job_id, torrents = scan.cands.len(), stopped = choices.start_stopped, "Transmission import started");
    tokio::spawn(import_and_record(
        state.clone(),
        "Transmission",
        progress.clone(),
        upload_of(&state, &scan.cands),
        crate::importer::run_job(
            scan.cands,
            None,
            choices,
            progress,
            import_categories(&state),
            import_add(&state),
        ),
    ));
    Json(serde_json::json!({"job_id": job_id})).into_response()
}

/// Diagnose what the outside world sees of this node: a real leak test.
///
/// Until 4.4 this made four identical requests by the default route (race
/// and hoard only, whatever the node ran) and reported "not tested" for
/// inbound, so it could never see a leak. Now:
///
/// 1. the DEFAULT ROUTE's address is measured once, with no proxy and no
///    interface -- the address a leak would show (skipped under the kill
///    switch, which sends nothing that way, not even a probe);
/// 2. for EVERY local engine, the address trackers see (through its announce
///    proxy and interface) and the address peers see (through its SOCKS5 and
///    interface) are measured the way that traffic leaves, and compared with
///    (1): an engine set to leave by an interface or a proxy that shows the
///    default route's address is a LEAK (`fail`);
/// 3. the daemon's own requests (`[proxy]`, `[daemon] bind_interface`) are
///    compared the same way;
/// 4. inbound, per engine, from what actually happened: whether the listener
///    holds its port and whether a peer from outside has connected since
///    start (`/api/port-forward`). A probe sent from here would turn around
///    at our own router or VPN and prove nothing.
///
/// ⚠ The `detail` of a failed lookup is the HTTP client's own error text.
async fn post_network_check(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();

    let asked = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("echo_url")
                .and_then(|u| u.as_str())
                .map(str::to_string)
        })
        .filter(|u| !u.trim().is_empty());
    // An address the caller named is theirs to ask for, not ours to follow
    // further or to quote back: no redirect is followed and none of the reply
    // is repeated. The configured service keeps both.
    let from_caller = asked.is_some();
    let mode = crate::netmode::current(&cfg);
    // `[daemon] exit_probe = false`: no echo service is asked unless the
    // request names one itself. Every comparison here needs an address, so
    // they are said to be unknown rather than failed.
    if asked.is_none() && !cfg.daemon.exit_probe_enabled() {
        let results = vec![serde_json::json!({
            "id": "exit_probe", "label": "Exit address", "status": "warn",
            "detail": "unknown: [daemon] exit_probe = false, so no echo service is asked and no leak can be compared here",
        })];
        return Json(serde_json::json!({"mode": mode, "results": results})).into_response();
    }
    let echo = asked.unwrap_or_else(|| cfg.daemon.exit_probe_url());

    // Each probe leaves the way the traffic it stands for leaves: the
    // announce probe through the engine's announce proxy, the peer probe
    // through its SOCKS5, both by the engine's interface.
    let probe_client = |proxy: Option<String>, device: &str| -> Result<reqwest::Client, String> {
        let mut b = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(8))
            .no_proxy();
        if from_caller {
            b = b.redirect(reqwest::redirect::Policy::none());
        }
        if let Some(url) = proxy {
            b = b.proxy(reqwest::Proxy::all(&url).map_err(|e| e.to_string())?);
        }
        if !device.trim().is_empty() {
            #[cfg(target_os = "linux")]
            {
                b = b
                    .interface(device.trim())
                    .dns_resolver(typhon_engine::tunneldns::Resolver::new(device));
            }
            #[cfg(not(target_os = "linux"))]
            return Err(typhon_engine::netpin::UNSUPPORTED.to_string());
        }
        b.build().map_err(|e| e.to_string())
    };
    let ask = |client: Result<reqwest::Client, String>| {
        let echo = echo.clone();
        async move {
            let c = client.map_err(|e| format!("no HTTP client: {e}"))?;
            let r = c.get(&echo).send().await.map_err(|e| e.to_string())?;
            // An echo answers a bare address; anything else would prove
            // nothing by being compared.
            crate::netprobe::echo_address_quoting(r, !from_caller).await
        }
    };

    let mut results = Vec::new();

    // 1. The default route: what a leak looks like.
    let plan = crate::killswitch::plan(&cfg);
    let baseline: Option<String> = if plan.armed {
        results.push(serde_json::json!({
            "id": "default_route", "label": "Address of the default route", "status": "warn",
            "detail": "not measured: the kill switch sends nothing by the default route, so a leak to it cannot be compared here",
        }));
        None
    } else {
        match ask(probe_client(None, "")).await {
            Ok(ip) => {
                results.push(serde_json::json!({
                    "id": "default_route", "label": "Address of the default route", "status": "ok",
                    "detail": format!("{ip} (no interface, no proxy: what a leak would show)"),
                }));
                Some(ip)
            }
            Err(e) => {
                results.push(serde_json::json!({
                    "id": "default_route", "label": "Address of the default route", "status": "warn",
                    "detail": format!("not measured ({e}): leaks cannot be ruled out"),
                }));
                None
            }
        }
    };

    // 2. Every local engine, announce and peer side.
    let local = cfg.local_engines();
    for le in &local {
        let engine = le.id.as_str();
        let session = &le.session;
        let device = session.bind_interface.trim().to_string();
        for (prefix, what) in [("announce", "trackers"), ("peer_egress", "peers")] {
            let label = format!("Address {what} see ({engine})");
            let proxy = if prefix == "announce" {
                typhon_engine::tracker::http::effective_proxy(&crate::engines::session_http_proxy(
                    session,
                ))
            } else {
                Some(crate::engines::session_socks5_url(session)).filter(|u| !u.is_empty())
            };
            let id = format!("{prefix}_{engine}");
            if !session.i2p_sam.trim().is_empty() {
                results.push(serde_json::json!({
                    "id": id, "label": label, "status": "warn",
                    "detail": "not measured: I2P-only engine uses SAM; no Internet echo request is sent on its behalf",
                }));
                continue;
            }
            if let Some(why) = plan.blocked(engine) {
                results.push(serde_json::json!({
                    "id": id, "label": label, "status": "warn",
                    "detail": format!("not measured: the kill switch keeps this engine off the network ({why}), and the check sends nothing on its behalf"),
                }));
                continue;
            }
            let way = leave_way(&device, proxy.as_deref());
            let measured = ask(probe_client(proxy, &device)).await;
            let (status, detail) =
                leak_verdict(what, way.as_deref(), measured, baseline.as_deref());
            results.push(
                serde_json::json!({"id": id, "label": label, "status": status, "detail": detail}),
            );
        }
    }

    // 3. The daemon's own requests, compared the same way.
    let route = typhon_engine::egress::route();
    let own = match if from_caller {
        typhon_engine::egress::client_without_redirects()
    } else {
        typhon_engine::egress::client()
    } {
        Ok(c) => ask(Ok(c)).await,
        Err(e) => Err(e),
    };
    let daemon_way = (!route.is_direct()).then(|| route.describe());
    let (status, detail) = match own {
        Err(e) if daemon_way.is_some() => ("warn", format!("{e} ({})", route.describe())),
        other => leak_verdict(
            "the daemon's requests",
            daemon_way.as_deref(),
            other,
            baseline.as_deref(),
        ),
    };
    results.push(serde_json::json!({
        "id": "host_ip", "label": "Address the daemon's own requests use", "status": status, "detail": detail,
    }));

    // 4. Inbound, from what happened rather than from a probe.
    for row in port_forward_rows(&state, &cfg) {
        let engine = row["engine"].as_str().unwrap_or_default().to_string();
        let port = row["listen_port"].as_u64().unwrap_or(0);
        let peers = row["inbound_peers"].as_u64().unwrap_or(0);
        let fwd = &row["forward"];
        let (status, detail) = match row["reachable"].as_str() {
            Some("yes") => ("ok", format!("{peers} peers from outside connected on port {port} since start")),
            Some("no") => ("fail", format!("not listening: port {port} could not be bound (see the log)")),
            _ => ("warn", format!(
                "listening on port {port}, but no peer from outside has connected since start: not proven. {}",
                forward_words(fwd)
            )),
        };
        results.push(serde_json::json!({
            "id": format!("inbound_{engine}"),
            "label": format!("Inbound reachability ({engine})"),
            "status": status, "detail": detail,
        }));
    }

    Json(serde_json::json!({"mode": mode, "results": results})).into_response()
}

/// How an engine's traffic is set to leave, when it is not the default route.
fn leave_way(device: &str, proxy: Option<&str>) -> Option<String> {
    let proxy = proxy.map(typhon_engine::tracker::http::redact_proxy);
    match (device.trim(), proxy) {
        ("", None) => None,
        ("", Some(p)) => Some(format!("through {p}")),
        (d, None) => Some(format!("by interface {d}")),
        (d, Some(p)) => Some(format!("through {p} by interface {d}")),
    }
}

/// One measured exit against the default route's address.
///
/// `way` is how the traffic is set to leave (None = the default route, on
/// purpose). Same address as the default route while set to leave another
/// way is the leak this check exists for.
fn leak_verdict(
    what: &str,
    way: Option<&str>,
    measured: Result<String, String>,
    baseline: Option<&str>,
) -> (&'static str, String) {
    let ip = match measured {
        Ok(ip) => ip,
        // Set to leave another way and not answering is the tunnel or proxy
        // being down: nothing leaks, nothing works either.
        Err(e) => return ("fail", format!("no answer: {e}")),
    };
    match (way, baseline) {
        (Some(way), Some(b)) if b == ip => (
            "fail",
            format!("LEAK: {ip} is the default route's address, although this traffic is set to leave {way}: {what} see this host's own address"),
        ),
        (Some(way), Some(b)) => ("ok", format!("{ip}, {way} (not the default route's {b})")),
        (Some(way), None) => (
            "warn",
            format!("{ip}, {way}; the default route was not measured, so a leak cannot be ruled out"),
        ),
        (None, _) => (
            "ok",
            format!("{ip}, by the default route (no interface, no proxy): right only if the default route is your VPN"),
        ),
    }
}

/// The `forward` object of a port-forward row, in a sentence.
fn forward_words(f: &serde_json::Value) -> String {
    let s = |k: &str| f[k].as_str().unwrap_or_default().to_string();
    match s("by").as_str() {
        "upnp" | "natpmp" if !f["udp"].as_bool().unwrap_or(false) => format!(
            "Port {} forwarded by {} (TCP only: {}).",
            f["external_port"],
            s("by"),
            s("udp_error")
        ),
        "upnp" | "natpmp" => format!(
            "Port {} forwarded by {}, TCP and UDP.",
            f["external_port"],
            s("by")
        ),
        "wireguard" => format!(
            "Port {} forwarded by the WireGuard tunnel.",
            f["external_port"]
        ),
        "gluetun" => format!("Port {} taken from gluetun.", f["external_port"]),
        "off" => "Automatic port forwarding is off: forward it by hand.".into(),
        "pending" => "The router has not answered yet.".into(),
        _ if !s("refused").is_empty() => format!("Not forwarded: {}.", s("refused")),
        _ if !s("error").is_empty() => format!("Not forwarded: {}.", s("error")),
        _ => "Not forwarded.".into(),
    }
}

/// Integrity report: what the library has that it should not, and what it
/// fetched twice. Built by `obs::anomalies`, from the background invariant
/// pass (`workers::spawn_health_scan`) and live counters; a request never
/// walks the catalogue.
async fn get_health_anomalies(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    Json(crate::obs::anomalies(&state)).into_response()
}

// ---------------------------------------------------------------------------
// Fully ported
// ---------------------------------------------------------------------------

/// The route: `old_password` is optional. When it is there it must be the
/// current admin password, or nothing changes; a wrong one counts as a failed
/// login against the caller, in the limit the two login routes share, and a
/// blocked caller is refused before anything is checked. Left out, the change
/// is what it always was: the key is enough.
async fn post_password_route(
    State(state): State<AppState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let q = query.clone().unwrap_or_default();
    guard!(state, headers, q);
    let old = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("old_password")
                .and_then(|p| p.as_str())
                .map(str::to_string)
        });
    // A session cookie alone is not the key: it proves a login, and a login
    // changing the password must say the current one.
    if old.is_none() && !key_authorised(&state, &headers, &q) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "old_password is required with a session"})),
        )
            .into_response();
    }
    if let Some(old) = old {
        let who = crate::session::Caller::of(peer.ip());
        let throttle = &state.sessions.throttle;
        // Held until the result is counted.
        let Ok(_turn) = throttle.turn(who).await else {
            return crate::bootstrap::busy();
        };
        if let Some(left) = throttle.blocked_for(who) {
            return crate::bootstrap::too_many_attempts(left);
        }
        let hash = state.cfg().auth.password_hash.clone();
        match crate::session::verify_password(&old, &hash).await {
            Ok(true) => throttle.succeeded(who),
            Ok(false) => {
                throttle.failed(who);
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({"error": "the old password is wrong"})),
                )
                    .into_response();
            }
            Err(crate::session::Busy) => return crate::bootstrap::busy(),
        }
    }
    post_password(State(state), RawQuery(query), headers, body).await
}

/// Change the admin password. Same floor as first-run setup: eight characters.
async fn post_password(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let password = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("password")
                .and_then(|p| p.as_str())
                .map(str::to_string)
        })
        .unwrap_or_default();
    if password.chars().count() < 8 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "password must be at least 8 characters"})),
        )
            .into_response();
    }
    let Ok(hash) = bcrypt::hash(&password, bcrypt::DEFAULT_COST) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "cannot hash the password"})),
        )
            .into_response();
    };
    // 4.3 answered "ok" here and stored nothing, so the old password kept
    // working and the new one never did. Written the way setup writes it.
    let pairs = vec![(
        "password_hash".to_string(),
        crate::tomledit::quote_toml_key(&hash),
    )];
    if !edit_config(&state, move |doc| {
        crate::tomledit::set_toml_table(doc, "auth", &pairs)
    }) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "cannot write the config"})),
        )
            .into_response();
    }
    // Every cookie was opened with the old password. One that outlives the
    // change keeps whoever holds it in, for as long as it is used.
    state.sessions.revoke_all();
    tracing::info!("admin password changed");
    Json(serde_json::json!({"status": "ok"})).into_response()
}

/// The network mode form. The listen ports are validated first, so an empty
/// body reports the race port rather than a generic "bad request".
/// Refuse any non-empty `*bind_interface` in a request body where no socket
/// can be pinned (`netpin::DEVICE_PIN_SUPPORTED`): Windows, macOS. Written
/// and then ignored, it reads as "this engine is in the tunnel" while its
/// peers leave by the default route (maintainer's decision, 4.4: the option
/// is Linux-only). `supported` is a parameter so the refusal is testable on
/// the platform where it never fires.
fn interface_pin_allowed(supported: bool, body: &serde_json::Value) -> Result<(), String> {
    fn named(v: &serde_json::Value, out: &mut Vec<String>) {
        match v {
            serde_json::Value::Object(m) => {
                for (k, x) in m {
                    match x.as_str() {
                        Some(s)
                            if k.ends_with("bind_interface")
                                && !["", crate::config::NO_WAY_OUT].contains(&s.trim()) =>
                        {
                            out.push(s.trim().to_string())
                        }
                        _ => named(x, out),
                    }
                }
            }
            serde_json::Value::Array(a) => a.iter().for_each(|x| named(x, out)),
            _ => {}
        }
    }
    if supported {
        return Ok(());
    }
    let mut asked = Vec::new();
    named(body, &mut asked);
    match asked.first() {
        None => Ok(()),
        Some(i) => Err(format!(
            "bind_interface {i:?} refused: {}",
            typhon_engine::netpin::UNSUPPORTED
        )),
    }
}

async fn post_network_mode(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();

    // A save confirms the mode (`mode_unconfirmed` below): a body that cannot
    // be read must not pass for one that changes nothing.
    let mut parsed = match serde_json::from_str::<serde_json::Value>(&body) {
        Ok(v) if v.is_object() => v,
        _ => return bad_request("expected {mode, fields, extra_engines}"),
    };
    if let Err(e) = interface_pin_allowed(typhon_engine::netpin::DEVICE_PIN_SUPPORTED, &parsed) {
        return bad_request(&e);
    }
    // What is not sent keeps its current value. Every field used to default to
    // 0 / "" / false, so a client sending only the keys it changes (anything
    // but the tab, which sends them all) wiped the rest -- or was refused,
    // a race listen port of 0 being out of range.
    // `trusted_proxies` is written only when the client sends it: the file may
    // hold `[]` (trust no one), which a form that shows an empty box must not
    // turn into "key removed" by saving something else.
    let sent_trusted = parsed
        .get("fields")
        .and_then(|f| f.get("trusted_proxies"))
        .cloned();
    let mut merged = serde_json::to_value(network_fields(&cfg)).unwrap_or_default();
    if let (Some(m), Some(sent)) = (
        merged.as_object_mut(),
        parsed.get("fields").and_then(|f| f.as_object()),
    ) {
        for (k, v) in sent {
            if is_kept_secret(k, v) {
                continue;
            }
            if let (true, Some(sent)) = (PROXY_URL_KEYS.contains(&k.as_str()), v.as_str()) {
                let stored = m.get(k).and_then(|x| x.as_str()).unwrap_or_default();
                let url = unmask_proxy_url(sent, stored);
                m.insert(k.clone(), serde_json::Value::String(url));
                continue;
            }
            m.insert(k.clone(), v.clone());
        }
    }
    parsed["fields"] = merged;
    let race_port = parsed
        .get("fields")
        .and_then(|f| f.get("race_listen_port"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    if !(1..=65535).contains(&race_port) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":
                "the race listen port must be between 1 and 65535"})),
        )
            .into_response();
    }

    // Everything below used to be missing: this handler validated the race port
    // and answered {"status":"ok"} without touching the file. The panel reported
    // a saved network configuration that had never been written anywhere, which
    // is worse than refusing -- the operator walks away believing it took.
    let f = parsed.get("fields").cloned().unwrap_or_default();
    let num = |k: &str| f.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
    let txt = |k: &str| {
        f.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let flag = |k: &str| f.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
    let q = crate::tomledit::quote_toml_key;

    let hoard_port = f
        .get("hoard_listen_port")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    if !(1..=65535).contains(&hoard_port) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":
                "the hoard listen port must be between 1 and 65535"})),
        )
            .into_response();
    }
    // Two engines on one port is the failure this build already had once, from
    // the other direction: refuse it here rather than write it and find out at
    // the next boot, in a log nobody is reading.
    if race_port == hoard_port {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":
                "race and hoard cannot share a listen port"})),
        )
            .into_response();
    }

    // The mode the operator picked, stored as picked. Absent = the one in
    // force, so a client that never sent it keeps working.
    let mode = match parsed.get("mode").and_then(|v| v.as_str()).map(str::trim) {
        Some(m) if crate::netmode::MODES.contains(&m) => m.to_string(),
        None | Some("") => crate::netmode::current(&cfg).to_string(),
        Some(other) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": format!("unknown network mode {other:?}")})),
            )
                .into_response();
        }
    };
    let bad = |msg: String| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": msg})),
        )
            .into_response()
    };
    let proxied = mode == "socks5" || mode == "proxy_v2";
    // Refused with the reason on a host that cannot bring a tunnel up:
    // saved, every engine given a tunnel would be pinned to a device that
    // never appears.
    if mode == "wireguard" {
        if let Err(why) = crate::wgtunnel::support() {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({"error": why})),
            )
                .into_response();
        }
    }

    // Refused rather than written: SOCKS5 mode with no proxy host is direct
    // mode under another name, and the page would go on saying "proxied".
    let socks_host = txt("socks5_host").trim().to_string();
    if mode == "socks5" && socks_host.is_empty() {
        return bad("SOCKS5 mode needs the proxy host".into());
    }
    let socks_port = match num("socks5_port") {
        0 => 1080,
        p if (1..=65535).contains(&p) => p,
        _ => return bad("the SOCKS5 port must be between 1 and 65535".into()),
    };
    let announce_proxy = txt("announce_proxy").trim().to_string();
    if proxied && !announce_proxy.is_empty() && reqwest::Proxy::all(&announce_proxy).is_err() {
        return bad("the announce proxy is not a proxy URL (socks5h://user:pass@host:port)".into());
    }
    let announce_ip = txt("announce_ip").trim().to_string();
    if proxied && !announce_ip.is_empty() && announce_ip.parse::<std::net::IpAddr>().is_err() {
        return bad("the announced IP is not an IP address".into());
    }
    let (race_pv2, hoard_pv2) = (num("race_proxy_v2_port"), num("hoard_proxy_v2_port"));
    let mut trusted_list: Vec<String> = Vec::new();
    if mode == "proxy_v2" {
        for (name, p) in [("race", race_pv2), ("hoard", hoard_pv2)] {
            if !(0..=65535).contains(&p) {
                return bad(format!(
                    "the {name} PROXY-v2 port must be between 0 and 65535"
                ));
            }
            if p != 0 && (p == race_port || p == hoard_port) {
                return bad(format!("the {name} PROXY-v2 port is already a listen port"));
            }
        }
        if race_pv2 == 0 && hoard_pv2 == 0 {
            return bad("PROXY-v2 mode needs a PROXY-v2 port on at least one engine".into());
        }
        if race_pv2 != 0 && race_pv2 == hoard_pv2 {
            return bad("race and hoard cannot share a PROXY-v2 port".into());
        }
        // Checked here because the engine drops what it cannot parse: a typo
        // would leave the relay untrusted and every peer it sends refused.
        for s in f
            .get("proxy_v2_trusted_sources")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            let s = s.as_str().unwrap_or_default().trim();
            if s.is_empty() {
                continue;
            }
            if s.trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>()
                .is_err()
            {
                return bad(format!("trusted source {s:?} is not an IP address"));
            }
            trusted_list.push(q(s));
        }
    }
    let trusted = trusted_list.join(", ");
    // The `trusted_proxies` the form sent: Some(list) to write, an empty list
    // when the box was emptied (the key is removed, never written as `[]`).
    let mut trusted_proxies_write: Option<Vec<String>> = None;
    let mut trusted_proxies_drop = false;
    if mode == "proxy_v2" {
        if let Some(v) = &sent_trusted {
            let list: Vec<String> = v
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str())
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect();
            if list.is_empty() {
                trusted_proxies_drop = true;
            } else {
                if let Err(e) = typhon_engine::peer::proxy_protocol::parse_trusted_proxies(&list) {
                    return bad(e);
                }
                trusted_proxies_write = Some(list);
            }
        }
    }

    // What every mode writes, then what THIS mode owns. The keys of the other
    // modes are not carried along: they are removed below, which is what
    // "pick one, saving clears the others" has promised since 4.0 and what
    // the form never did -- it posted the old values back from hidden fields.
    let shared = |port: i64, iface: &str, pv2: i64| -> Vec<(String, String)> {
        let mut kv: Vec<(String, String)> = vec![
            ("listen_port".into(), port.to_string()),
            ("bind_interface".into(), q(iface)),
            ("enable_ipv6".into(), flag("enable_ipv6").to_string()),
        ];
        if proxied {
            kv.push(("socks5_outbound_host".into(), q(&socks_host)));
            kv.push(("socks5_outbound_port".into(), socks_port.to_string()));
            kv.push(("socks5_outbound_user".into(), q(&txt("socks5_user"))));
            kv.push(("socks5_outbound_pass".into(), q(&txt("socks5_pass"))));
            kv.push(("announce_proxy".into(), q(&announce_proxy)));
            kv.push(("announce_ip".into(), q(&announce_ip)));
        }
        if mode == "proxy_v2" {
            kv.push(("listen_port_proxy_v2".into(), pv2.to_string()));
            kv.push((
                "listen_addr_proxy_v2".into(),
                q(txt("proxy_v2_listen_addr").trim()),
            ));
            kv.push(("proxy_v2_trusted_sources".into(), format!("[{trusted}]")));
            if let Some(list) = &trusted_proxies_write {
                let items: Vec<String> = list.iter().map(|x| q(x)).collect();
                kv.push(("trusted_proxies".into(), format!("[{}]", items.join(", "))));
            }
        }
        kv
    };

    let mut race_kv = shared(race_port, &txt("race_bind_interface"), race_pv2);
    let mut hoard_kv = shared(hoard_port, &txt("hoard_bind_interface"), hoard_pv2);
    // Gluetun forwards one port, so it belongs to one engine. The other must be
    // written as OFF, or switching the choice would leave both following it.
    if mode == "gluetun" {
        let gl_engine = txt("gluetun_port_engine");
        for (name, kv) in [("race", &mut race_kv), ("hoard", &mut hoard_kv)] {
            let mine = gl_engine == name;
            kv.push((
                "gluetun_port_forward".into(),
                (mine && flag("gluetun_port_forward")).to_string(),
            ));
            kv.push(("gluetun_url".into(), q(&txt("gluetun_url"))));
            kv.push(("gluetun_api_key".into(), q(&txt("gluetun_api_key"))));
        }
    }
    let mut cleared = crate::netmode::cleared_keys(&mode);
    if trusted_proxies_drop {
        cleared.push("trusted_proxies");
    }

    let extras: Vec<serde_json::Value> = parsed
        .get("extra_engines")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    // Refused like the race and hoard ports, before anything is written. 4.3
    // skipped an out-of-range port in silence and answered 200, old value kept.
    for e in &extras {
        if let Some(p) = e.get("listen_port").and_then(|v| v.as_i64()) {
            if !(1..=65535).contains(&p) {
                let id = e.get("id").and_then(|v| v.as_str()).unwrap_or("?");
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": format!("the {id} listen port must be between 1 and 65535")})),
                )
                    .into_response();
            }
        }
    }

    // Every local extra engine, whether or not the form listed it: an override
    // of a cleared key in its own block would otherwise outlive the mode.
    let extra_ids: Vec<String> = cfg
        .local_engines()
        .into_iter()
        .map(|e| e.id)
        .filter(|id| id != "race" && id != "hoard")
        .collect();
    let mode_value = q(&mode);
    let ok = edit_config(&state, |doc| {
        let mut out = crate::tomledit::set_toml_table(doc, "race", &race_kv)?;
        out = crate::tomledit::set_toml_table(&out, "hoard", &hoard_kv)?;
        for key in &cleared {
            for section in ["race", "hoard"] {
                out = crate::tomledit::delete_toml_key(&out, section, key);
            }
            for id in &extra_ids {
                out = crate::config::drop_engine_key(&out, id, key);
            }
        }
        out = crate::tomledit::set_toml_table(
            &out,
            "network",
            &[("mode".to_string(), mode_value.clone())],
        )?;
        // Saving the tab, direct mode included, is the confirmation.
        out = crate::tomledit::delete_toml_key(&out, "network", "mode_unconfirmed");
        for e in &extras {
            let Some(id) = e.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            if let Some(p) = e.get("listen_port").and_then(|v| v.as_i64()) {
                if (1..=65535).contains(&p) {
                    if let Some(next) = crate::tomledit::set_agent_session_key(
                        &out,
                        id,
                        "listen_port",
                        &p.to_string(),
                    ) {
                        out = next;
                    }
                }
            }
            // The stand-in for a way out that cannot be read is sent back by a
            // save that changed something else: it is nobody's choice.
            if let Some(i) = e
                .get("bind_interface")
                .and_then(|v| v.as_str())
                .filter(|i| i.trim() != crate::config::NO_WAY_OUT)
            {
                if let Some(next) =
                    crate::tomledit::set_agent_session_key(&out, id, "bind_interface", &q(i))
                {
                    out = next;
                }
            }
        }
        Ok(out)
    });
    if !ok {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "the config could not be written"})),
        )
            .into_response();
    }
    // Engines read their network once, at boot, so a restart is needed exactly
    // when the file now asks a running engine for something it does not have.
    // It said `true` for every save, including one that changed nothing.
    let now = state.cfg();
    let running: Vec<(String, crate::config::Session)> = state
        .engines
        .engines()
        .iter()
        .map(|e| (e.id.clone(), e.session.clone()))
        .collect();
    // A listen port that is the only change is moved on the running listener,
    // as `POST /api/engines/:id/listen-port` does; the rest waits for a restart.
    let mut applied_live: Vec<serde_json::Value> = Vec::new();
    let mut port_applied: Vec<String> = Vec::new();
    let mut live_warnings: Vec<String> = Vec::new();
    for wanted in now.local_engines() {
        let Some(eng) = state.engines.get(&wanted.id) else {
            continue;
        };
        let was = eng.manager.listen_port_now(eng.listen_port);
        let new = wanted.session.listen_port;
        let mut base = eng.session.clone();
        base.listen_port = new;
        if new == 0
            || !eng.listening.load(std::sync::atomic::Ordering::Relaxed)
            || !crate::netmode::same_apart_from_port(&base, &wanted.session)
            || eng.session.listen_port == new && was == new
            || forwarded_port_owner(&state, &wanted.id).is_some()
            || eng.session.gluetun_port_forward
        {
            continue;
        }
        if was == new {
            // Moved by an earlier save: the file now says what the listener does.
            port_applied.push(wanted.id.clone());
            continue;
        }
        if let Some(other) = state
            .engines
            .engines()
            .iter()
            .find(|o| o.id != wanted.id && o.manager.listen_port_now(o.listen_port) == new)
        {
            live_warnings.push(format!(
                "{}: port {new} is {}'s listen port, restart to apply it",
                wanted.id, other.id
            ));
            continue;
        }
        match eng.manager.rebind_listener(new).await {
            Ok(port) => {
                port_applied.push(wanted.id.clone());
                applied_live.push(serde_json::json!({"engine": wanted.id, "port": port}));
            }
            Err(e) => live_warnings.push(format!(
                "{}: the listen port could not be moved live ({e}), restart to apply it",
                wanted.id
            )),
        }
    }
    // The mode also decides which engines the kill switch keeps off the
    // network, which is settled at boot too.
    let restart_required =
        crate::netmode::restart_required_ignoring_port(&now, &running, &port_applied)
            || crate::killswitch::blocking_changed(&now, &state.engines);
    state.restart_wait.set("network", restart_required);
    if !restart_required {
        // It looked at the kill switch too.
        state.restart_wait.set("egress", false);
    }
    let mut warnings = crate::netmode::warnings(&now, &|id: &str| engine_lists_udp(&state, id));
    warnings.extend(live_warnings);
    // Another mode switches the tunnels off now, not at the next boot: the
    // engines pinned to them stop reaching anybody until the restart this
    // save asks for, and never fall back to the host's route meanwhile.
    let tunnels_down = if mode != "wireguard" && !state.engines.wireguard().all().is_empty() {
        state.engines.wireguard_down().await
    } else {
        0
    };
    tracing::info!(mode = %mode, restart_required, tunnels_down, "network mode saved");
    Json(serde_json::json!({
        "status": "ok",
        "mode": mode,
        "restart_required": restart_required,
        "applied_live": applied_live,
        "warnings": warnings,
        "tunnels_down": tunnels_down,
    }))
    .into_response()
}

// Until 4.4, `POST /api/arr-cleanup/execute` answered `{"removed":0}` without
// looking at anything, and `POST /api/race/settings` echoed the config while
// dropping the body. No screen called either; both are gone. The arr-cleanup
// scan and the race settings GET stay as reads. Race settings are written
// with `POST /api/settings`, which persists them.

/// The `setPreferences` keys that change something. Everything else answers
/// 200 and does nothing (see docs/API.md).
const QBIT_PREFERENCES_APPLIED: &[&str] = &[
    "max_ratio_enabled",
    "max_ratio",
    "max_seeding_time_enabled",
    "max_seeding_time",
    "max_inactive_seeding_time_enabled",
    "max_inactive_seeding_time",
    "max_ratio_act",
    "lsd",
    "up_limit",
    "dl_limit",
    "dht",
    "pex",
    "save_path",
    "max_active_downloads",
    "max_uploads",
    "max_uploads_per_torrent",
    "max_active_uploads",
    "max_active_torrents",
    "dont_count_slow_torrents",
    "slow_torrent_dl_rate_threshold",
    "slow_torrent_ul_rate_threshold",
    "slow_torrent_inactive_timer",
];

/// Where a qBittorrent client said adds land when neither a category nor a
/// `savepath` says otherwise (`setPreferences` `save_path`). In the store:
/// it is a client's setting, not the operator's file.
const QBIT_SAVE_PATH_KEY: &str = "qbit_default_save_path";

// ---------------------------------------------------------------------------
// qBittorrent routes 4.3 answered 404 to
// ---------------------------------------------------------------------------

static QBIT_SYNC_RID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Set one session key of one local engine in the config file: the
/// `[race]`/`[hoard]` section, or the session of an `[[engine]]` block.
fn write_engine_key(
    state: &AppState,
    engine_id: &str,
    key: &str,
    literal: &str,
) -> Result<(), String> {
    let kv = [(key.to_string(), literal.to_string())];
    let ok = edit_config(state, |doc| {
        if engine_id == "race" || engine_id == "hoard" {
            return crate::tomledit::set_toml_table(doc, engine_id, &kv);
        }
        crate::tomledit::set_agent_session_key(doc, engine_id, key, literal)
            .ok_or_else(|| format!("no [[engine]] block for {engine_id}"))
    });
    if ok {
        Ok(())
    } else {
        Err("the config could not be written".into())
    }
}

/// Every engine holding a copy of `hash`, with that copy.
///
/// A torrent can sit in more than one engine at a time, and a bulk action from a
/// qBittorrent client names hashes only -- never an engine. So the action has to
/// reach every copy, the way `apply_pause_everywhere` already does for pause.
fn copies_of(
    state: &AppState,
    hash: &str,
) -> Vec<(
    String,
    std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
)> {
    let ids: Vec<String> = state
        .engines
        .engines()
        .iter()
        .map(|e| e.id.clone())
        .collect();
    ids.into_iter()
        .filter_map(|id| find_copy(state, &id, hash).map(|t| (id, t)))
        .collect()
}

/// The hashes of a qBittorrent bulk form, resolved against the store.
///
/// Resolved inside the lock and acted on outside it: rechecking or announcing
/// touches engines and sockets, and holding the database across that would
/// serialise every other request behind one bulk call.
fn resolved_hashes(state: &AppState, form: &Fields) -> Vec<String> {
    let hashes = qbit_hashes(state, form);
    let store = state.store.lock().unwrap();
    hashes
        .into_iter()
        .filter_map(|prefix| store.resolve_hash(&prefix))
        .collect()
}

/// Cancel a job. 409, not 404: the id may be well-formed and simply finished,
/// and a client retrying a 404 forever is worse than one told it conflicts.
async fn delete_job(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let _ = cfg;

    // 4.3 answered ok and cancelled nothing. A queued job is cancelled; a
    // running graduation stops between two files and is rolled back; other
    // running jobs cannot be interrupted safely (a move is half on each side
    // until it ends) and are refused.
    let kind = {
        let store = state.store.lock().unwrap();
        store.job(&id).map(|j| (j.kind, j.state))
    };
    let Some((kind, job_state)) = kind else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("no such job {id}")})),
        )
            .into_response();
    };
    if job_state == "running" && kind != "graduate" && kind != "tracker_rehost" {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "a running move cannot be interrupted safely; it will finish"})),
        )
            .into_response();
    }
    // `waiting` is a move to a node waiting for the far side: cancelling it
    // keeps the local copy, and the node keeps the one it received.
    if job_state != "queued" && job_state != "running" && job_state != "waiting" {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": format!("the job is already {job_state}")})),
        )
            .into_response();
    }
    let before = state.store.lock().unwrap().cancel_job(&id);
    let status = if before.as_deref() == Some("running") {
        "cancelling"
    } else {
        "cancelled"
    };
    Json(serde_json::json!({"status": status})).into_response()
}

/// Change only one engine's interface. Proxy, DNS and kill-switch policy stay intact.
async fn post_engine_network(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Change {
        bind_interface: String,
    }
    let Ok(change) = serde_json::from_str::<Change>(&body) else {
        return bad_request("expected bind_interface only");
    };
    let iface = change.bind_interface.trim();
    if iface.len() > 15
        || !iface
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-.:".contains(c))
    {
        return bad_request("invalid interface name");
    }
    if let Err(e) = interface_pin_allowed(
        typhon_engine::netpin::DEVICE_PIN_SUPPORTED,
        &serde_json::json!({"bind_interface": iface}),
    ) {
        return bad_request(&e);
    }
    let Some(engine) = state.engines.get(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"no such engine"})),
        )
            .into_response();
    };
    if !iface.is_empty() {
        let known: Vec<String> = interfaces()
            .iter()
            .filter_map(|i| i.get("name").and_then(|n| n.as_str()).map(String::from))
            .collect();
        if !known.iter().any(|n| n == iface) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!("no interface named {iface} is up"),
                    "interfaces": known,
                })),
            )
                .into_response();
        }
    }
    let literal = match crate::tomledit::toml_scalar(&serde_json::json!(iface)) {
        Ok(v) => v,
        Err(e) => return bad_request(&e),
    };
    if let Err(e) = write_engine_key(&state, &id, "bind_interface", &literal) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error":e})),
        )
            .into_response();
    }
    let restart_required = engine.bind_interface != iface;
    if restart_required {
        state.restart_wait.add("network");
    }
    Json(serde_json::json!({"restart_required": restart_required})).into_response()
}

/// Declare one more engine on THIS node.
///
/// Writes a `[[agent]]` block and asks for a restart: engines are built once,
/// at boot, from the config. Nothing is started here.
///
/// The port check is the point. `connect` used to hand every engine that was
/// not race the hoard session, so two engines quietly shared one socket; that
/// is fixed, but a form that lets the operator ASK for the same port would
/// reproduce it by another road, and the failure would again be silent.
async fn post_engine_create(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    if let Err(e) = interface_pin_allowed(typhon_engine::netpin::DEVICE_PIN_SUPPORTED, &v) {
        return bad_request(&e);
    }
    let id = v
        .get("id")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    let role = v
        .get("role")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    let i2p_sam = v
        .get("i2p_sam")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if !i2p_sam.is_empty() {
        if let Err(e) = typhon_engine::i2p::endpoint(i2p_sam) {
            return bad_request(&e);
        }
        if !v
            .get("bind_interface")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .is_empty()
        {
            return bad_request("I2P SAM and bind_interface cannot be combined");
        }
    }
    let port = v.get("listen_port").and_then(|x| x.as_i64()).unwrap_or(0);
    let iface = v
        .get("bind_interface")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();

    let bad = |m: &str| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": m})),
        )
            .into_response()
    };
    // An id becomes a directory name under the config dir, and a TOML key.
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return bad("id must be non-empty and only letters, digits, - or _");
    }
    if role != "race" && role != "hoard" {
        return bad("role must be \"race\" or \"hoard\"");
    }
    if !(1..=65535).contains(&port) {
        return bad("listen_port is required");
    }

    for e in state.engines.engines() {
        if e.id == id {
            return bad("an engine with that id already exists");
        }
        if e.listen_port as i64 == port {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": format!("port {port} is already taken by engine {}", e.id)
                })),
            )
                .into_response();
        }
    }

    // An interface that is not up binds nothing, and the engine says nothing:
    // measured on this build, `bind_interface = "wg9"` with no such device
    // logged "session started, listen=0.0.0.0:16379" and "on the network,
    // announcing" while `ss` showed no listener at all. That failure mode is
    // invisible in production -- an engine that seeds nothing while claiming to
    // be online -- so the declaration is refused here instead.
    if !iface.is_empty() {
        let known: Vec<String> = interfaces()
            .iter()
            .filter_map(|i| i.get("name").and_then(|n| n.as_str()).map(String::from))
            .collect();
        if !known.iter().any(|n| n == &iface) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!("no interface named {iface} is up"),
                    "interfaces": known,
                })),
            )
                .into_response();
        }
    }

    let mut session: Vec<(String, String)> = vec![("listen_port".into(), port.to_string())];
    if !i2p_sam.is_empty() {
        session.push(("i2p_sam".into(), crate::tomledit::quote_toml_key(i2p_sam)));
    }
    if !iface.is_empty() {
        session.push((
            "bind_interface".into(),
            crate::tomledit::quote_toml_key(&iface),
        ));
    }
    let ok = edit_config(&state, |doc| {
        Ok(crate::tomledit::append_agent_block(
            doc, &id, &role, &session,
        ))
    });
    if !ok {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "the config could not be written"})),
        )
            .into_response();
    }
    state.restart_wait.add(format!("engine.{id}"));
    Json(serde_json::json!({"status": "ok", "id": id, "restart_required": true})).into_response()
}

/// Removing an engine is NOT idempotent: an unknown one is 404.
///
/// `race` and `hoard` are refused: they come from the `[race]` and `[hoard]`
/// sections that every install has, not from a block that can be dropped, and
/// deleting one would leave a node that cannot describe its own tiers.
///
/// The data is left where it is. An engine declaration is not its catalogue.
async fn delete_engine(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    if id == "race" || id == "hoard" {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "race and hoard cannot be removed"})),
        )
            .into_response();
    }
    // An engine that still holds torrents is not removed: 4.3 removed its
    // section and left it seeding until the next restart, after which its
    // torrents had a store row and no engine at all. Move or remove them
    // first; an empty engine only keeps its listener until the restart.
    let held = state.engines.get(&id).map(|e| e.manager.len()).unwrap_or(0);
    if held > 0 {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": format!("{id} still holds {held} torrent(s): move them to another engine or remove them first")})),
        )
            .into_response();
    }
    let mut found = false;
    let ok = edit_config(&state, |doc| {
        match crate::tomledit::delete_agent_block(doc, &id) {
            Some(edited) => {
                found = true;
                Ok(edited)
            }
            None => Err("unknown engine".to_string()),
        }
    });
    if !found || !ok {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "unknown engine"})),
        )
            .into_response();
    }
    state.restart_wait.engine_removed(&id);
    Json(serde_json::json!({"status": "ok", "restart_required": true})).into_response()
}

/// Remove a stored provider file, echoing its name.
///
/// An engine still assigned to it keeps the assignment and does not come up
/// at the next boot (its tunnel fails, the engine reaches nobody) until
/// another file is chosen: the page says so before asking.
async fn delete_wireguard_config(
    State(state): State<AppState>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let cfg = state.cfg();
    let dir = crate::wgtunnel::conf_dir(&cfg.daemon.data_dir);
    match crate::wgtunnel::delete_conf(&dir, &name) {
        Ok(true) => {
            tracing::info!(file = %name, "wireguard: provider file removed");
            Json(serde_json::json!({"removed": name})).into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("no file {name:?}")})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e})),
        )
            .into_response(),
    }
}

/// What a "Move to category" would do, without doing it.
///
/// `?category=` names the target; `?engine=` the copy (default: the first
/// found). `kind` is relabel, move_data or graduate, and the plan says how
/// many bytes are copied rather than renamed, and which files would lose a
/// hardlink -- the numbers the UI needs to ask before it acts.
async fn move_preview(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let category = query_param(&query, "category").unwrap_or_default();
    if category.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "category required"})),
        )
            .into_response();
    }
    let hash = info_hash.to_lowercase();
    let engine = {
        let want = engine_param(&query, "");
        if want.is_empty() {
            match find_torrent(&state, &hash) {
                Some((e, _)) => e,
                None => return not_found(),
            }
        } else {
            want
        }
    };
    match category_change(&state, &engine, &hash, &category) {
        Err(r) => r,
        Ok(CategoryChange::Relabel) => Json(serde_json::json!({
            "kind": "relabel", "engine": engine, "target_engine": engine,
        }))
        .into_response(),
        Ok(CategoryChange::Move { plan, .. }) => Json(serde_json::json!({
            "kind": "move_data", "engine": engine, "target_engine": engine, "plan": plan.summary(),
        }))
        .into_response(),
        Ok(CategoryChange::Graduate { to, plan, .. }) => Json(serde_json::json!({
            "kind": "graduate", "engine": engine, "target_engine": to, "plan": plan.summary(),
        }))
        .into_response(),
    }
}

/// Race lifecycle events, by time window or by torrent.
///
/// Two shapes on purpose, both inherited from 3.x:
///  * no bench database at all answers `[]`, because there is nothing to say;
///  * a database with no rows in the window answers `null`, because Go
///    marshals the nil slice its query returns rather than an empty one.
///
/// They look interchangeable and are not -- the chart branches on it.
async fn get_race_events(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);

    let Some(bench) = state.bench.as_ref() else {
        return Json(serde_json::json!([])).into_response();
    };
    let db = match bench.lock() {
        Ok(db) => db,
        Err(e) => e.into_inner(),
    };

    let rows = if let Some(ih) = query_param(&query, "info_hash").filter(|v| !v.is_empty()) {
        db.events_for(&ih)
    } else {
        // Go parses these with ParseFloat and ignores the error, so anything
        // unparseable lands on 0 and then on the default window.
        let f = |k: &str| {
            query_param(&query, k)
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.0)
        };
        let mut end = f("end");
        if end == 0.0 {
            end = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as f64)
                .unwrap_or(0.0);
        }
        let mut start = f("start");
        if start == 0.0 {
            start = end - 86400.0; // the last day, as in 3.x
        }
        db.events_in_range(start, end)
    };

    match rows {
        // An empty result is `null`, not `[]`. See the note above.
        Ok(rows) if rows.is_empty() => Json(serde_json::Value::Null).into_response(),
        Ok(rows) => Json(rows).into_response(),
        Err(_) => Json(serde_json::Value::Null).into_response(),
    }
}

/// Recorded snapshots of one race torrent. null when none were taken.
async fn race_snapshots(
    State(state): State<AppState>,
    Path(info_hash): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    // The snapshots the timeline draws (`/api/race/timeline/:hash`), alone.
    let snaps = state.bench.as_ref().and_then(|bench| {
        let db = bench.lock().unwrap_or_else(|e| e.into_inner());
        db.snapshots_for(&info_hash.to_lowercase()).ok()
    });
    match snaps {
        Some(v) if !v.is_empty() => Json(v).into_response(),
        _ => Json(serde_json::Value::Null).into_response(),
    }
}

// ---------------------------------------------------------------------------
// Rescue mode
// ---------------------------------------------------------------------------
//
// When the store will not open, the daemon does NOT die quietly. It serves a
// deliberately tiny surface: enough to say what is wrong, offer the one button
// that fixes it, and restart afterwards. Nothing else is routed, because
// nothing else can work without a store -- and a half-working API is how an
// operator ends up believing their library is fine.
//
// The status is readable WITHOUT credentials on purpose: the browser has to be
// able to render the explanation before it can offer a login box, and on an
// instance whose database will not open there may be no way to authenticate
// at all.

/// What the rescue router knows about the problem.
#[derive(Clone)]
pub struct RescueState {
    pub diagnosis: crate::walrepair::Diagnosis,
    pub config_path: std::path::PathBuf,
}

fn rescue_status_json(state: &RescueState) -> serde_json::Value {
    let d = &state.diagnosis;
    serde_json::json!({
        "needed": d.needs_repair(),
        // The name only: this answer is open to anyone who reaches the port,
        // and where the store lives is for the person with the key.
        "targets": [{"name": "store"}],
        "on_network": d.on_network,
        "in_wal": d.in_wal,
        // A hot -wal is the one case the two-byte rewrite must refuse: the
        // sidecar holds committed transactions that are not in the database
        // yet, and the header change would drop them. It has to be
        // checkpointed on a filesystem that can lock it first.
        "hot_wal": d.hot_wal,
        "ran": false,
        "repaired": false,
        "results": serde_json::Value::Null,
    })
}

async fn rescue_status(State(state): State<RescueState>) -> Response {
    Json(rescue_status_json(&state)).into_response()
}

/// `GET /api/setup` in rescue mode: the same explanation, plus the flag the
/// interface opens its repair screen on. The normal `/api/setup` says `false`
/// there; only a daemon that could not open its store says `true`.
async fn rescue_setup(State(state): State<RescueState>) -> Response {
    let mut json = rescue_status_json(&state);
    json["store_repair"] = serde_json::Value::Bool(true);
    Json(json).into_response()
}

/// The key of the config file, in `X-Api-Key`. The store is not open in rescue
/// mode, so the file is the one place the key is kept; it is read per request
/// so a key rotated by hand is the one that counts. No key in the file, or a
/// file that cannot be read, opens nothing. The header only: no address.
fn rescue_authorised(state: &RescueState, headers: &HeaderMap) -> bool {
    let Ok(cfg) = Config::load(&state.config_path) else {
        return false;
    };
    let expected = cfg.daemon.api_key;
    let provided = headers
        .get("X-Api-Key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    crate::config::api_key_usable(&expected)
        && !provided.is_empty()
        && constant_time_eq(provided.as_bytes(), expected.as_bytes())
}

async fn rescue_repair(State(state): State<RescueState>, headers: HeaderMap) -> Response {
    if !rescue_authorised(&state, &headers) {
        return unauthorised();
    }
    let d = &state.diagnosis;
    if !d.needs_repair() {
        return rescue_status(State(state.clone())).await;
    }
    let path = std::path::Path::new(&d.path);

    // Back up FIRST. A repair that cannot be undone is not a repair, and 3.x
    // refuses the whole operation rather than touch a database it could not
    // copy.
    let backup = match crate::walrepair::backup(path) {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error":
                    format!("could not back the database up, so nothing was changed: {e}")})),
            )
                .into_response()
        }
    };

    match crate::walrepair::convert(path) {
        Ok(method) => Json(serde_json::json!({
            "ran": true,
            "repaired": true,
            "results": [{"name": "store", "backup": backup, "method": method}],
        }))
        .into_response(),
        // A hot log that would not checkpoint is the one refusal, and it is a
        // conflict rather than a server fault: the caller has to move the file
        // to a filesystem that can lock it, not retry here.
        Err(e) => (
            if d.hot_wal {
                StatusCode::CONFLICT
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            },
            Json(serde_json::json!({
                "ran": true,
                "repaired": false,
                "results": [{"name": "store", "backup": backup, "error": e}],
            })),
        )
            .into_response(),
    }
}

async fn rescue_restart(State(state): State<RescueState>, headers: HeaderMap) -> Response {
    if !rescue_authorised(&state, &headers) {
        return unauthorised();
    }
    // Rescue mode runs no engine: nothing to flush, but the exit code must
    // still read as "bring me back" to systemd.
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        crate::shutdown::exit_for_restart();
    });
    Json(serde_json::json!({"status": "restarting"})).into_response()
}

/// The rescue surface: the v5 page, which draws the repair screen, and what it
/// asks. The two routes that act (repair and restart) want the key of the
/// config file; the rest only explain.
pub fn rescue_router(state: RescueState) -> Router {
    Router::new()
        .route("/health", get(|| async { "ok" }))
        .route(
            "/",
            get(|| async { "hydra: the store could not be opened" }),
        )
        .route("/v5", get(crate::web_v5::to_index))
        .route("/v5/", get(crate::web_v5::index))
        .route("/v5/*path", get(crate::web_v5::file))
        // The page opens the repair screen on the `rescue` phase, and knows a
        // restarted daemon by its uptime.
        .route(
            "/api/startup",
            get(|| async { Json(crate::startup::snapshot()) }),
        )
        .route("/api/setup", get(rescue_setup))
        .route("/api/store/repair", get(rescue_status).post(rescue_repair))
        .route("/api/settings/restart", axum::routing::post(rescue_restart))
        .with_state(state)
}

/// Liveness, and where the interface reads its own version from.
///
/// Public, like 3.x: it is what a probe hits, and it must answer before the
/// operator has a key. The port left it out of the main router entirely -- only
/// the rescue surface had one -- so `/health` 404'd, and the page that fills
/// both version labels from it silently left the header blank and the footer on
/// its hardcoded placeholder.
///
/// It answered a constant `healthy` until 4.4. Now it looks: the store must
/// answer a query and at least one engine must be on the network, or it is
/// 503 `unhealthy`; an engine without a listener or held by `start_paused`
/// makes it `degraded` (still 200). See `obs::health`. While the catalogue
/// loads, the startup gate answers 200 `starting` instead.
async fn get_health(State(state): State<AppState>) -> Response {
    crate::obs::refresh_store(&state).await;
    let (ok, body) = crate::obs::health(&state);
    let code = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (code, Json(body)).into_response()
}

/// `/health` as the router serves it. `[daemon] health_detail_requires_key`
/// (on by default) keeps the detail -- engines, store, problems, uptime --
/// for a caller with the key; any other caller gets the status word and the
/// version (what a probe and `install.sh` read), with the same status code.
async fn get_health_gated(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    if state.cfg().daemon.health_detail_needs_key() && !authorised(&state, &headers, &query) {
        crate::obs::refresh_store(&state).await;
        let (ok, body) = crate::obs::health(&state);
        let code = if ok {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        };
        return (
            code,
            Json(serde_json::json!({"status": body["status"], "version": body["version"]})),
        )
            .into_response();
    }
    get_health(State(state)).await
}

/// `/metrics` as the router serves it: it wants the key like the rest of
/// the API (`X-Api-Key`; `?apikey=` for a scraper that cannot set a header,
/// with `[daemon] api_key_in_query`).
async fn get_metrics_gated(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    if state.cfg().daemon.metrics_needs_key() {
        guard!(state, headers, query);
    }
    crate::bootstrap::metrics(State(state)).await
}

/// An engine selector to a concrete engine ID.
///
/// ⭐⭐ BY ID ONLY, and that is a measured decision rather than a shortcut.
/// `Config::local_engines` unconditionally pushes an engine called `race` and
/// one called `hoard` before reading any `[[engine]]` block -- both sections are
/// `#[serde(default)]`, so they exist even in a config that never mentions
/// them. The two IDs are therefore ALWAYS taken, which means the deprecated
/// `/api/race/...` spelling already resolves as an ID and needs no role
/// fallback to keep working.
///
/// Resolving a role here would only add a way for one engine to answer under
/// another's name: with `engine_id = "vpn1"`, `role = "race"`, a role fallback
/// would make `/api/race/torrents` return vpn1 on some installs and the stock
/// race engine on others, depending on nothing the caller can see. An ID is
/// what the caller asked for, so an ID is what is looked up.
///
/// The role keeps the two jobs it actually has -- picking the fleet profile in
/// `profile_for_role`, and choosing `Mode::Race` / `Mode::Hoard` for the
/// announcer. Neither is a name.
fn resolve_engine(state: &AppState, sel: &str) -> Option<String> {
    state.engines.get(sel).map(|e| e.id.clone())
}

/// Every torrent held by one engine, addressed BY ID.
///
/// ⚠⚠ Nested under `/api/engines/:id/`, NOT `/api/:engine/`. A bare first
/// segment would have been shorter and is a trap: 39 names are already taken by
/// literal routes at that position -- `stats`, `settings`, `torrents`, `jobs`,
/// `nodes`, `import`, `dedup`, `network`, `store`, `logs`, `events`... `matchit`
/// gives a literal segment priority over a parameter, so an engine called
/// `stats` would be shadowed by `/api/stats/...` and unreachable. No error, no
/// log, and nothing in the config to warn the operator that its name was one of
/// thirty-nine reserved words.
///
/// Nesting costs one segment and the set of legal engine IDs stops depending on
/// the rest of the route table.
///
/// ⭐ Replaces `/api/race/torrents` and `/api/hoard/torrents`, which passed the
/// ROLE straight into `engine_rows`, whose parameter is an engine ID. An engine
/// called `vpn1` with `role = "race"` was therefore absent from
/// `/api/race/torrents`: `state.engines.get("race")` missed, `engine_rows`
/// returned `Vec::new()`, and the caller got an empty list -- no error, no log,
/// nothing to notice. cf the three sibling faults found on 2026-09-09.
async fn get_engine_torrents(
    State(state): State<AppState>,
    axum::extract::Path(engine): axum::extract::Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let id = match engine_or_refusal(&state, &engine) {
        Ok(id) => id,
        Err(refusal) => return refusal,
    };
    Json(list_rows(&state, &id, &query).await).into_response()
}

// ---------------------------------------------------------------------------
// Engine-addressed routes -- `/api/engines/:id/...`
//
// ⭐⭐ Why these exist. The stock routes spell the engine into the path:
// `/api/race/torrents`, `/api/hoard/pause-all`. That works for the two engines
// every install has and for NOTHING ELSE -- there was simply no URL that named
// a third engine. An operator running `vpn1`, `vpn2`, `vpn3` could list the
// catalogue, and could not list ONE tunnel's share of it, pause one tunnel, or
// bulk-act on one tunnel. The multi-VPN model was reachable from the config and
// not from the API.
//
// These routes are additive: the stock spellings keep working unchanged, which
// is what keeps `docs/API.md` honest and the front end untouched. They resolve
// `:id` through `resolve_engine`, so an engine that does not exist is a 404
// instead of an empty answer that reads like "this engine holds nothing".
// ---------------------------------------------------------------------------

/// An engine selector resolved to an ID, or the refusal to send back.
///
/// The message names the engine on purpose: a bare 404 on
/// `/api/engines/vpn1/page` is indistinguishable from "that page does not
/// exist", and an operator who mistyped a tunnel name would have nothing to go
/// on. Same wording as `engine_pause_bulk`, which got there first.
// The error is an axum Response returned as it is; boxing it would touch every caller.
#[allow(clippy::result_large_err)]
fn engine_or_refusal(state: &AppState, sel: &str) -> Result<String, Response> {
    resolve_engine(state, sel).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("no engine named {sel} on this node")})),
        )
            .into_response()
    })
}

/// The paged listing of one engine, addressed by ID.
async fn get_engine_page_by_id(
    State(state): State<AppState>,
    axum::extract::Path(sel): axum::extract::Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let id = match engine_or_refusal(&state, &sel) {
        Ok(id) => id,
        Err(refusal) => return refusal,
    };
    get_engine_page(&state, &id, &query).await
}

/// The pinned hashes of one engine, addressed by ID.
async fn get_engine_pinned_by_id(
    State(state): State<AppState>,
    axum::extract::Path(sel): axum::extract::Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let id = match engine_or_refusal(&state, &sel) {
        Ok(id) => id,
        Err(refusal) => return refusal,
    };
    let pinned = {
        let store = state.store.read().unwrap();
        store.pinned(&id).unwrap_or_default()
    };
    Json(serde_json::json!({"pinned": pinned})).into_response()
}

/// Pause every torrent of one engine, addressed by ID.
async fn engine_pause_all_by_id(
    State(state): State<AppState>,
    axum::extract::Path(sel): axum::extract::Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let id = match engine_or_refusal(&state, &sel) {
        Ok(id) => id,
        Err(refusal) => return refusal,
    };
    pause_all(&state, &id, true).await
}

/// Resume every torrent of one engine, addressed by ID.
async fn engine_resume_all_by_id(
    State(state): State<AppState>,
    axum::extract::Path(sel): axum::extract::Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let id = match engine_or_refusal(&state, &sel) {
        Ok(id) => id,
        Err(refusal) => return refusal,
    };
    pause_all(&state, &id, false).await
}

/// A bulk action within one engine, addressed by ID.
async fn engine_bulk_by_id(
    State(state): State<AppState>,
    axum::extract::Path(sel): axum::extract::Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let id = match engine_or_refusal(&state, &sel) {
        Ok(id) => id,
        Err(refusal) => return refusal,
    };
    bulk_action(&state, &id, &body).await
}

/// Rebind any engine's listen port, addressed by ID.
async fn engine_listen_port_by_id(
    State(state): State<AppState>,
    axum::extract::Path(sel): axum::extract::Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let id = match engine_or_refusal(&state, &sel) {
        Ok(id) => id,
        Err(refusal) => return refusal,
    };
    set_listen_port(&state, &id, &body).await
}

/// Set any engine's dial ceilings, addressed by ID.
async fn engine_dial_limits_by_id(
    State(state): State<AppState>,
    axum::extract::Path(sel): axum::extract::Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let id = match engine_or_refusal(&state, &sel) {
        Ok(id) => id,
        Err(refusal) => return refusal,
    };
    set_dial_limits(&state, &id, &body).await
}

pub fn router(state: AppState) -> Router {
    router_with(state, Router::new())
}

/// `router` with extra routes merged in before the layers go on, so a test can
/// add the route a future change might, and see what the layers do to it.
fn router_with(state: AppState, extra: Router<AppState>) -> Router {
    Router::new()
        .merge(api_qbit::routes())
        .route("/health", get(get_health_gated))
        .route("/api/dedup/stats", get(get_dedup_stats))
        .route("/api/dedup/config", axum::routing::post(post_dedup_config))
        .route("/api/torrents/add-defaults", get(get_add_defaults))
        .route("/api/update-check", get(get_update_check))
        .route("/api/vpn-speedtest/latest", get(get_vpn_speedtest_latest))
        .route("/api/vpn-speedtest/history", get(get_vpn_speedtest_history))
        .route("/api/settings", get(get_settings).post(post_settings))
        .route("/api/startup-pause", get(get_startup_pause))
        .route("/api/categories", get(get_categories))
        .route("/api/provenance", get(get_provenance))
        .route("/api/jobs", get(get_jobs))
        .route("/changelog.md", get(get_changelog))
        .route("/api/race/torrents", get(get_race_torrents))
        .route(
            "/api/engines/:id/network",
            axum::routing::post(post_engine_network),
        )
        .route("/api/engines/:id/torrents", get(get_engine_torrents))
        .route(
            "/api/engines/:id/default-save-path",
            axum::routing::post(post_engine_default_save_path),
        )
        .route("/api/engines/:id/page", get(get_engine_page_by_id))
        .route("/api/engines/:id/pinned", get(get_engine_pinned_by_id))
        .route(
            "/api/engines/:id/listen-port",
            axum::routing::post(engine_listen_port_by_id),
        )
        .route(
            "/api/engines/:id/dial-limits",
            axum::routing::post(engine_dial_limits_by_id),
        )
        .route(
            "/api/engines/:id/pause-all",
            axum::routing::post(engine_pause_all_by_id),
        )
        .route(
            "/api/engines/:id/resume-all",
            axum::routing::post(engine_resume_all_by_id),
        )
        .route(
            "/api/engines/:id/torrents/bulk",
            axum::routing::post(engine_bulk_by_id),
        )
        .route("/api/hoard/torrents", get(get_hoard_torrents))
        .route("/api/hoard/page", get(get_hoard_page))
        .route("/api/race/page", get(get_race_page))
        .route("/api/stats/baseline", get(get_baseline).post(post_baseline))
        .route("/api/tags", get(get_tags))
        .route("/api/public-ip", get(get_public_ip))
        .route("/api/hoard/stats", get(get_hoard_stats))
        .route("/api/engines", get(get_engines).post(post_engine_create))
        .route("/api/storage/volumes", get(get_storage_volumes))
        .route("/api/drain/status", get(get_drain_status))
        .route("/api/drain/history", get(get_drain_history))
        .route("/api/drain/graduations", get(get_drain_graduations))
        .route("/api/categories/orphans", get(get_categories_orphans))
        .route("/api/categories/targets", get(get_category_targets))
        .route("/api/engines/:id/measure", get(get_engine_measure))
        .route("/api/arr-cleanup/scan", get(get_arr_cleanup_scan))
        .route("/api/hoard/pinned", get(get_hoard_pinned))
        .route(
            "/api/race/listen-port",
            axum::routing::post(set_race_listen_port),
        )
        .route(
            "/api/hoard/listen-port",
            axum::routing::post(set_hoard_listen_port),
        )
        .route(
            "/api/race/dial-limits",
            axum::routing::post(race_dial_limits),
        )
        .route(
            "/api/hoard/dial-limits",
            axum::routing::post(hoard_dial_limits),
        )
        .route(
            "/api/hoard/torrents/:info_hash/verify",
            axum::routing::post(hoard_verify_one),
        )
        .route(
            "/api/torrents/:info_hash/reannounce",
            axum::routing::post(reannounce_one),
        )
        .route("/api/drain/now", axum::routing::post(drain_now))
        .route("/api/drain/policy", axum::routing::post(set_volume_policy))
        .route("/api/health/anomalies", get(get_health_anomalies))
        .route(
            "/api/network/check",
            axum::routing::post(post_network_check),
        )
        .route("/api/restart", axum::routing::post(post_restart))
        .route(
            "/api/settings/reset",
            axum::routing::post(post_settings_reset),
        )
        .route(
            "/api/import/qbit/start",
            axum::routing::post(post_qbit_import_start),
        )
        .route("/api/import/retry", axum::routing::post(post_import_retry))
        .route(
            "/api/import/transmission/start",
            axum::routing::post(post_transmission_import_start),
        )
        .route(
            "/api/settings/restart",
            axum::routing::post(post_settings_restart),
        )
        .route(
            "/api/startup-pause/release",
            axum::routing::post(post_startup_release),
        )
        .route("/api/race/timeline/:info_hash", get(get_race_timeline))
        .route(
            "/api/import/transmission/upload",
            // A config folder of a large library is far past axum's 2 MB
            // default: one .torrent and one .resume per torrent.
            axum::routing::post(post_transmission_upload)
                .layer(axum::extract::DefaultBodyLimit::max(4 << 30)),
        )
        .route(
            "/api/network/wireguard/configs",
            axum::routing::post(post_wireguard_config_upload),
        )
        .route("/api/hoard/torrents/:info_hash", get(get_hoard_torrent))
        .route("/api/race/torrents/:info_hash", get(get_race_torrent))
        .route("/api/torrents", axum::routing::post(post_torrent_add))
        .route(
            "/api/torrents/upload",
            axum::routing::post(post_torrent_upload)
                .layer(axum::extract::DefaultBodyLimit::max(ADD_BODY_LIMIT)),
        )
        .route(
            "/api/torrents/export",
            axum::routing::post(post_torrent_export),
        )
        .route(
            "/api/torrents/:info_hash",
            axum::routing::delete(delete_torrent),
        )
        .route(
            "/api/race/torrents/:info_hash/purge",
            axum::routing::post(purge_race_torrent),
        )
        .route(
            "/api/import/transmission/preview",
            axum::routing::post(post_transmission_preview),
        )
        .route("/api/nodes", get(get_nodes).post(post_node))
        .route("/api/nodes/test", axum::routing::post(post_node_test))
        .route("/api/nodes/enrol", axum::routing::post(post_node_enrol))
        .route(
            "/api/nodes/register",
            axum::routing::post(post_node_register),
        )
        .route("/install.sh", get(get_install_script))
        .route(
            "/api/nodes/:name",
            axum::routing::delete(delete_node).patch(patch_node),
        )
        .route(
            "/api/nodes/:name/rotate-key",
            axum::routing::post(post_node_rotate_key),
        )
        .route(
            "/api/auth/api-key/rotate",
            axum::routing::post(post_api_key_rotate),
        )
        .route(
            "/api/auth/api-key/confirm",
            axum::routing::post(post_api_key_confirm),
        )
        .route(
            "/api/nodes/:name/handoff",
            axum::routing::post(post_node_handoff),
        )
        .route(
            "/api/torrents/:info_hash/proof",
            axum::routing::post(post_torrent_proof),
        )
        .route(
            "/api/nodes/:name/fetch",
            axum::routing::post(post_node_fetch),
        )
        .route(
            "/api/nodes/:name/move-engine",
            axum::routing::post(post_node_move_engine),
        )
        .route("/node/:name/open", get(get_node_open))
        // The 3.x agent API, gone since agents became engines and nodes. 410
        // on every path and verb under it, so a 3.x script learns where to go
        // instead of reading a 404 as a typo. See `agents_gone`.
        .route("/api/agents", axum::routing::any(agents_gone))
        .route("/api/agents/*rest", axum::routing::any(agents_gone))
        .route("/api/engines/:id", axum::routing::delete(delete_engine))
        .route(
            "/api/auth/password",
            axum::routing::post(post_password_route),
        )
        .route(
            "/api/import/qbit/preview",
            axum::routing::post(post_qbit_import_preview),
        )
        .route(
            "/api/jobs/move-remote",
            axum::routing::any(move_remote_gone),
        )
        .route("/api/jobs/:id", get(get_job).delete(delete_job))
        .route(
            "/api/network/mode",
            get(get_network_mode).post(post_network_mode),
        )
        .route(
            "/api/network/wireguard/engines",
            axum::routing::post(post_wireguard_engines),
        )
        .route(
            "/api/network/wireguard/configs/:name",
            axum::routing::delete(delete_wireguard_config),
        )
        .route("/api/race/settings", get(get_race_settings))
        .route(
            "/api/race/torrents/:info_hash/move-preview",
            get(move_preview),
        )
        .route(
            "/api/hoard/torrents/:info_hash/move-preview",
            get(move_preview),
        )
        .route(
            "/api/benchmark/race-snapshots/:info_hash",
            get(race_snapshots),
        )
        .route(
            "/api/import/check-paths",
            axum::routing::post(import_check_paths),
        )
        .route(
            "/api/vpn-speedtest/run",
            axum::routing::post(vpn_speedtest_run),
        )
        .route("/api/hoard/pause-all", axum::routing::post(hoard_pause_all))
        .route(
            "/api/hoard/resume-all",
            axum::routing::post(hoard_resume_all),
        )
        .route("/api/hoard/pause", axum::routing::post(hoard_pause_bulk))
        // Any engine, not just the two with a literal route. A node running one
        // engine per tunnel has to be able to pause the copy on ONE of them.
        .route(
            "/api/engines/:id/pause",
            axum::routing::post(engine_pause_bulk),
        )
        .route("/api/race/pause", axum::routing::post(race_pause_bulk))
        .route(
            "/api/race/torrents/:info_hash/pause",
            axum::routing::post(race_pause_one),
        )
        .route(
            "/api/race/torrents/:info_hash/resume",
            axum::routing::post(race_resume_one),
        )
        .route("/api/hoard/torrents/bulk", axum::routing::post(hoard_bulk))
        .route("/api/race/torrents/bulk", axum::routing::post(race_bulk))
        .route("/api/hoard/download-slots", get(get_download_slots))
        .route("/api/import/qbit/status", get(get_qbit_import_status))
        // Any verb: cross-seed sends every call, reads included, as a POST.
        // Speed limits. Reads on any verb (cross-seed POSTs its reads), writes
        // on POST as qBittorrent has them.
        .route(
            "/api/torrents/:info_hash/limits",
            get(get_torrent_limits).post(post_torrent_limits),
        )
        .route(
            "/api/engines/:id/rate-limits",
            get(get_engine_rate_limits).post(post_engine_rate_limits),
        )
        .route(
            "/api/torrents/:info_hash/download-order",
            get(get_torrent_download_order).post(post_torrent_download_order),
        )
        .route(
            "/api/torrents/:info_hash/seed-only",
            get(get_torrent_seed_only).post(post_torrent_seed_only),
        )
        .route(
            "/api/torrents/:info_hash/share-limits",
            get(get_torrent_share_limits).post(post_torrent_share_limits),
        )
        .route(
            "/api/engines/:id/share-limits",
            get(get_engine_share_limits).post(post_engine_share_limits),
        )
        .route("/api/torrents/:info_hash/files", get(get_torrent_files))
        .route(
            "/api/torrents/:info_hash/files/matches",
            get(crate::filematch::get_file_matches),
        )
        .route(
            "/api/torrents/:info_hash/files/rename",
            axum::routing::post(post_torrent_file_rename),
        )
        .route(
            "/api/torrents/:info_hash/files/recheck",
            axum::routing::post(post_torrent_file_recheck),
        )
        .route("/api/torrents/:info_hash/torrent", get(get_torrent_file))
        .route(
            "/api/torrents/:info_hash/peers",
            axum::routing::post(post_torrent_peers),
        )
        .route(
            "/api/torrents/:info_hash/engine",
            axum::routing::post(post_torrent_engine),
        )
        .route(
            "/api/torrents/:info_hash/graduate",
            axum::routing::post(post_torrent_graduate),
        )
        .route(
            "/api/torrents/:info_hash/copy",
            axum::routing::post(post_torrent_copy),
        )
        .route(
            "/api/torrents/:info_hash/trackers",
            get(get_torrent_trackers).post(post_torrent_trackers),
        )
        .route(
            "/api/torrents/:info_hash/add-tracker",
            axum::routing::post(post_add_tracker),
        )
        .route("/api/trackers", get(get_trackers))
        .route(
            "/api/trackers/rehost",
            get(crate::rehostrun::get_rehost).post(crate::rehostrun::post_rehost),
        )
        .route(
            "/api/trackers/rehost/format",
            get(crate::rehostrun::get_format_guess),
        )
        .route("/api/fs/browse", get(get_fs_browse))
        .route("/api/fs/list", get(crate::fslist::get_fs_list))
        .route("/api/notices", get(crate::notices::get_notices))
        .route("/api/benchmark/records", get(get_bench_records))
        .route("/api/benchmark/range", get(get_bench_range))
        .route("/api/benchmark/engines", get(get_bench_engines_range))
        .route("/api/benchmark/race-events", get(get_race_events))
        .route(
            "/api/benchmark/trackers/current",
            get(get_tracker_stats_current),
        )
        .route(
            "/api/benchmark/trackers/range",
            get(get_tracker_stats_range),
        )
        // The interface. Not an API route, which is exactly why a bench that
        // compares /api/* answers cannot tell whether it is served at all.
        // The four the interface calls before it can show anything. /api/setup
        // is its very first request: unanswered, the page sits on
        // "Initializing…" with every other route green.
        .route(
            "/api/setup",
            get(crate::bootstrap::setup_status).post(crate::bootstrap::setup_password),
        )
        .route("/api/login", axum::routing::post(crate::bootstrap::login))
        .route("/api/startup", get(crate::bootstrap::startup))
        .route("/metrics", get(get_metrics_gated))
        .route("/", get(crate::web::index))
        .route("/static/*path", get(crate::web::static_file))
        .route("/v5", get(crate::web_v5::to_index))
        .route("/v5/", get(crate::web_v5::index))
        .route("/v5/*path", get(crate::web_v5::file))
        .route("/api/status", get(get_status))
        .route("/api/network/interfaces", get(get_network_interfaces))
        .route("/api/network/engines", get(get_network_engines))
        .route("/api/import/qbit/events", get(get_qbit_import_events))
        .route("/api/logs", get(get_logs))
        .route("/api/logs/stream", get(stream_logs))
        .route("/api/events", get(stream_events))
        .route("/api/benchmark/current", get(get_bench_current))
        .route("/api/port-forward", get(get_port_forward))
        .route("/api/benchmark/compare", get(get_bench_compare))
        .route("/api/network/wireguard", get(get_wireguard))
        .route(
            "/api/network/egress",
            get(crate::killswitch::get_egress).post(crate::killswitch::post_egress),
        )
        .route(
            "/api/hoard/torrents/:info_hash/pause",
            axum::routing::post(hoard_pause_one),
        )
        .route(
            "/api/hoard/torrents/:info_hash/resume",
            axum::routing::post(hoard_resume_one),
        )
        .route(
            "/api/hoard/torrents/:info_hash/pin",
            axum::routing::post(hoard_pin_one),
        )
        .route(
            "/api/hoard/torrents/:info_hash/unpin",
            axum::routing::post(hoard_unpin_one),
        )
        .route(
            "/api/hoard/torrents/:info_hash/category",
            axum::routing::post(set_torrent_category),
        )
        .route(
            "/api/hoard/torrents/:info_hash/tags",
            axum::routing::post(set_torrent_tags),
        )
        .route(
            "/api/race/torrents/:info_hash/category",
            axum::routing::post(set_race_torrent_category),
        )
        .route(
            "/api/hoard/torrents/:info_hash/location",
            axum::routing::post(set_torrent_location),
        )
        .route(
            "/api/race/torrents/:info_hash/location",
            axum::routing::post(set_race_torrent_location),
        )
        .route(
            "/api/race/torrents/:info_hash/tags",
            axum::routing::post(set_race_torrent_tags),
        )
        .route("/api/categories", axum::routing::post(category_create))
        .route(
            "/api/announce/ip-modes",
            get(get_ip_modes).post(set_announce_ip_mode),
        )
        .route("/api/announce/health", get(get_announce_health))
        .route("/api/announce/errors", get(get_announce_errors))
        .route("/api/announce/policy", get(get_live_announce_policy))
        .route("/api/announce/mute", axum::routing::post(set_announce_mute))
        .route(
            "/api/announce/hidden",
            axum::routing::post(set_announce_hidden),
        )
        .route(
            "/api/announce/min-seed",
            axum::routing::post(set_announce_min_seed),
        )
        .route(
            "/api/announce/passkeys",
            get(get_passkeys).post(set_announce_passkey),
        )
        .route(
            "/api/categories/:name",
            axum::routing::put(category_update).delete(category_delete),
        )
        // Workflows carry their own routes, so this file does not grow another
        // six handlers. Merged before with_state so they share it.
        .merge(crate::rulesapi::routes())
        .merge(crate::magnets::routes())
        .merge(crate::magnet_preview::routes())
        .merge(crate::rss::routes())
        .merge(crate::ipfilter::routes())
        .merge(crate::watch::routes())
        .merge(crate::uisettings::routes())
        // Every action on a selection, by rows or by filter.
        .merge(crate::selection::routes())
        // The agent endpoint, same reasoning: its own file, the same state.
        .merge(crate::mcp::routes())
        .merge(extra)
        .with_state(state.clone())
        // gzip, as 3.x does on this stream. Hydration is ~250 MB of JSON at
        // 300k torrents: a browser will not sit through that uncompressed, and
        // the list stays empty while it tries.
        // gzip, as 3.x does on this stream. Hydration is ~250 MB of JSON at
        // 300k torrents: a browser will not sit through that uncompressed, and
        // the list stays empty while it tries.
        //
        // The default predicate excludes text/event-stream, on the reasoning
        // that buffering breaks a live stream. It does not here: the body is
        // flushed per frame, which is exactly what the Go side does with its
        // own gzip writer. So the predicate is replaced by the size floor
        // alone -- compressing a 32-byte keepalive would cost more than it
        // saves.
        .layer(
            tower_http::compression::CompressionLayer::new()
                .gzip(true)
                .compress_when(tower_http::compression::predicate::SizeAbove::new(32)),
        )
        // Inside `qbit_refusal_shape`, so the shim's refusals still read 403.
        .layer(axum::middleware::from_fn_with_state(
            state,
            refuse_by_default,
        ))
        .layer(axum::middleware::from_fn(qbit_refusal_shape))
}

/// The paths that answer a caller with no key and no session. Everything else
/// is refused before its handler runs.
///
/// Each of these either has to work before anybody can have a key (the page,
/// setup, login, the probes) or carries a credential of its own that this
/// layer cannot read: `/health` and `/metrics` decide by their config switch,
/// `/api/nodes/register` by its enrolment token, `/api/auth/api-key/confirm`
/// by the pending key of a rotation (which is not yet THE key), `/mcp` by key
/// or bearer token and never by the session cookie (this layer would not stop
/// a cross-origin write there, so the handler must not take the cookie). The handlers behind them keep their own checks.
///
/// Adding a path here opens it to the world, and
/// `api_access_tests` pins the list.
const OPEN_PATHS: &[&str] = &[
    "/",
    "/v5",
    "/health",
    "/metrics",
    "/api/setup",
    "/api/login",
    "/api/startup",
    "/changelog.md",
    "/install.sh",
    "/api/nodes/register",
    "/api/auth/api-key/confirm",
    "/api/v2/auth/login",
    "/api/v2/auth/logout",
    "/mcp",
];

fn is_open_path(path: &str) -> bool {
    OPEN_PATHS.contains(&path) || path.starts_with("/static/") || path.starts_with("/v5/")
}

/// Refuse by default.
///
/// Every handler asks for the key itself (`guard!`), which holds for as long
/// as whoever writes the next route remembers to. This asks first, for every
/// path not in `OPEN_PATHS`, so a route added without the call is closed
/// rather than public. The handlers' own checks stay: this is the net under
/// them.
async fn refuse_by_default(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if let Some(host) = host_refusal(
        req.headers(),
        req.uri().authority(),
        &state.cfg().daemon.allowed_hosts,
        &state.cfg().daemon.public_url,
    ) {
        return host_refused_response(&host);
    }
    if !is_open_path(req.uri().path()) {
        let query = req.uri().query().unwrap_or_default();
        if !authorised(&state, req.headers(), query) {
            return unauthorised();
        }
        // A cookie rides along on whatever the browser sends to this host, a
        // page of another origin's included, and the browser names that
        // origin. A change asked for that way, with no key to show, is
        // refused. Callers that send no Origin (the *arr stack, scripts) are
        // not pages and are untouched.
        let safe = matches!(
            *req.method(),
            axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
        );
        if !safe
            && !key_authorised(&state, req.headers(), query)
            && !same_origin(
                req.headers(),
                req.uri().authority(),
                &state.cfg().daemon.public_url,
            )
        {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({"error": "cross-origin request refused"})),
            )
                .into_response();
        }
    } else if req.method() == axum::http::Method::POST
        && LOGIN_PATHS.contains(&req.uri().path())
        && login_from_another_page(
            req.headers(),
            req.uri().authority(),
            &state.cfg().daemon.public_url,
        )
    {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "cross-origin request refused"})),
        )
            .into_response();
    }
    next.run(req).await
}

/// `host`, lower case, without a trailing dot, with its port when it has one.
fn canon_host(authority: &str) -> String {
    let a = authority.trim().to_ascii_lowercase();
    match a.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => {
            format!("{}:{port}", host.trim_end_matches('.'))
        }
        _ => a.trim_end_matches('.').to_string(),
    }
}

/// Names that cannot be a public DNS name an attacker controls: the ones a
/// container, a router or a home network gives out. A name without a dot
/// (`hydra-go`, `seedbox`) is one too. `.home` and `.localdomain` are given
/// to nobody; `.ts.net` is Tailscale's, and its users write no record there.
/// A name under a zone anyone can register (`.box`, so `fritz.box`) is not one.
const LOCAL_SUFFIXES: [&str; 7] = [
    ".local",
    ".lan",
    ".home.arpa",
    ".internal",
    ".home",
    ".localdomain",
    ".ts.net",
];

/// `authority` as a name to judge: lower case, port and brackets removed, one
/// trailing dot removed (`evil.example.` is still a public name, `hydra-go.`
/// still a name without a dot).
fn judged_host(authority: &str) -> String {
    let with_port = canon_host(authority);
    let host = match with_port.rsplit_once(':') {
        Some((h, p)) if !p.contains(']') => h.to_string(),
        _ => with_port,
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare.strip_suffix('.').unwrap_or(bare).to_string()
}

/// Which Host names the API answers to. Every request is judged, the open
/// routes and the qBittorrent shim included: a page whose name an attacker
/// controls and points at this machine reaches the API under that name.
///
/// Served: an IP literal (v4, or v6 in brackets), `localhost`, the host of
/// `public_url`, a name in `[daemon] allowed_hosts`, any name without a dot (a
/// container name) and the suffixes `.local`, `.lan`, `.home.arpa`,
/// `.internal`, `.home`, `.localdomain` and `.ts.net`. A request that names no host at all is not a browser
/// following a rebound name, and passes. Refused: the host as judged, so the
/// answer can say what to add to `allowed_hosts`.
pub(crate) fn host_refusal(
    headers: &HeaderMap,
    uri_authority: Option<&axum::http::uri::Authority>,
    allowed: &[String],
    public_url: &str,
) -> Option<String> {
    let named = headers
        .get(axum::http::header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_string)
        .or_else(|| uri_authority.map(|a| a.as_str().to_string()))
        .filter(|h| !h.trim().is_empty())?;
    let with_port = canon_host(&named);
    let bare = judged_host(&named);
    if bare.is_empty()
        || !bare.contains('.')
        || bare.parse::<std::net::IpAddr>().is_ok()
        || bare == "localhost"
        || LOCAL_SUFFIXES.iter().any(|s| bare.ends_with(s))
    {
        return None;
    }
    let public = public_url
        .split_once("://")
        .and_then(|(_, rest)| rest.split('/').next())
        .map(canon_host)
        .filter(|p| !p.is_empty());
    let listed = allowed
        .iter()
        .map(|a| canon_host(a))
        .chain(public)
        .any(|entry| entry == with_port || entry == bare);
    if listed {
        return None;
    }
    Some(bare)
}

/// The 403 for a Host that is not served, naming what to add.
pub(crate) fn host_refused_response(host: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({
            "error": format!(
                "host not allowed: to reach the API under this name, add it to the [daemon] section of the config file, as allowed_hosts = [\"{host}\"] (a list: [\"a\", \"b\"] for several), then restart"
            )
        })),
    )
        .into_response()
}

/// What `[daemon] allowed_hosts` and `public_url` said when the daemon started,
/// for the surfaces served before the real router exists (the startup screen,
/// the rescue screen).
#[derive(Clone, Default)]
pub struct HostPolicy {
    allowed: Vec<String>,
    public_url: String,
}

impl HostPolicy {
    pub fn of(cfg: &Config) -> Self {
        HostPolicy {
            allowed: cfg.daemon.allowed_hosts.clone(),
            public_url: cfg.daemon.public_url.clone(),
        }
    }
}

/// `router` with the Host check in front of it, while `when` says so.
pub fn with_host_policy(
    router: Router,
    policy: HostPolicy,
    when: impl Fn() -> bool + Send + Sync + Clone + 'static,
) -> Router {
    router.layer(axum::middleware::from_fn(
        move |req: axum::extract::Request, next: axum::middleware::Next| {
            let policy = policy.clone();
            let when = when.clone();
            async move {
                if when() {
                    if let Some(host) = host_refusal(
                        req.headers(),
                        req.uri().authority(),
                        &policy.allowed,
                        &policy.public_url,
                    ) {
                        return host_refused_response(&host);
                    }
                }
                next.run(req).await
            }
        },
    ))
}

/// What to say once at start when the API listens beyond this machine over
/// plain HTTP and leaves `/metrics` or the detail of `/health` public: both
/// name the trackers and the store path, and every credential crosses the
/// network in clear. `None` when the listener is loopback only, when
/// `public_url` is an https address (a proxy ends TLS before it), or when
/// both are behind the key.
pub(crate) fn exposure_warning(cfg: &Config) -> Option<String> {
    let host = cfg.daemon.api_host.trim();
    let host = if host.is_empty() { "0.0.0.0" } else { host };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    // The API itself speaks https: nothing crosses the network in clear.
    if cfg.daemon.tls_enabled() {
        return None;
    }
    let loopback = bare.eq_ignore_ascii_case("localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if loopback
        || cfg
            .daemon
            .public_url
            .trim()
            .to_ascii_lowercase()
            .starts_with("https://")
    {
        return None;
    }
    let mut open = Vec::new();
    if !cfg.daemon.metrics_needs_key() {
        open.push("/metrics");
    }
    if !cfg.daemon.health_detail_needs_key() {
        open.push("the detail of /health");
    }
    if open.is_empty() {
        return None;
    }
    Some(format!(
        "the API listens on {host} over plain HTTP and {} answer without a key: they name the trackers and the store path, and the key and the password cross the network in clear. Put it behind HTTPS, bind it to 127.0.0.1, or remove metrics_require_key = false and health_detail_requires_key = false from [daemon]; [daemon] allowed_hosts lists the public names it answers to",
        open.join(" and ")
    ))
}

/// The two open paths that take a password. Each failure they count brings the
/// caller's address closer to a block, so a page of another origin must not be
/// able to post to them: five tries from the owner's own browser would lock
/// the owner out.
const LOGIN_PATHS: [&str; 2] = ["/api/login", "/api/v2/auth/login"];

/// True for a login a page of another origin may have sent. Callers with no
/// Origin (the *arr stack, scripts) are not pages. A proxy that rewrites Host
/// makes our own page look foreign to `same_origin`, so two more things clear
/// a request: the browser saying it is same-origin, and a JSON body or an
/// `X-Api-Key` header, which another origin cannot send without a preflight
/// that nothing here grants. The WebUI sends one or the other.
fn login_from_another_page(
    headers: &HeaderMap,
    uri_authority: Option<&axum::http::uri::Authority>,
    public_url: &str,
) -> bool {
    let header = |name: &str| headers.get(name).and_then(|h| h.to_str().ok());
    let json = header("content-type").is_some_and(|t| {
        t.trim_start()
            .to_ascii_lowercase()
            .starts_with("application/json")
    });
    !same_origin(headers, uri_authority, public_url)
        && header("sec-fetch-site") != Some("same-origin")
        && !json
        && !headers.contains_key("x-api-key")
}

/// True when the request names no Origin, or names an address this daemon is
/// reached on: the `Host` it was sent to (or, over HTTP/2, which may send no
/// such header, the authority of the request's own URI), the first `X-Forwarded-Host` (a
/// reverse proxy that rewrites Host forwards the page's own), or the
/// authority of `[daemon] public_url`. A page of another origin sets none of
/// these: Origin is the browser's, and a form cannot add a header. A default
/// port counts as none (`https://h` is `h:443`), a trailing dot on the host
/// too, and case never matters.
///
/// The scheme is compared when the deployment's is known: the first
/// `X-Forwarded-Proto` a proxy sends, else the scheme of `public_url` when the
/// request was sent to that very authority. An `http` page does not pass for
/// an `https` deployment, nor the reverse. Unknown, the scheme is not looked
/// at (what it always was).
fn same_origin(
    headers: &HeaderMap,
    uri_authority: Option<&axum::http::uri::Authority>,
    public_url: &str,
) -> bool {
    let Some(origin) = headers.get(axum::http::header::ORIGIN) else {
        return true;
    };
    let Some((scheme, named)) = origin.to_str().ok().and_then(|o| o.split_once("://")) else {
        return false;
    };
    let scheme = scheme.trim().to_ascii_lowercase();
    // Host, lower case, no default port of `of`, no trailing dot.
    let canon = |authority: &str, of: &str| -> String {
        let a = authority.trim().to_ascii_lowercase();
        let default = if of == "https" { ":443" } else { ":80" };
        let a = a.strip_suffix(default).map(str::to_string).unwrap_or(a);
        match a.rsplit_once(':') {
            Some((host, port)) if !port.contains(']') => {
                format!("{}:{port}", host.trim_end_matches('.'))
            }
            _ => a.trim_end_matches('.').to_string(),
        }
    };
    let bare = |authority: &str| canon(authority, &scheme);
    let named = bare(named);
    let header = |name: &str| headers.get(name).and_then(|h| h.to_str().ok());
    let host = header("host").map(str::to_string);
    let public = public_url.split_once("://");
    let public_authority = public
        .and_then(|(_, rest)| rest.split('/').next())
        .map(str::to_string);
    let candidates = [
        host.clone(),
        uri_authority.map(|a| a.as_str().to_string()),
        header("x-forwarded-host")
            .and_then(|f| f.split(',').next())
            .map(str::to_string),
        public_authority.clone(),
    ];
    let matches = candidates
        .iter()
        .flatten()
        .any(|c| !c.trim().is_empty() && bare(c) == named);
    if !matches {
        return false;
    }
    let forwarded = header("x-forwarded-proto")
        .and_then(|p| p.split(',').next())
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| p == "http" || p == "https");
    let known = forwarded.or_else(|| {
        let (pscheme, _) = public?;
        let pscheme = pscheme.trim().to_ascii_lowercase();
        let pa = public_authority.filter(|a| !a.trim().is_empty())?;
        let to = canon(&pa, &pscheme);
        let reached = [host, uri_authority.map(|a| a.as_str().to_string())];
        let on_public = reached
            .iter()
            .flatten()
            .any(|h| !h.trim().is_empty() && canon(h, &pscheme) == to);
        (on_public && (pscheme == "http" || pscheme == "https")).then_some(pscheme)
    });
    known.is_none_or(|k| k == scheme)
}

#[cfg(test)]
#[path = "api_fleet_tests.rs"]
mod api_fleet_tests;

#[cfg(test)]
#[path = "api_bulk_body_tests.rs"]
mod api_bulk_body_tests;

#[cfg(test)]
#[path = "api_general_tests.rs"]
mod api_general_tests;

#[cfg(test)]
#[path = "api_changelog_tests.rs"]
mod api_changelog_tests;

/// Fixtures shared by the handler tests of this binary.
///
/// `AppState` is what every `/api` route takes, so until it could be built in
/// a test none of them could be exercised -- which is most of why this file
/// sat at 8% covered while carrying the whole control plane. Nothing here
/// touches the network: `EngineHost::offline` is the same constructor a real
/// start uses before any listener is bound, and the store is in memory.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A config directory of this test's own, removed by `TestState`.
    pub(crate) struct TestState {
        pub state: AppState,
        pub dir: std::path::PathBuf,
    }

    impl Drop for TestState {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl std::ops::Deref for TestState {
        type Target = AppState;
        fn deref(&self) -> &AppState {
            &self.state
        }
    }

    /// Build a state from a TOML document, so a test can turn on exactly the
    /// setting it is about and leave the rest at the defaults a fresh install
    /// runs with.
    pub(crate) fn state_from(tag: &str, toml_src: &str) -> TestState {
        let dir = std::env::temp_dir().join(format!(
            "typhon-api-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("test config dir");

        let config: Config = toml::from_str(toml_src).expect("test config parses");
        let config_path = dir.join("default.toml");
        std::fs::write(&config_path, toml_src).expect("test config written");

        let engines = Arc::new(crate::engines::EngineHost::offline(&config, &dir));
        // `open_in_memory` applies SCHEMA, which is not all of it: the
        // workflow, job and node tables are created by `ensure_schema`, and a
        // store without them answers "no such table" to routes that look fine.
        let store = crate::store::Store::open_in_memory().expect("in-memory store");
        store.ensure_schema().expect("full schema");
        let store = Arc::new(crate::store::StoreLock::new(store));

        let state = AppState {
            imports: Default::default(),
            // Tests name save folders anywhere (`/data/films`): a harness
            // daemon with no roots does not confine a SAVE path, unless the
            // test lists `download_roots` or runs the start-up capture.
            listing_slots: crate::fslist::slots(),
            boot_roots: Arc::new({
                let mut roots = crate::pathroots::BootRoots::from_config(&config);
                roots.lenient_saves = true;
                roots
            }),
            config: Arc::new(std::sync::RwLock::new(Arc::new(config))),
            config_path,
            update_check: Arc::new(tokio::sync::Mutex::new(None)),
            engines,
            store,
            public_ip: Default::default(),
            net_engines: Default::default(),
            exit_refresh: Default::default(),
            magnet_previews: Default::default(),
            odometer: Default::default(),
            records: Default::default(),
            bench_path: dir.join("bench.db"),
            started_at: 1_700_000_000,
            logs: crate::logbuf::LogBuffer::new(),
            reconnect: Default::default(),
            // `None` is a normal state, not a failure: the timeline is
            // observability and must never cost the seedbox.
            bench: None,
            sessions: Default::default(),
            spread: Default::default(),
            chips: Default::default(),
            ui_settings: Default::default(),
            restart_wait: Default::default(),
        };
        TestState { state, dir }
    }

    /// The default install: no API key set.
    pub(crate) fn state(tag: &str) -> TestState {
        state_from(tag, "")
    }

    /// Read a handler's response body as JSON.
    pub(crate) async fn body_json(resp: axum::response::Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("response body");
        if bytes.is_empty() {
            return serde_json::Value::Null;
        }
        serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            panic!(
                "body is not JSON: {:?} ({e})",
                String::from_utf8_lossy(&bytes)
            )
        })
    }

    /// A category, written where the category routes write it.
    pub(crate) fn put_category(state: &AppState, name: &str, mode: &str, save_path: &str) {
        let mut all = categories_map(state);
        all.insert(
            name.to_string(),
            Category {
                name: name.to_string(),
                save_path: save_path.to_string(),
                mode: mode.to_string(),
                ..Default::default()
            },
        );
        let doc = serde_json::to_string(&all).unwrap();
        state
            .store
            .lock()
            .unwrap()
            .put_meta("categories", &doc)
            .unwrap();
    }

    /// Headers carrying an API key.
    pub(crate) fn keyed(key: &str) -> axum::http::HeaderMap {
        let mut h = axum::http::HeaderMap::new();
        h.insert("X-API-Key", key.parse().unwrap());
        h
    }
}

#[cfg(test)]
#[path = "api_dedup_config_tests.rs"]
mod api_dedup_config_tests;

#[cfg(test)]
#[path = "api_nodes_tests.rs"]
mod api_nodes_tests;

#[cfg(test)]
#[path = "api_carried_tests.rs"]
mod api_carried_tests;

#[cfg(test)]
#[path = "api_spread_tests.rs"]
mod api_spread_tests;

#[cfg(test)]
#[path = "api_orphans_tests.rs"]
mod api_orphans_tests;

#[cfg(test)]
#[path = "api_cfgwrite_tests.rs"]
mod api_cfgwrite_tests;

#[cfg(test)]
#[path = "api_shim_tests.rs"]
mod api_shim_tests;

#[cfg(test)]
#[path = "api_qbit_add_tests.rs"]
mod api_qbit_add_tests;

#[cfg(test)]
#[path = "api_fslist_bounds_tests.rs"]
mod api_fslist_bounds_tests;

#[cfg(test)]
#[path = "api_category_partial_tests.rs"]
mod api_category_partial_tests;

#[cfg(test)]
#[path = "api_tag_write_tests.rs"]
mod api_tag_write_tests;

#[cfg(test)]
#[path = "api_access_tests.rs"]
mod api_access_tests;

#[cfg(test)]
#[path = "api_rename_tests.rs"]
mod api_rename_tests;

#[cfg(test)]
#[path = "api_skip_files_tests.rs"]
mod api_skip_files_tests;

#[cfg(test)]
#[path = "api_seed_only_tests.rs"]
mod api_seed_only_tests;

#[cfg(test)]
#[path = "api_lot6_tests.rs"]
mod api_lot6_tests;

#[cfg(test)]
#[path = "api_listing_tests.rs"]
mod api_listing_tests;

#[cfg(test)]
#[path = "api_policy_tests.rs"]
mod api_policy_tests;

#[cfg(test)]
#[path = "api_engines_tests.rs"]
mod api_engines_tests;

#[cfg(test)]
#[path = "api_event_stream_tests.rs"]
mod api_event_stream_tests;

#[cfg(test)]
#[path = "api_password_change_tests.rs"]
mod api_password_change_tests;

#[cfg(test)]
#[path = "api_auth_tests.rs"]
mod api_auth_tests;

#[cfg(test)]
#[path = "api_pure_tests.rs"]
mod api_pure_tests;

#[cfg(test)]
#[path = "api_handler_tests.rs"]
mod api_handler_tests;

#[cfg(test)]
#[path = "api_pure2_tests.rs"]
mod api_pure2_tests;

#[cfg(test)]
#[path = "api_page_tests.rs"]
mod api_page_tests;

#[cfg(test)]
#[path = "api_list_paging_tests.rs"]
mod api_list_paging_tests;

#[cfg(test)]
#[path = "api_merge_tests.rs"]
mod api_merge_tests;

#[cfg(test)]
#[path = "api_more_route_tests.rs"]
mod api_more_route_tests;

#[cfg(test)]
#[path = "api_body_route_tests.rs"]
mod api_body_route_tests;

#[cfg(test)]
#[path = "api_shim_fidelity_tests.rs"]
mod api_shim_fidelity_tests;

// Unix semantics (`/`, `/proc`, bodies written with plain `/` paths).
#[cfg(all(test, unix))]
#[path = "api_download_roots_tests.rs"]
mod api_download_roots_tests;

#[cfg(test)]
#[path = "api_category_lifecycle_tests.rs"]
mod api_category_lifecycle_tests;

#[cfg(test)]
#[path = "api_native_add_tests.rs"]
mod api_native_add_tests;

#[cfg(test)]
#[path = "api_purge_tests.rs"]
mod api_purge_tests;

#[cfg(test)]
#[path = "api_filter_tests.rs"]
mod api_filter_tests;

#[cfg(test)]
#[path = "api_node_route_tests.rs"]
mod api_node_route_tests;

#[cfg(test)]
#[path = "api_add_path_tests.rs"]
mod api_add_path_tests;

#[cfg(test)]
#[path = "api_populated_tests.rs"]
mod api_populated_tests;

#[cfg(test)]
#[path = "api_write_path_tests.rs"]
mod api_write_path_tests;

#[cfg(test)]
#[path = "api_remaining_routes_tests.rs"]
mod api_remaining_routes_tests;

#[cfg(test)]
#[path = "api_route_table_tests.rs"]
mod api_route_table_tests;

#[cfg(test)]
#[path = "api_engine_by_id_tests.rs"]
mod api_engine_by_id_tests;

#[cfg(test)]
#[path = "api_qbit_bulk_tests.rs"]
mod api_qbit_bulk_tests;

#[cfg(test)]
#[path = "api_race_path_engine_tests.rs"]
mod api_race_path_engine_tests;

#[cfg(test)]
#[path = "api_engine_refusal_tests.rs"]
mod api_engine_refusal_tests;

#[cfg(test)]
#[path = "api_export_route_tests.rs"]
mod api_export_route_tests;

#[cfg(test)]
#[path = "api_odometer_tests.rs"]
mod api_odometer_tests;

#[cfg(test)]
#[path = "api_delete_spares_shared_files_tests.rs"]
mod api_delete_spares_shared_files_tests;

/// cross-seed against the qBit shim, through the real router.
///
/// cross-seed sends every call as a POST form; 4.3 read `hash` from the query
/// string only, answered 404, and cross-seed reported "all 0 torrents".
#[cfg(test)]
#[path = "api_qbit_shim_post_tests.rs"]
mod api_qbit_shim_post_tests;

#[cfg(test)]
#[path = "api_network_mode_tests.rs"]
mod api_network_mode_tests;

#[cfg(test)]
#[path = "api_wireguard_route_tests.rs"]
mod api_wireguard_route_tests;

#[cfg(test)]
#[path = "api_release_check_identity_tests.rs"]
mod api_release_check_identity_tests;

#[cfg(test)]
#[path = "api_node_fetch_tests.rs"]
mod api_node_fetch_tests;

#[cfg(test)]
#[path = "api_job_view_tests.rs"]
mod api_job_view_tests;

/// The torrent panel reads one torrent's row, and the row of the engine that
/// holds it.
#[cfg(test)]
#[path = "api_detail_panel_tests.rs"]
mod api_detail_panel_tests;

/// A node's row fields keep their type: text only in the text fields.
#[cfg(test)]
mod fleet_row_types {
    use super::{merge_pages, typed_row, with_link_columns, ROW_STATES};
    use serde_json::json;

    const EVIL: &str = r#"<b class="x">"#;

    #[test]
    fn a_node_cannot_invent_a_state() {
        let page = json!({"total": 1, "filtered": 1, "rows": [{"info_hash": "aa", "state": EVIL}]});
        let merged = merge_pages(vec![page], "name", true, 0, 10);
        assert_eq!(merged["rows"][0]["state"], "unknown");
        for s in ROW_STATES {
            assert_eq!(typed_row(json!({"state": s}))["state"], *s);
        }
    }

    #[test]
    fn text_travels_only_in_the_fields_that_hold_text() {
        let row = typed_row(json!({
            "name": EVIL, "injected_peers": EVIL, "a_field_of_tomorrow": EVIL,
            "total_size": [EVIL], "save_path": {"x": EVIL}, "tags": ["ok", {"x": EVIL}, 3],
        }));
        assert_eq!(row["name"], EVIL, "a name is text, escaped by the page");
        for k in [
            "injected_peers",
            "a_field_of_tomorrow",
            "total_size",
            "save_path",
        ] {
            assert!(row[k].is_null(), "{k} relayed as {}", row[k]);
        }
        assert_eq!(row["tags"], json!(["ok"]));
        assert!(typed_row(json!({"tags": EVIL}))["tags"].is_null());
    }

    /// A row this build makes goes through untouched: a text field added to
    /// `row::build` and not listed would otherwise vanish from merged lists.
    #[test]
    fn a_row_of_our_own_is_unchanged() {
        let engine = json!({
            "info_hash": "aa", "name": "n", "state": "seed_only", "save_path": "/d",
            "error_msg": "e", "tracker_error": true, "tracker_error_msg": "m",
            "tracker_error_class": "dead", "tracker_host": "t.example", "progress": 0.5,
            "checking_progress": 0.25, "dht_swarm_seeds": 4, "dht_swarm_leechers": 5,
            "dht_swarm_saturated": true, "swarm_counted": false,
        });
        let facts = crate::row::StoreFacts {
            category: "c".into(),
            tags: vec!["x".into()],
            content_folder: Some(true),
            ..Default::default()
        };
        let mut row = crate::row::build(&engine, &facts, "local-hoard");
        with_link_columns(&mut row, None);
        assert_eq!(typed_row(row.clone()), row);
    }

    #[test]
    fn a_node_supplied_string_never_survives_in_a_numeric_row_field() {
        let evil = r#"<img src=x onerror="alert(1)">"#;
        let page = serde_json::json!({
            "total": 1, "filtered": 1,
            "rows": [{
                "info_hash": "aa", "name": "t", "agent": "node-1",
                "swarm_seeds": evil, "swarm_leechers": evil, "progress": evil,
            }],
        });
        let good = serde_json::json!({
            "total": 1, "filtered": 1,
            "rows": [{"info_hash": "bb", "name": "u", "swarm_seeds": 7, "swarm_leechers": 2.0}],
        });
        let merged = merge_pages(vec![page, good], "name", true, 0, 10);
        let rows = merged["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for r in rows {
            for k in ["swarm_seeds", "swarm_leechers", "progress"] {
                let v = &r[k];
                assert!(v.is_null() || v.is_number(), "{k} relayed as {v}");
            }
        }
        assert_eq!(rows[1]["swarm_seeds"], 7);
        assert_eq!(rows[1]["swarm_leechers"], 2.0);
    }
}

#[cfg(test)]
mod settings_secret_tests {
    use super::*;

    #[test]
    fn credentials_left_in_the_file_are_not_answered() {
        let file: toml::Value = toml::from_str(
            r#"
            [daemon]
            agent_token = "SECRET1"
            public_url = "https://me:SECRET2@hydra.example"
            exit_probe_url = "https://me:SECRET3@echo.example/ip"

            [notify]
            webhook_url = "https://discord.example/api/webhooks/SECRET4"

            [[agent]]
            name = "de-1"
            token = "SECRET5"

            [[engine]]
            name = "race"
            gluetun_url = "http://me:SECRET6@gluetun:8000"

            [arr_cleanup]
            radarr_url = "http://me:SECRET7@radarr:7878"
            radarr_api_key = "SECRET8"
            sonarr_url = "http://me:SECRET9@sonarr:8989"
            sonarr_api_key = "SECRET10"
            "#,
        )
        .unwrap();
        let mut out = toml_to_json(&file);
        mask_secrets(&mut out);
        let shown = out.to_string();
        assert!(!shown.contains("SECRET"), "{shown}");
        // What is not a secret stays readable.
        assert!(shown.contains("hydra.example") && shown.contains("de-1"));
    }
}
