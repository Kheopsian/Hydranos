//! Taking a library over from another client.
//!
//! Two sources, one job. qBittorrent hands its library over through its Web
//! API (a list, then one `.torrent` per hash); Transmission cannot, so its
//! config folder is read instead (`torrents/` beside `resume/`). Both are
//! turned into the same `Candidate` list, previewed by the same function and
//! imported by the same runner, so the two wizards cannot drift apart.
//!
//! Runs as a task, not on the request: a qBittorrent with 200k torrents takes
//! a long time to walk, and the call that starts it returns a job id.
//!
//! The order matters and is not obvious. Categories are created first, before
//! a single torrent is added, because a torrent added to a category that does
//! not exist yet lands in the default save path -- and moving it afterwards
//! means copying the data it was supposed to already be sitting on.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use typhon_engine::torrent::AddDates;

/// Where to reach the client we are taking over from.
///
/// Kept in memory by a finished job that had failures, so "retry the failed
/// ones" does not ask for the password again. Never written anywhere, and gone
/// with the next import or a restart.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct QbitCreds {
    pub url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    /// Accept the WebUI's HTTPS certificate without checking it (`insecure`
    /// in the body, "Trust this certificate" in the wizard). Off unless the
    /// user ticks it, and it only reaches the client built for this import:
    /// nothing else Hydranos connects to stops checking. Kept with the rest
    /// of the credentials, so a retry of the failed ones connects the same way.
    #[serde(default)]
    pub insecure: bool,
}

/// qBittorrent's "follow the global limit" for the share limits, and what a
/// row without the field means (older qBit has no inactive limit).
fn follow() -> i64 {
    -2
}

fn follow_ratio() -> f64 {
    -2.0
}

/// One torrent as qBittorrent describes it (`/api/v2/torrents/info`).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct QbitTorrent {
    pub hash: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub save_path: String,
    /// The file or folder the torrent's data is, absolute. Empty on qBit
    /// older than 4.2, where `save_path`/`name` is the same thing.
    #[serde(default)]
    pub content_path: String,
    /// The torrent's folder while it downloads: qBittorrent's incomplete
    /// folder, where it keeps the data until it is complete and moves it to
    /// `save_path`. Empty when that folder is not used.
    #[serde(default)]
    pub download_path: String,
    #[serde(default)]
    pub progress: f64,
    /// `pausedUP`, `stoppedDL`, `uploading`... Only the paused/stopped family
    /// matters here.
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub uploaded: u64,
    #[serde(default)]
    pub downloaded: u64,
    /// Comma-separated, as qBit sends it.
    #[serde(default)]
    pub tags: String,
    /// Unix seconds. `completion_on` is 0 or negative until it completes.
    #[serde(default)]
    pub added_on: i64,
    #[serde(default)]
    pub completion_on: i64,
    /// Bytes of every file in the torrent, wanted or not.
    #[serde(default)]
    pub total_size: u64,
    /// Bytes of the files it downloads: under `total_size` when some are set
    /// to "do not download". `None` for a row without the field.
    #[serde(default)]
    pub size: Option<u64>,
    /// -2 follows the global limit, -1 none, else the ratio.
    #[serde(default = "follow_ratio")]
    pub ratio_limit: f64,
    /// Minutes, -2 / -1 as above.
    #[serde(default = "follow")]
    pub seeding_time_limit: i64,
    /// Minutes, -2 / -1 as above. qBittorrent 4.6 and later only.
    #[serde(default = "follow")]
    pub inactive_seeding_time_limit: i64,
    /// Bytes per second; 0 or -1: none. -2 for a row without the field.
    #[serde(default = "follow")]
    pub up_limit: i64,
    #[serde(default = "follow")]
    pub dl_limit: i64,
    #[serde(default)]
    pub seq_dl: bool,
    #[serde(default)]
    pub f_l_piece_prio: bool,
    #[serde(default)]
    pub force_start: bool,
    #[serde(default)]
    pub super_seeding: bool,
    #[serde(default)]
    pub auto_tmm: bool,
    /// Queue position, 1 first; 0 or negative when queueing is off.
    #[serde(default)]
    pub priority: i64,
}

impl Default for QbitTorrent {
    fn default() -> Self {
        Self {
            hash: String::new(),
            name: String::new(),
            category: String::new(),
            save_path: String::new(),
            content_path: String::new(),
            download_path: String::new(),
            progress: 0.0,
            state: String::new(),
            uploaded: 0,
            downloaded: 0,
            tags: String::new(),
            added_on: 0,
            completion_on: 0,
            total_size: 0,
            size: None,
            ratio_limit: follow_ratio(),
            seeding_time_limit: follow(),
            inactive_seeding_time_limit: follow(),
            up_limit: follow(),
            dl_limit: follow(),
            seq_dl: false,
            f_l_piece_prio: false,
            force_start: false,
            super_seeding: false,
            auto_tmm: false,
            priority: 0,
        }
    }
}

/// How far an import has got, as the wizard's progress screen reads it.
///
/// `done` counts every torrent dealt with, whatever happened to it, so the bar
/// reaches the end; the five outcomes say what that was.
#[derive(Default)]
pub struct Progress {
    pub phase: std::sync::RwLock<String>,
    pub total: AtomicUsize,
    pub done: AtomicUsize,
    /// Added complete, data trusted, seeding.
    pub seeded: AtomicUsize,
    /// Added incomplete (or with its data not found): checked, then resumed.
    pub downloading: AtomicUsize,
    /// Added in a folder of its own: another torrent already holds files at
    /// its path with other bytes (a repack under the same name). Not trusted,
    /// left stopped; `isolations` says where each went.
    pub isolated: AtomicUsize,
    pub isolations: std::sync::Mutex<Vec<Isolation>>,
    /// Already in Hydranos.
    pub skipped: AtomicUsize,
    pub failed: AtomicUsize,
    /// The source client's upload counters carried by the torrents that went
    /// in (seeded or resumed). What the provenance record reports.
    pub carried_uploaded: AtomicU64,
    /// Of the added ones, how many were left stopped (the wizard's default).
    /// The outcome counts above say what the data was; this says whether it
    /// is announcing -- 4.3 printed "7821 seeding" over 7997 stopped torrents.
    pub stopped: AtomicUsize,
    /// Each torrent that did not go in, and why. What the "retry" acts on.
    pub failures: std::sync::Mutex<Vec<Failure>>,
    /// What a retry needs: the failed candidates and how to reach their
    /// source. Taken (not cloned) by the retry, so the password does not
    /// outlive the job that needed it.
    pub retry: std::sync::Mutex<Option<RetryKit>>,
    pub finished: AtomicBool,
    /// Candidates the job never tried because qBittorrent stopped answering.
    /// They are in the retry kit, not in `failures`.
    pub not_attempted: AtomicUsize,
    /// The first torrent whose export got no answer after others had been
    /// exported: the likely trigger. Empty when there is none.
    pub stalled_at: std::sync::RwLock<String>,
    /// The last torrent exported before `stalled_at`. The other candidate:
    /// qBittorrent may have stalled right AFTER answering for it, and then the
    /// first unanswered one is only a victim.
    pub last_ok: std::sync::RwLock<String>,
    pub error: std::sync::RwLock<String>,
    pub current: std::sync::RwLock<String>,
}

/// One torrent an import could not add.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Failure {
    pub name: String,
    pub hash: String,
    pub error: String,
}

/// One torrent an import placed in a folder of its own.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Isolation {
    pub name: String,
    /// The folder it went to instead of the one the source client used.
    pub save_path: String,
}

/// Everything a retry of the failed torrents needs.
///
/// The candidates are what the source said when the failed job listed it. A
/// qBittorrent retry lists it again ([`refresh`]) rather than trusting them:
/// the user may have moved data or removed torrents since.
#[derive(Debug, Clone)]
pub struct RetryKit {
    pub cands: Vec<Candidate>,
    /// Set when the candidates come from qBittorrent.
    pub creds: Option<QbitCreds>,
    pub choices: Choices,
}

impl RetryKit {
    /// The folders a retry offers to remap, each with where the failed job
    /// mapped it: a failure is often a wrong mapping, and the retry is where
    /// it gets fixed. The mapped folders are offered too, so a mapping that
    /// covers a torrent moved since in qBittorrent is not lost with the rest.
    pub fn paths(&self) -> Vec<(String, String)> {
        let saved = self.cands.iter().map(|c| c.save_path.as_str());
        path_prefixes(saved.chain(self.choices.path_map.keys().map(String::as_str)))
            .into_iter()
            .map(|p| {
                let to = map_path(&p, &self.choices.path_map);
                (p, to)
            })
            .collect()
    }
}

/// What a retry may change. Absent: as the failed job had it.
#[derive(Debug, Default, serde::Deserialize)]
pub struct RetryChoices {
    /// Replaces the failed job's mapping whole.
    #[serde(default)]
    pub path_map: Option<BTreeMap<String, String>>,
}

impl RetryChoices {
    /// The failed job's choices with this retry's changes on top.
    pub fn apply(self, mut choices: Choices) -> Choices {
        if let Some(map) = self.path_map {
            choices.path_map = map;
        }
        choices
    }
}

/// What a failure says for a torrent qBittorrent no longer holds.
pub const GONE_FROM_QBIT: &str = "no longer in qBittorrent";

/// The failed candidates as qBittorrent describes them now.
///
/// Each qBittorrent candidate is rebuilt from its current row in `rows` (the
/// `torrents/info` listing): save path, category, state, progress and counters
/// may all have changed since the failed job listed them. One with no row any
/// more is not retried: it comes back as a failure saying it is gone, rather
/// than as an export that fails with a bare 404. Other sources are kept as
/// they are.
pub fn refresh(cands: Vec<Candidate>, rows: &[QbitTorrent]) -> (Vec<Candidate>, Vec<Failure>) {
    let now: std::collections::HashMap<String, &QbitTorrent> = rows
        .iter()
        .map(|r| (r.hash.to_ascii_lowercase(), r))
        .collect();
    let mut fresh = Vec::with_capacity(cands.len());
    let mut gone = Vec::new();
    for c in cands {
        let Source::Qbit(hash) = &c.source else {
            fresh.push(c);
            continue;
        };
        match now.get(&hash.to_ascii_lowercase()) {
            Some(row) => fresh.push(Candidate::from_qbit(row)),
            None => gone.push(Failure {
                name: c.name.clone(),
                hash: hash.clone(),
                error: GONE_FROM_QBIT.to_string(),
            }),
        }
    }
    (fresh, gone)
}

/// At most this many failures travel in a status frame: the count is exact,
/// the list is for reading, and a broken mapping can fail a whole library.
const FAILURES_SHOWN: usize = 200;

impl Progress {
    pub fn set_phase(&self, phase: &str) {
        *self.phase.write().unwrap() = phase.to_string();
    }

    /// End the job on an error the whole import cannot get past.
    // No caller today. Kept, not deleted: clearing lints is not the moment to drop code.
    #[allow(dead_code)]
    pub fn fail(&self, error: String) {
        *self.error.write().unwrap() = error;
        self.set_phase("error");
        self.finished.store(true, Ordering::Relaxed);
    }

    pub fn running(&self) -> bool {
        !self.finished.load(Ordering::Relaxed)
    }

    /// Count torrents that failed before the job ran, as a retry finds the
    /// ones its source no longer holds. Done and failed, not retryable.
    pub fn fail_before_start(&self, failures: Vec<Failure>) {
        let n = failures.len();
        for f in &failures {
            tracing::warn!(name = %f.name, error = %f.error, "import: torrent not added");
        }
        self.failures.lock().unwrap().extend(failures);
        self.total.fetch_add(n, Ordering::Relaxed);
        self.done.fetch_add(n, Ordering::Relaxed);
        self.failed.fetch_add(n, Ordering::Relaxed);
    }

    pub fn as_json(&self) -> serde_json::Value {
        let retry_paths = self.retry.lock().unwrap().as_ref().map(RetryKit::paths);
        serde_json::json!({
            "phase": self.phase.read().unwrap().clone(),
            "total": self.total.load(Ordering::Relaxed),
            "done": self.done.load(Ordering::Relaxed),
            "seeded": self.seeded.load(Ordering::Relaxed),
            "downloading": self.downloading.load(Ordering::Relaxed),
            "isolated": self.isolated.load(Ordering::Relaxed),
            "isolations": self.isolations.lock().unwrap().iter().take(FAILURES_SHOWN).collect::<Vec<_>>(),
            "skipped": self.skipped.load(Ordering::Relaxed),
            "failed": self.failed.load(Ordering::Relaxed),
            "not_attempted": self.not_attempted.load(Ordering::Relaxed),
            "stalled_at": self.stalled_at.read().unwrap().clone(),
            "last_ok": self.last_ok.read().unwrap().clone(),
            "stopped": self.stopped.load(Ordering::Relaxed),
            "failures": self.failures.lock().unwrap().iter().take(FAILURES_SHOWN).collect::<Vec<_>>(),
            "retryable": retry_paths.is_some(),
            // The mapping a retry starts from, for the wizard to offer.
            "retry_paths": retry_paths
                .unwrap_or_default()
                .into_iter()
                .map(|(from, to)| serde_json::json!({"from": from, "to": to}))
                .collect::<Vec<_>>(),
            "finished": self.finished.load(Ordering::Relaxed),
            "error": self.error.read().unwrap().clone(),
            "current": self.current.read().unwrap().clone(),
        })
    }
}

/// A logged-in qBittorrent Web API session.
pub struct Qbit {
    base: String,
    client: reqwest::Client,
    /// `SID=...` or, since 5.x, `QBT_SID_<port>=...`: sent back by hand.
    /// Behind a lock because it is renewed mid-import: qBit expires a session
    /// after an hour idle by default, and a large library takes longer.
    cookie: std::sync::RwLock<String>,
    creds: QbitCreds,
    /// First wait between two export attempts; doubles each time.
    backoff: std::time::Duration,
    /// How long the library listing may take, body included. Longer than
    /// `REQUEST_TIMEOUT`: a large library is hundreds of MB of JSON.
    list_timeout: std::time::Duration,
}

/// How long one request to qBittorrent may take before it counts as lost.
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long the whole library listing may take, body included. qBittorrent
/// sends about 1.5 KB per torrent, so 200k torrents is hundreds of MB; the
/// 30 s per-request limit cannot cover that. Gzip (on the client) shrinks it
/// several-fold (the listing asks for gzip), and this bound covers what is left.
const LISTING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// Why an export failed: the text, and whether qBittorrent answered at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportError {
    pub message: String,
    /// The request never got an answer (timeout, refused, reset, unreachable).
    /// A 409 or a 500 is an answer, so qBittorrent is up: not this.
    pub network: bool,
    /// The session expired and logging in again was refused. Every further
    /// login counts towards qBittorrent's ban, so the job stops on the first.
    pub login_refused: bool,
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// An error and everything under it: `A: B: C`.
///
/// reqwest's own message is "error sending request for url (...)" and nothing
/// more; whether that was a timeout, a refusal or a reset is in the sources.
/// A source whose text the parent already carries is not repeated.
fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(s) = cur {
        let t = s.to_string();
        if !t.is_empty() && !out.contains(&t) {
            out.push_str(": ");
            out.push_str(&t);
        }
        cur = s.source();
    }
    out
}

/// The TLS error under a failed request, when the cause was the server's
/// certificate.
///
/// rustls' error sits inside an `io::Error`, whose `source()` skips the error
/// it wraps (and hyper wraps it in a second one), so each `io::Error` on the
/// chain is opened with `get_ref` until something else comes out.
fn refused_certificate<'a>(e: &'a (dyn std::error::Error + 'static)) -> Option<&'a rustls::Error> {
    let mut cur = Some(e);
    while let Some(err) = cur {
        let mut inner = Some(err);
        while let Some(x) = inner {
            if let Some(t @ rustls::Error::InvalidCertificate(_)) =
                x.downcast_ref::<rustls::Error>()
            {
                return Some(t);
            }
            inner = x
                .downcast_ref::<std::io::Error>()
                .and_then(|io| io.get_ref())
                .map(|b| b as &(dyn std::error::Error + 'static));
        }
        cur = err.source();
    }
    None
}

/// Why the login request got no answer, said so the user can act on it.
///
/// A WebUI on HTTPS usually has a self-signed certificate, which is refused
/// like any certificate no authority vouches for. reqwest's own text for that
/// is "error sending request", the same as a host that is down; this one says
/// it is the certificate, and the two ways past it.
fn send_failure(base: &str, e: &reqwest::Error) -> String {
    match refused_certificate(e) {
        Some(tls) => format!(
            "qBittorrent at {base} answered with an HTTPS certificate this system does not trust \
             ({tls}). A self-signed certificate, the usual one on a qBittorrent WebUI, is refused \
             this way. If this is your own qBittorrent, tick \"Trust this qBittorrent's \
             certificate\" (\"insecure\": true) and try again, or use its http:// address."
        ),
        None => format!("cannot reach qBittorrent at {base}: {e}"),
    }
}

/// Longest stretch of qBittorrent's own answer kept in an error.
const BODY_SHOWN: usize = 200;

/// qBittorrent's answer body, on one line and capped.
fn trimmed_body(body: &str) -> String {
    let one: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > BODY_SHOWN {
        let cut: String = one.chars().take(BODY_SHOWN).collect();
        format!("{cut}...")
    } else {
        one
    }
}

/// The most read of an answer that is only ever shown or matched: a login
/// reply, a version, the body of an error.
const MAX_SHORT_BODY: usize = 64 * 1024;
/// The category list.
const MAX_CATEGORIES_BODY: usize = 16 << 20;
/// One exported `.torrent`: what an add accepts.
const MAX_EXPORT_BODY: usize = 64 << 20;
/// The whole torrent listing, as received and once decompressed. Hundreds of
/// MB on a very large library.
const MAX_LIST_BODY: usize = 1 << 30;

/// Why a body was not read whole.
#[derive(Debug)]
pub(crate) enum BodyError {
    Network(reqwest::Error),
    TooLarge(usize),
}

impl std::fmt::Display for BodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BodyError::Network(e) => write!(f, "{}", error_chain(e)),
            BodyError::TooLarge(max) => write!(f, "larger than {max} bytes"),
        }
    }
}

/// A body of at most `max` bytes: the other end is whatever answers at the
/// address typed in, and nothing past the cap is held.
pub(crate) async fn body_within(
    mut resp: reqwest::Response,
    max: usize,
) -> Result<Vec<u8>, BodyError> {
    if resp.content_length().is_some_and(|n| n > max as u64) {
        return Err(BodyError::TooLarge(max));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(BodyError::Network)? {
        if chunk.len() > max - out.len() {
            return Err(BodyError::TooLarge(max));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// The start of a body, as text; empty when it cannot be read.
async fn short_text(mut resp: reqwest::Response) -> String {
    let mut out = Vec::new();
    while out.len() < MAX_SHORT_BODY {
        let Ok(Some(chunk)) = resp.chunk().await else {
            break;
        };
        let room = MAX_SHORT_BODY - out.len();
        out.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decompress at most `max` bytes.
fn gunzip_within(body: &[u8], max: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(body)
        .take(max as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() > max {
        return Err(format!("larger than {max} bytes once decompressed"));
    }
    Ok(out)
}

/// Consecutive torrents whose export got no answer at all before the job
/// stops asking.
///
/// Each one has already used every attempt (four, with backoff) and, against
/// a qBittorrent that hangs, 30 s per attempt: about two minutes. One is a
/// blip, two can be a restart that overlapped; three in a row on different
/// torrents is a client that is gone, and every further one costs another two
/// minutes to learn it. Small enough that a dead client costs minutes rather
/// than hours, large enough that a passing hiccup does not abandon a library.
const NETWORK_STOP_AFTER: usize = 3;

/// Attempts at one `.torrent` before the torrent is counted as failed.
const EXPORT_ATTEMPTS: u32 = 4;

/// What to do after a failed export.
#[derive(Debug, PartialEq, Eq)]
enum Retry {
    /// Transient: the connection, a 5xx, a 429. Wait and try again.
    Later,
    /// The session is gone (401/403): log in again, then try again.
    Relogin,
    /// Asking again will not change the answer.
    Never,
}

/// How an export status is handled.
///
/// A 409 from qBittorrent's export is "no metadata yet": a magnet that never
/// finished fetching its info dict. Nothing to import until it has.
fn export_retry(status: u16) -> Retry {
    match status {
        401 | 403 => Retry::Relogin,
        429 | 500..=599 => Retry::Later,
        _ => Retry::Never,
    }
}

/// Why a login failed: qBittorrent refused it (`refused`), or it never
/// answered (a send error, which is a network failure).
#[derive(Debug)]
struct LoginFailure {
    message: String,
    refused: bool,
}

/// The WebAPI version that added `/api/v2/torrents/export` (qBittorrent 4.5).
const EXPORT_WEBAPI: (u32, u32, u32) = (2, 8, 11);

/// `2.8.11` as its three numbers; `None` for anything else.
fn webapi_version(body: &str) -> Option<(u32, u32, u32)> {
    let mut parts = body.trim().split('.');
    let mut num = || parts.next()?.parse::<u32>().ok();
    let v = (num()?, num()?, num()?);
    if parts.next().is_some() {
        return None;
    }
    Some(v)
}

/// Did qBittorrent accept the login?
///
/// Two protocols in the wild, measured against 5.2.3 on 2026-10-02: up to 4.x
/// a 200 with the body `Ok.` (and `Fails.`, also with a 200, for a refusal);
/// 5.x answers a 204 with an EMPTY body, and a 401 for a refusal. Matching on
/// "Ok." alone refused every correct password on 5.x.
fn login_accepted(status: u16, body: &str) -> bool {
    (200..300).contains(&status) && body.trim() != "Fails."
}

impl Qbit {
    /// Log in and keep the session cookie.
    ///
    /// qBittorrent refuses a login without a Referer matching its own address:
    /// it is a CSRF guard, and without the header the answer is "Fails." with
    /// a 200, which reads as success to anything that only checks the status.
    pub async fn login(creds: &QbitCreds) -> Result<Self, String> {
        Self::login_with_timeout(creds, REQUEST_TIMEOUT).await
    }

    /// `login` with the per-request timeout chosen by the caller.
    pub async fn login_with_timeout(
        creds: &QbitCreds,
        timeout: std::time::Duration,
    ) -> Result<Self, String> {
        let base = creds.url.trim().trim_end_matches('/').to_string();
        if base.is_empty() {
            return Err("empty qBittorrent URL".into());
        }
        // A bare host:port is what most people paste; reqwest needs a scheme.
        let base = if base.contains("://") {
            base
        } else {
            format!("http://{base}")
        };
        // An address that cannot be read is left to the request, which says so.
        let parsed = reqwest::Url::parse(&base).ok();
        // The API paths are added to it: after a `?` or a `#` they would not be
        // part of the path, and another page would be asked for.
        if parsed
            .as_ref()
            .is_some_and(|u| u.query().is_some() || u.fragment().is_some())
        {
            return Err(
                "the qBittorrent URL must be the address of its WebUI alone, without ? or #".into(),
            );
        }
        let host = parsed.and_then(|u| u.host_str().map(str::to_string));
        let mut builder = reqwest::Client::builder()
            .timeout(timeout)
            // A proxy may send http to https, or to another port: the same
            // host is followed. The credentials and the session are for the
            // host the user named, and for no other.
            .redirect(reqwest::redirect::Policy::custom(move |next| {
                if next.previous().len() > 10 {
                    next.error("too many redirects")
                } else if next.url().host_str() == host.as_deref() {
                    next.follow()
                } else {
                    next.stop()
                }
            }));
        if creds.insecure {
            // The user said to trust this WebUI's certificate (a self-signed
            // one, as most are). Scoped to this client, which talks to that
            // qBittorrent only.
            tracing::warn!(url = %base, "qBittorrent import: certificate checks are off for this connection, as asked");
            builder = builder.danger_accept_invalid_certs(true);
        }
        let client = builder.build().map_err(|e| format!("http client: {e}"))?;
        let cookie = Self::authenticate(&client, &base, creds)
            .await
            .map_err(|e| e.message)?;
        Ok(Self {
            base,
            client,
            cookie: std::sync::RwLock::new(cookie),
            creds: creds.clone(),
            backoff: std::time::Duration::from_secs(1),
            list_timeout: LISTING_TIMEOUT,
        })
    }

    /// The credentials this session logged in with, for a later retry.
    pub fn creds(&self) -> &QbitCreds {
        &self.creds
    }

    /// Refuse a qBittorrent that cannot export a `.torrent`.
    ///
    /// Before 4.5 there is no `/torrents/export`: every torrent would fail with
    /// a 404 after the whole library had been asked for. So it is said up
    /// front. A version that cannot be read, or a check that cannot reach the
    /// client, is not a refusal: the export reports its own errors.
    pub async fn check_export_supported(&self) -> Result<(), String> {
        let Ok(resp) = self.get("/api/v2/app/webapiVersion").send().await else {
            return Ok(());
        };
        let status = resp.status().as_u16();
        if status == 404 {
            return Err(
                "qBittorrent is older than 4.5 and cannot export torrents; import needs 4.5 or newer"
                    .into(),
            );
        }
        if !(200..300).contains(&status) {
            return Ok(());
        }
        let body = short_text(resp).await;
        match webapi_version(&body) {
            Some(v) if v < EXPORT_WEBAPI => Err(format!(
                "qBittorrent's WebAPI {} is older than {}.{}.{} and cannot export torrents; import needs qBittorrent 4.5 or newer",
                body.trim(),
                EXPORT_WEBAPI.0,
                EXPORT_WEBAPI.1,
                EXPORT_WEBAPI.2
            )),
            _ => Ok(()),
        }
    }

    /// Log in again on the same client, after qBit dropped the session.
    async fn relogin(&self) -> Result<(), LoginFailure> {
        let cookie = Self::authenticate(&self.client, &self.base, &self.creds).await?;
        *self.cookie.write().unwrap() = cookie;
        Ok(())
    }

    /// POST the login form; the session cookie on success.
    async fn authenticate(
        client: &reqwest::Client,
        base: &str,
        creds: &QbitCreds,
    ) -> Result<String, LoginFailure> {
        let body = format!(
            "username={}&password={}",
            urlencoding(&creds.username),
            urlencoding(&creds.password)
        );
        let resp = client
            .post(format!("{base}/api/v2/auth/login"))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Referer", base)
            .body(body)
            .send()
            .await
            .map_err(|e| LoginFailure {
                message: send_failure(base, &e),
                refused: false,
            })?;

        let status = resp.status().as_u16();
        // The session cookie, carried by hand rather than by a cookie jar:
        // 5.x names it `QBT_SID_<port>`, and a jar keyed on a dotless docker
        // hostname (`qbittorrent:8080`) is exactly where jars disagree.
        let cookie = resp
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|v| v.split(';').next())
            .filter(|kv| kv.contains("SID"))
            .collect::<Vec<_>>()
            .join("; ");
        let text = short_text(resp).await;
        if !login_accepted(status, &text) {
            // Never the answer itself: whatever is at that address wrote it,
            // and it may not be a qBittorrent. Its one known refusal is named.
            let why = match status {
                200..=299 => "Fails. (wrong username or password)".to_string(),
                300..=399 => {
                    format!("http {status} (a redirect to another host is not followed)")
                }
                401 => "http 401 (wrong username or password)".to_string(),
                403 => "http 403 (qBittorrent answers this to an address it has banned \
                        after too many failed logins)"
                    .to_string(),
                _ => format!("http {status}"),
            };
            return Err(LoginFailure {
                message: format!("qBittorrent refused the login: {why}"),
                refused: true,
            });
        }
        Ok(cookie)
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        let req = self
            .client
            .get(format!("{}{path}", self.base))
            .header("Referer", &self.base);
        let cookie = self.cookie.read().unwrap().clone();
        if cookie.is_empty() {
            req
        } else {
            req.header(reqwest::header::COOKIE, cookie)
        }
    }

    /// Its category list, name to save path. Never fails: the list only adds
    /// categories without torrents and the listed paths, so any error logs a
    /// warning and gives an empty map, and the import goes on from the torrents.
    pub async fn categories(&self) -> BTreeMap<String, String> {
        let resp = match self.get("/api/v2/torrents/categories").send().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("qBittorrent category list: {e}");
                return BTreeMap::new();
            }
        };
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            tracing::warn!("qBittorrent category list: http {status}");
            return BTreeMap::new();
        }
        // A loose value, not a struct: newer versions add fields of other types.
        let parsed = body_within(resp, MAX_CATEGORIES_BODY)
            .await
            .map_err(|e| e.to_string())
            .and_then(|b| {
                serde_json::from_slice::<BTreeMap<String, serde_json::Value>>(&b)
                    .map_err(|e| e.to_string())
            });
        match parsed {
            Ok(m) => m
                .into_iter()
                .map(|(name, v)| {
                    let path = v
                        .get("savePath")
                        .and_then(|p| p.as_str())
                        .unwrap_or("")
                        .to_string();
                    (name, path)
                })
                .collect(),
            Err(e) => {
                tracing::warn!("qBittorrent category list: {e}");
                BTreeMap::new()
            }
        }
    }

    /// Every torrent it holds.
    ///
    /// One request under `list_timeout`, which covers the body too. The
    /// request asks for gzip, and the body is decoded here: the gzip support
    /// of reqwest is not switched on, because that would add
    /// `Accept-Encoding` to every other client in the binary (trackers, RSS,
    /// the updater), and only this listing is large enough to need it.
    pub async fn torrents(&self) -> Result<Vec<QbitTorrent>, String> {
        let resp = self
            .get("/api/v2/torrents/info")
            .header(reqwest::header::ACCEPT_ENCODING, "gzip")
            .timeout(self.list_timeout)
            .send()
            .await
            .map_err(|e| format!("torrents/info: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("torrents/info: http {}", resp.status()));
        }
        let gzipped = resp
            .headers()
            .get(reqwest::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("gzip"));
        let body = body_within(resp, MAX_LIST_BODY)
            .await
            .map_err(|e| format!("torrents/info body: {e}"))?;
        // Decoding and parsing hundreds of MB is CPU work: off the runtime.
        tokio::task::spawn_blocking(move || {
            // An uncompressed body is parsed where it lies, not copied first.
            let json: std::borrow::Cow<'_, [u8]> = if gzipped {
                gunzip_within(&body, MAX_LIST_BODY)
                    .map_err(|e| format!("torrents/info gzip: {e}"))?
                    .into()
            } else {
                body[..].into()
            };
            serde_json::from_slice(&json).map_err(|e| format!("torrents/info body: {e}"))
        })
        .await
        .map_err(|e| format!("torrents/info body: {e}"))?
    }

    /// The .torrent file for one hash.
    ///
    /// Retried: on a library of thousands, a qBittorrent that is busy (or
    /// restarting, or behind a flaky VPN) drops a few requests, and 4.3 counted
    /// each of those as a torrent that could not be imported. A session that
    /// expired mid-import is renewed rather than failing everything after it.
    pub async fn export(&self, hash: &str) -> Result<Vec<u8>, ExportError> {
        self.fetch("export", hash).await
    }

    /// The torrent's files with their priorities, retried like the export.
    pub async fn files(&self, hash: &str) -> Result<Vec<QbitFile>, ExportError> {
        let body = self.fetch("files", hash).await?;
        serde_json::from_slice(&body).map_err(|e| ExportError {
            message: format!("files {hash}: {e}"),
            network: false,
            login_refused: false,
        })
    }

    /// `/api/v2/torrents/<what>` for one hash, retried.
    async fn fetch(&self, what: &str, hash: &str) -> Result<Vec<u8>, ExportError> {
        let mut last = ExportError {
            message: String::new(),
            network: false,
            login_refused: false,
        };
        let mut wait = self.backoff;
        for attempt in 1..=EXPORT_ATTEMPTS {
            let (err, retry) = match self.fetch_once(what, hash).await {
                Ok(bytes) => return Ok(bytes),
                Err(x) => x,
            };
            last = err;
            match retry {
                Retry::Never => return Err(last),
                Retry::Relogin => {
                    if let Err(e) = self.relogin().await {
                        if e.refused {
                            // Retrying with the same credentials cannot succeed
                            // and only adds failed logins: stop here.
                            return Err(ExportError {
                                message: format!("{}; login again: {}", last.message, e.message),
                                network: false,
                                login_refused: true,
                            });
                        }
                        // No answer to the login: a network failure, retried
                        // like the others.
                        last.network = true;
                        last.message = format!("{}; login again: {}", last.message, e.message);
                    }
                }
                Retry::Later => {}
            }
            if attempt < EXPORT_ATTEMPTS {
                tokio::time::sleep(wait).await;
                wait *= 2;
            }
        }
        last.message = format!(
            "{} (gave up after {EXPORT_ATTEMPTS} attempts)",
            last.message
        );
        Err(last)
    }

    async fn fetch_once(&self, what: &str, hash: &str) -> Result<Vec<u8>, (ExportError, Retry)> {
        let lost = |part: &str, e: reqwest::Error| {
            (
                ExportError {
                    message: format!("{what} {hash}{part}: {}", error_chain(&e)),
                    network: true,
                    login_refused: false,
                },
                Retry::Later,
            )
        };
        let resp = self
            .get(&format!(
                "/api/v2/torrents/{what}?hash={}",
                urlencoding(hash)
            ))
            .send()
            .await
            .map_err(|e| lost("", e))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            // qBittorrent says why in the body: a 409 is "no metadata yet" for
            // a magnet, but 5.x also answers it for a hybrid torrent whose
            // piece layer is invalid. Show what it said, not our guess.
            let body = trimmed_body(&short_text(resp).await);
            let why = match (status, body.is_empty()) {
                // qBittorrent's 404 here is an unknown hash: say what that means.
                (404, _) => format!(": {GONE_FROM_QBIT}"),
                (_, false) => format!(": {body}"),
                (409, true) => " (no body; for a magnet this is no metadata yet)".to_string(),
                (_, true) => String::new(),
            };
            return Err((
                ExportError {
                    message: format!("{what} {hash}: http {status}{why}"),
                    network: false,
                    login_refused: false,
                },
                export_retry(status),
            ));
        }
        body_within(resp, MAX_EXPORT_BODY)
            .await
            .map_err(|e| match e {
                BodyError::Network(e) => lost(" body", e),
                // Asking again gets the same file.
                too_large => (
                    ExportError {
                        message: format!("{what} {hash} body: {too_large}"),
                        network: false,
                        login_refused: false,
                    },
                    Retry::Never,
                ),
            })
    }
}

/// Where a candidate's `.torrent` comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Exported from qBittorrent by hash, at import time.
    Qbit(String),
    /// A file already on disk (Transmission's `torrents/`).
    File(PathBuf),
}

/// One torrent to take over, whichever client it comes from.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub name: String,
    /// Empty: none.
    pub category: String,
    /// Where the source client keeps it, in the source client's view.
    pub save_path: String,
    /// The torrent's file or folder, in the source client's view: what the
    /// data check looks for.
    pub content: String,
    /// The source client's folder for torrents still downloading (qBittorrent's
    /// `download_path`), in its view. Empty: none.
    pub incomplete_dir: String,
    pub complete: bool,
    /// Stopped in the source client. Stays stopped here.
    pub stopped: bool,
    pub uploaded: u64,
    pub downloaded: u64,
    pub tags: Vec<String>,
    pub source: Source,
    /// The torrent's total size in bytes; 0 when the source did not say.
    pub size: u64,
    /// The source does not download some of its files: which ones is asked
    /// when it is added. `complete` then speaks of the others only.
    pub skips_files: bool,
    /// One priority per file, 0 for one not to download, where the source says
    /// it beforehand. Empty: all normal, or asked when it is added.
    pub file_prio: Vec<u8>,
    /// What the source client set on this torrent besides where it is.
    pub settings: Settings,
    /// When the source client got and completed it.
    pub dates: AddDates,
}

/// The dates a source client gives, or none where it gives nothing usable: an
/// unset date is 0 or negative (or `u32::MAX`, from old qBittorrent versions),
/// and one in the future would make every age negative.
fn source_dates(added: i64, completed: i64, now: i64) -> AddDates {
    let usable = |t: i64| Some(t).filter(|t| (1..=now).contains(t));
    AddDates {
        added: usable(added),
        completed: usable(completed),
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// One file of a torrent as qBittorrent lists it (`/api/v2/torrents/files`),
/// in the order of the .torrent, padding files left out.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct QbitFile {
    #[serde(default)]
    pub size: u64,
    #[serde(default = "follow_priority")]
    pub priority: i64,
}

fn follow_priority() -> i64 {
    i64::from(typhon_engine::torrent::piece_picker::PRIO_NORMAL)
}

/// The priority of each of the torrent's files (`sizes`, in its own order)
/// from qBittorrent's list. `None` when the two lists are not of the same
/// files: a skip put on the wrong file would fetch what the user refused.
fn file_priorities(listed: &[QbitFile], sizes: &[u64]) -> Option<Vec<u8>> {
    use typhon_engine::torrent::piece_picker::{is_valid_file_priority, PRIO_NORMAL};
    if listed.len() != sizes.len() || listed.iter().zip(sizes).any(|(f, s)| f.size != *s) {
        return None;
    }
    Some(
        listed
            .iter()
            .map(|f| {
                u8::try_from(f.priority)
                    .ok()
                    .filter(|p| is_valid_file_priority(*p))
                    .unwrap_or(PRIO_NORMAL)
            })
            .collect(),
    )
}

/// The per-torrent settings an import carries over, and the ones it counts
/// as left behind. Everything `None` / false: the engine's own behaviour.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Settings {
    /// Share ratio at which seeding stops. `None`: follow the engine's.
    /// `Some(-1.0)`: no limit, whatever the engine says.
    pub ratio: Option<f64>,
    /// Minutes of seeding. Same `None` / `Some(-1)` meaning.
    pub seeding_minutes: Option<i64>,
    /// Minutes without upload. Same meaning.
    pub inactive_minutes: Option<i64>,
    /// Bytes per second; `None`: no cap.
    pub up_cap: Option<u64>,
    pub dl_cap: Option<u64>,
    pub sequential: bool,
    pub first_last: bool,
    // Not carried; kept only so the preview can say how many torrents had them.
    pub force_start: bool,
    pub super_seeding: bool,
    pub auto_tmm: bool,
    /// The source's queue position (1 first); 0 when it had none.
    pub queue_position: i64,
}

impl Settings {
    fn from_qbit(t: &QbitTorrent) -> Self {
        // qBit: -2 follows the global limit, -1 is no limit. A 0 ratio or 0
        // minutes would stop the seed the moment it is checked, which is
        // never what an imported library should do, so 0 reads as no limit.
        let ratio = if !t.ratio_limit.is_finite() || t.ratio_limit < -1.5 {
            None
        } else if t.ratio_limit <= 0.0 {
            Some(-1.0)
        } else {
            Some(t.ratio_limit)
        };
        let minutes = |v: i64| match v {
            v if v <= -2 => None,
            v if v <= 0 => Some(-1),
            v => Some(v),
        };
        // 0 and -1 are both "no cap" in qBit's listing.
        let cap = |v: i64| u64::try_from(v).ok().filter(|&n| n > 0);
        Self {
            ratio,
            seeding_minutes: minutes(t.seeding_time_limit),
            inactive_minutes: minutes(t.inactive_seeding_time_limit),
            up_cap: cap(t.up_limit),
            dl_cap: cap(t.dl_limit),
            sequential: t.seq_dl,
            first_last: t.f_l_piece_prio,
            force_start: t.force_start,
            super_seeding: t.super_seeding,
            auto_tmm: t.auto_tmm,
            queue_position: t.priority.max(0),
        }
    }

    fn has_limits(&self) -> bool {
        self.ratio.is_some()
            || self.seeding_minutes.is_some()
            || self.inactive_minutes.is_some()
            || self.up_cap.is_some()
            || self.dl_cap.is_some()
    }
}

impl Candidate {
    pub fn from_qbit(t: &QbitTorrent) -> Self {
        let content = if !t.content_path.is_empty() {
            t.content_path.clone()
        } else {
            join(&t.save_path, &t.name)
        };
        Self {
            name: t.name.clone(),
            category: t.category.clone(),
            save_path: t.save_path.clone(),
            content,
            incomplete_dir: t.download_path.clone(),
            // qBit reports 1 exactly when every wanted piece is there.
            complete: t.progress >= 1.0,
            stopped: t.state.starts_with("paused") || t.state.starts_with("stopped"),
            uploaded: t.uploaded,
            downloaded: t.downloaded,
            tags: t
                .tags
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect(),
            source: Source::Qbit(t.hash.clone()),
            size: t.total_size,
            skips_files: t.size.is_some_and(|s| s < t.total_size),
            file_prio: Vec::new(),
            settings: Settings::from_qbit(t),
            dates: source_dates(t.added_on, t.completion_on, unix_now()),
        }
    }
}

/// `name` inside `dir`, written the way `dir` is: `C:\dl` gives `C:\dl\name`
/// and `/dl` gives `/dl/name`, whatever this node runs on. `dir` is a path in
/// the source client's view, which may be another platform's.
fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        return name.to_string();
    }
    // qBittorrent on Windows may report `C:/dl`: keep its `/` then.
    let sep = if windows_style(dir) && (dir.contains('\\') || !dir.contains('/')) {
        '\\'
    } else {
        '/'
    };
    format!("{}{sep}{name}", dir.trim_end_matches(separators(dir)))
}

/// A category the import creates, and where it points.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CategoryPlan {
    pub name: String,
    pub save_path: String,
}

/// The categories a set of torrents needs, and the save path each one implies.
///
/// Built before anything is added. A torrent added to a category that does not
/// exist yet goes to the default path, and putting it right afterwards means
/// moving the data it should already have been sitting on.
///
/// `listed` is the source's own category list (name to save path). A listed
/// category is created even with no torrent in it, and its listed path wins
/// over a torrent's. An empty listed path stays empty: qBittorrent means
/// `<default>/<name>` by it and Hydranos means its default root, and the
/// default is never written into it. A relative listed path is resolved by
/// qBittorrent against its own default folder, which is not known here, so it
/// counts as unlisted and the torrents' path is used.
pub fn categories_needed(
    cands: &[Candidate],
    listed: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (name, path) in listed {
        if name.is_empty() {
            continue;
        }
        if !path.is_empty() && !is_absolute_path(path) {
            tracing::warn!(
                "qBittorrent category {name:?} has a relative save path {path:?}; using its torrents' path instead"
            );
            continue;
        }
        out.insert(name.clone(), path.clone());
    }
    for c in cands {
        if c.category.is_empty() || c.save_path.is_empty() {
            continue;
        }
        // An empty listed path means "<default>/<name>" in qBittorrent but the
        // default root in Hydranos, so a category with torrents takes their
        // real path instead of writing the root in. A listed category with
        // no torrents keeps the empty path.
        // First one wins: qBittorrent allows a per-torrent path override, and
        // taking the last would let one stray torrent redefine the category
        // for every other torrent in it.
        let slot = out.entry(c.category.clone()).or_default();
        if slot.is_empty() {
            *slot = c.save_path.clone();
        }
    }
    out
}

/// Whether a path from the source is absolute on either kind of system: a
/// leading slash or backslash, or a drive letter (`C:`, `C:\`, `C:/`).
fn is_absolute_path(p: &str) -> bool {
    if p.starts_with('/') || p.starts_with('\\') {
        return true;
    }
    let b = p.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// At most this many folders are offered for mapping: past that the list is
/// not something anyone edits, so it is folded onto parent folders.
const MAX_PREFIXES: usize = 40;

/// The folders the wizard offers to remap: the distinct save paths, folded
/// onto their parents until the list is short enough to read.
pub fn path_prefixes<'a>(paths: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut set: BTreeSet<String> = paths
        .filter(|p| !p.is_empty())
        .map(|p| p.trim_end_matches(separators(p)).to_string())
        .collect();
    while set.len() > MAX_PREFIXES {
        let folded: BTreeSet<String> = set
            .iter()
            .map(|p| {
                Path::new(p)
                    .parent()
                    .map(|q| q.to_string_lossy().into_owned())
                    .filter(|q| !q.is_empty())
                    .unwrap_or_else(|| p.clone())
            })
            .collect();
        if folded == set {
            break;
        }
        set = folded;
    }
    // A folder inside another one on the list is covered by it.
    // Spellings of one Windows folder (`C:/Downloads`, `c:\downloads`) are each
    // under the other: keep the first of them, or the folder would cover itself
    // out of the list.
    let mut all: Vec<String> = Vec::new();
    for p in set {
        if !all.iter().any(|q| under(&p, q) && under(q, &p)) {
            all.push(p);
        }
    }
    let inner: Vec<bool> = all
        .iter()
        .map(|p| all.iter().any(|q| under(p, q) && !under(q, p)))
        .collect();
    all.into_iter()
        .zip(inner)
        .filter_map(|(p, inner)| (!inner).then_some(p))
        .collect()
}

/// A path written the Windows way: `C:\...`, `C:/...` or `\\server\share`.
/// The client being imported may run on Windows whatever this node runs on,
/// so this is read from the path, not from the platform.
fn windows_style(p: &str) -> bool {
    let b = p.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || p.starts_with(r"\\")
}

/// The folder separators of `p`: `\` counts only in a Windows-style path, so
/// a Linux file name holding a backslash is not split in two.
fn separators(p: &str) -> &'static [char] {
    if windows_style(p) {
        &['/', '\\']
    } else {
        &['/']
    }
}

/// `p` is `dir` or inside it, on a path-component boundary: `/data/films2` is
/// not under `/data/films`, and `C:\data\films\x` is under `C:\data\films`.
///
/// When both are Windows-style, `\` and `/` are alike and case is ignored:
/// qBittorrent reports `c:/Downloads/x` where a hand-typed mapping says
/// `C:\downloads`.
fn under(p: &str, dir: &str) -> bool {
    prefix_len(p, dir).is_some()
}

/// Bytes of `p` taken by `dir` when `p` is under it (see [`under`]).
fn prefix_len(p: &str, dir: &str) -> Option<usize> {
    let dir = dir.trim_end_matches(separators(dir));
    if dir.is_empty() {
        return Some(0);
    }
    if windows_style(dir) && windows_style(p) {
        let is_sep = |c: char| c == '/' || c == '\\';
        let mut pc = p.char_indices();
        let mut end = 0;
        for d in dir.chars() {
            let (i, c) = pc.next()?;
            let same = (is_sep(c) && is_sep(d)) || c == d || c.to_lowercase().eq(d.to_lowercase());
            if !same {
                return None;
            }
            end = i + c.len_utf8();
        }
        return match p[end..].chars().next() {
            None => Some(end),
            Some(c) if is_sep(c) => Some(end),
            _ => None,
        };
    }
    (p == dir || (p.starts_with(dir) && p[dir.len()..].starts_with(separators(dir))))
        .then_some(dir.len())
}

/// Whether `p` starts at a root (`/data`, `\\server`), and its components,
/// split on its own separators (see [`separators`]). Empty and `.`
/// components are dropped, so `/data//films/` and `/data/films` are alike.
fn components(p: &str) -> (bool, Vec<&str>) {
    let seps = separators(p);
    let parts = p
        .split(seps)
        .filter(|c| !c.is_empty() && *c != ".")
        .collect();
    (p.starts_with(seps), parts)
}

/// One component against another: case is ignored between Windows-style
/// paths, as in [`under`].
fn same_component(a: &str, b: &str, windows: bool) -> bool {
    a == b || (windows && a.to_lowercase() == b.to_lowercase())
}

/// `p` is `dir` or inside it, compared component by component on the rules
/// of the paths themselves, not of this node. An empty `dir` holds anything.
fn within(p: &str, dir: &str) -> bool {
    let windows = windows_style(p) && windows_style(dir);
    let (p_root, p_parts) = components(p);
    let (d_root, d_parts) = components(dir);
    if d_parts.is_empty() && !d_root {
        return true;
    }
    p_root == d_root
        && d_parts.len() <= p_parts.len()
        && d_parts
            .iter()
            .zip(&p_parts)
            .all(|(d, c)| same_component(c, d, windows))
}

/// `a` and `b` name the same place (see [`within`]).
fn same_path(a: &str, b: &str) -> bool {
    within(a, b) && within(b, a)
}

/// The folder holding `p`'s last component and that component, split on
/// `p`'s own separators. None when `p` is a bare name.
fn split_last(p: &str) -> Option<(&str, &str)> {
    let seps = separators(p);
    let trimmed = p.trim_end_matches(seps);
    let i = trimmed.rfind(seps)?;
    let last = &trimmed[i + 1..];
    let dir = trimmed[..i].trim_end_matches(seps);
    // A root keeps its separator: the folder of `/x` is `/`, of `C:\x` `C:\`.
    let dir = if dir.is_empty() || (windows_style(dir) && dir.len() == 2) {
        &trimmed[..=i]
    } else {
        dir
    };
    Some((dir, last))
}

/// Rewrite a source-side path to what Hydranos sees, by the longest mapped
/// folder it is under. Unmapped paths come back unchanged. The part below the
/// folder takes the separator of the folder it is mapped to: `C:\dl\films\x`
/// mapped from `C:\dl` to `/data` is `/data/films/x`.
pub fn map_path(p: &str, map: &BTreeMap<String, String>) -> String {
    let best = map
        .iter()
        .filter(|(from, to)| !from.is_empty() && !to.is_empty() && under(p, from))
        .max_by_key(|(from, _)| from.trim_end_matches(separators(from)).len());
    match best {
        Some((from, to)) => {
            let from_len = prefix_len(p, from).unwrap_or(0);
            let from = from.trim_end_matches(separators(from));
            let to_trimmed = to.trim_end_matches(separators(to));
            let rest = &p[from_len..];
            let rest = match (windows_style(from), windows_style(to)) {
                (true, false) => rest.replace('\\', "/"),
                (_, true) => rest.replace('/', "\\"),
                _ => rest.to_string(),
            };
            format!("{to_trimmed}{rest}")
        }
        None => p.to_string(),
    }
}

/// Where a torrent's data goes, given where the source client says it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// `save_path/name`, where Hydranos looks for it anyway.
    AsNamed,
    /// A single file the source keeps in a folder of its own, as qBittorrent's
    /// "Create subfolder" layout does: added with that folder as save path.
    In(String),
    /// A layout Hydranos does not reproduce -- a renamed file, a multi-file
    /// torrent without its root folder. Its data is not where it will look.
    Elsewhere,
}

/// Compare where Hydranos will look (`save_path/name`) with where the source
/// client says the data is (`content`). `name` is the torrent's own, the
/// file's for a single-file torrent; `multi_file` as the info dict says;
/// `lone_file` the path (`name/...`) of a folder torrent's only file.
///
/// Paths are compared by component, on the separators and case rules of the
/// paths themselves rather than of this node: a doubled or trailing `/` does
/// not make the same place look like another one, nor, in a Windows-style
/// path, a `\` or a capital.
pub fn placement(
    save_path: &str,
    content: &str,
    name: &str,
    multi_file: bool,
    lone_file: Option<&str>,
) -> Placement {
    if content.is_empty() || same_path(content, &join(save_path, name)) {
        return Placement::AsNamed;
    }
    // qBittorrent names the file, not the folder, of a torrent whose `files`
    // list has one entry (`save/Pack/Movie.mkv`). That file exactly: renamed,
    // it is not where Hydranos will look for it.
    if lone_file.is_some_and(|f| same_path(content, &join(save_path, f))) {
        return Placement::AsNamed;
    }
    // A folder of its own inside the save path, not any folder: one outside
    // it (qBittorrent's folder for incomplete torrents) would become the
    // torrent's home, and nothing would move it once complete.
    if !multi_file {
        if let Some((dir, file)) = split_last(content) {
            if same_component(file, name, windows_style(content)) && within(dir, save_path) {
                return Placement::In(dir.to_string());
            }
        }
    }
    Placement::Elsewhere
}

/// The ending qBittorrent gives the files of a torrent it has not finished
/// (its "Append .!qB extension to incomplete files" option).
const QBIT_PART: &str = ".!qB";

/// `content` is in the source client's folder for unfinished torrents
/// (`incomplete`), which is not where the torrent is saved once complete.
/// All three in the same view: mapped, or all as the source gives them.
///
/// A save path inside that folder would make every torrent look unfinished:
/// then the folder says nothing.
fn in_incomplete_dir(content: &str, save_path: &str, incomplete: &str) -> bool {
    !incomplete.is_empty() && under(content, incomplete) && !under(save_path, incomplete)
}

/// How one candidate is added once its torrent file is read, and the note it
/// carries when its data is not where Hydranos will look. `exists` says
/// whether a path, as Hydranos sees it, is on disk.
///
/// Elsewhere is added stopped and untrusted whatever the wizard chose: trusted,
/// it would sit in error over files it cannot find; checked and started, it
/// would download the whole payload a second time next to the copy it has.
///
/// So is a torrent qBittorrent had not finished, kept in its incomplete folder
/// and often under names ending in `.!qB`: Hydranos never renames nor moves
/// the operator's files, and a note saying "put the data there" could not be
/// followed without knowing about the ending.
pub fn plan_placed(
    c: &Candidate,
    choices: &Choices,
    exists: impl Fn(&Path) -> bool,
    name: &str,
    multi_file: bool,
    lone_file: Option<&str>,
) -> (AddPlan, Option<String>) {
    let content = content_seen(c, choices);
    let whole = exists(Path::new(&content));
    // A single file qBittorrent is still writing: only `file.mkv.!qB` exists.
    let partial = !whole && exists(Path::new(&format!("{content}{QBIT_PART}")));
    let mut p = plan(c, choices, whole);
    let unfinished = |mut p: AddPlan| {
        p.paused = true;
        p.seed_mode = false;
        let note = format!(
            "imported stopped: qBittorrent had not finished this torrent and keeps it in its incomplete folder, at {content}. Move it to {}, take the {QBIT_PART} ending off its file names if they have it, then recheck it; or start it to download it again from scratch",
            join(&p.save_path, name)
        );
        (p, Some(note))
    };
    // Before the placement: an incomplete folder inside the save path would
    // otherwise be taken for the torrent's own folder and become its home.
    let incomplete = incomplete_seen(c, choices);
    if (whole || partial) && in_incomplete_dir(&content, &p.save_path, &incomplete) {
        return unfinished(p);
    }
    match placement(&p.save_path, &content, name, multi_file, lone_file) {
        Placement::AsNamed => (p, None),
        Placement::In(dir) => {
            p.save_path = dir;
            (p, None)
        }
        Placement::Elsewhere if partial => unfinished(p),
        // Nothing there either: there is no copy to protect, and a note
        // pointing at it would send the operator looking for nothing. Added
        // as it was, which fetches it, as the source client would have.
        Placement::Elsewhere if !whole => (p, None),
        Placement::Elsewhere => {
            p.paused = true;
            p.seed_mode = false;
            let note = format!(
                "imported stopped: the source client keeps this torrent's data at {content}, not at {}. Put the data there or move the torrent to where it is, then recheck it",
                join(&p.save_path, name)
            );
            (p, Some(note))
        }
    }
}

/// Torrents whose data is looked for in the preview. A sample: on a library of
/// a million, statting every payload is minutes of disk on a cold pool.
const DATA_SAMPLE: usize = 64;

/// What the wizard shows before anything is touched.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Preview {
    pub total: usize,
    pub completed: usize,
    pub incomplete: usize,
    pub stopped: usize,
    pub carried_uploaded_bytes: u64,
    pub categories: Vec<CategoryPlan>,
    pub path_prefixes: Vec<String>,
    pub data_checked: usize,
    /// Sampled torrents whose data is where the import will add them.
    pub data_found: usize,
    /// Sampled torrents whose data exists, but in a layout the import does not
    /// reproduce: they go in stopped, with a note saying where it is.
    pub data_elsewhere: usize,
    /// Sampled torrents qBittorrent had not finished, kept in its incomplete
    /// folder or as `.!qB` files: they go in stopped, with a note saying how
    /// to move them or download them again. Not counted in `data_elsewhere`.
    pub data_incomplete: usize,
    /// Files that could not be read (Transmission): skipped.
    pub problems: Vec<String>,
    /// Torrents with no resume file, so no save path (Transmission): skipped.
    pub without_resume: usize,
    /// Torrents at the same content path as an earlier one of another size:
    /// a repack under the same name, not a cross-seed of the same bytes. Each
    /// is added stopped in a folder of its own, its data not trusted.
    pub likely_isolated: usize,
    /// Torrents with a share limit or a speed cap that comes along.
    pub limits_carried: usize,
    /// Of those, the ones with an upload or download cap.
    pub caps_carried: usize,
    /// Torrents with sequential or first-and-last-piece download.
    pub order_carried: usize,
    /// What the source set that the import does not carry, with how many
    /// torrents had it. Only what is non-zero.
    pub not_carried: Vec<NotCarried>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct NotCarried {
    pub what: String,
    pub count: usize,
}

/// The preview goes through the wizard's `choices` as the import does: the
/// same mapped save path, content path and category folders, so what it
/// counts as found is what the import will find.
pub fn preview(cands: &[Candidate], choices: &Choices, exists: impl Fn(&Path) -> bool) -> Preview {
    preview_listed(cands, &BTreeMap::new(), choices, exists)
}

/// `preview` with the source's own category list, the same one the job uses.
pub fn preview_listed(
    cands: &[Candidate],
    listed: &BTreeMap<String, String>,
    choices: &Choices,
    exists: impl Fn(&Path) -> bool,
) -> Preview {
    let mut p = Preview {
        total: cands.len(),
        ..Default::default()
    };
    for c in cands {
        if c.complete {
            p.completed += 1;
        } else {
            p.incomplete += 1;
        }
        p.stopped += c.stopped as usize;
        p.carried_uploaded_bytes += c.uploaded;
        let st = &c.settings;
        p.limits_carried += st.has_limits() as usize;
        p.caps_carried += (st.up_cap.is_some() || st.dl_cap.is_some()) as usize;
        p.order_carried += (st.sequential || st.first_last) as usize;
    }
    let count = |f: &dyn Fn(&Settings) -> bool| cands.iter().filter(|c| f(&c.settings)).count();
    for (what, n) in [
        ("force_start", count(&|s| s.force_start)),
        ("super_seeding", count(&|s| s.super_seeding)),
        ("auto_tmm", count(&|s| s.auto_tmm)),
        ("queue_position", count(&|s| s.queue_position > 0)),
    ] {
        if n > 0 {
            p.not_carried.push(NotCarried {
                what: what.into(),
                count: n,
            });
        }
    }
    p.categories = categories_planned(cands, listed, choices)
        .into_iter()
        .map(|(name, save_path)| CategoryPlan { name, save_path })
        .collect();
    // The source's own folders: the left side of the mapping the wizard edits.
    p.path_prefixes = path_prefixes(cands.iter().map(|c| c.save_path.as_str()));
    p.likely_isolated = likely_isolated(cands, choices);
    // Spread over the whole list rather than its head: the head is usually
    // one folder, and one folder says nothing about the others.
    let step = (cands.len() / DATA_SAMPLE).max(1);
    for c in cands.iter().step_by(step).take(DATA_SAMPLE) {
        p.data_checked += 1;
        let save_path = plan(c, choices, false).save_path;
        let content = content_seen(c, choices);
        let whole = exists(Path::new(&content));
        let partial = !whole && exists(Path::new(&format!("{content}{QBIT_PART}")));
        if !whole && !partial {
            continue;
        }
        // The torrent file is not read yet, so its layout is guessed from the
        // paths alone: data at or under `save_path/name` (a folder torrent,
        // or its only file), or a file of that name in a folder of its own,
        // counts as found. The add decides on the torrent's own name and
        // files; a lone file renamed in the source client only shows there.
        let at_or_under = under(
            content.trim_end_matches('/'),
            join(&save_path, &c.name).trim_end_matches('/'),
        );
        let elsewhere = !at_or_under
            && placement(&save_path, &content, &c.name, false, None) == Placement::Elsewhere;
        // In the add's order: the incomplete folder first.
        if in_incomplete_dir(&content, &save_path, &incomplete_seen(c, choices))
            || (partial && elsewhere)
        {
            p.data_incomplete += 1;
        } else if partial {
            // A `.!qB` file where Hydranos looks: the add does not count on it.
            continue;
        } else if elsewhere {
            p.data_elsewhere += 1;
        } else {
            p.data_found += 1;
        }
    }
    p
}

/// Candidates whose content path an earlier candidate (in import order)
/// already takes at another size. The first one keeps the path; the others
/// differ in bytes for sure, so the add isolates them. Same size is the usual
/// cross-seed and is not counted: whether its bytes differ is only known from
/// the torrent files, which the preview does not fetch. Every candidate, not a
/// sample: it reads nothing from disk.
fn likely_isolated(cands: &[Candidate], choices: &Choices) -> usize {
    let mut first: HashMap<String, u64> = HashMap::new();
    cands
        .iter()
        .filter(|c| c.size > 0)
        .filter(|c| {
            *first
                .entry(content_seen(c, choices).trim_end_matches('/').to_string())
                .or_insert(c.size)
                != c.size
        })
        .count()
}

/// What the wizard chose, applied to every torrent.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Choices {
    #[serde(default)]
    pub path_map: BTreeMap<String, String>,
    /// Defaults to stopped: an import that starts announcing a whole library
    /// on its own is the one nobody can take back.
    #[serde(default = "yes")]
    pub start_stopped: bool,
}

fn yes() -> bool {
    true
}

impl Default for Choices {
    fn default() -> Self {
        Self {
            path_map: BTreeMap::new(),
            start_stopped: true,
        }
    }
}

/// How one candidate is added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddPlan {
    pub save_path: String,
    pub paused: bool,
    /// Trust the data, skip the hash check.
    pub seed_mode: bool,
}

/// Decide how one torrent goes in.
///
/// ⚠ Trust (`seed_mode`) needs BOTH "the source said complete" AND "the data
/// is where we will look". Complete in qBit but not found here means a mapping
/// is wrong; trusting it would announce a torrent as a seed that cannot serve
/// one byte. Without trust it is added for a check, which finds what is there.
///
/// Never with files skipped: they are not there, or there full of zeros where
/// the source client pre-allocates.
pub fn plan(c: &Candidate, choices: &Choices, data_present: bool) -> AddPlan {
    AddPlan {
        save_path: map_path(&c.save_path, &choices.path_map),
        paused: choices.start_stopped || c.stopped,
        seed_mode: c.complete && data_present && !c.skips_files,
    }
}

/// Where Hydranos sees a torrent's data: the source client's content path
/// through the wizard's mapping. The preview and the import both ask here.
pub fn content_seen(c: &Candidate, choices: &Choices) -> String {
    map_path(&c.content, &choices.path_map)
}

/// The source's incomplete folder as Hydranos sees it, through the same mapping.
pub fn incomplete_seen(c: &Candidate, choices: &Choices) -> String {
    map_path(&c.incomplete_dir, &choices.path_map)
}

/// The categories an import creates, with their folders as Hydranos sees them.
pub fn categories_planned(
    cands: &[Candidate],
    listed: &BTreeMap<String, String>,
    choices: &Choices,
) -> BTreeMap<String, String> {
    categories_needed(cands, listed)
        .into_iter()
        .map(|(name, path)| {
            // An empty path stays empty: mapping must not turn it into a root.
            let mapped = if path.is_empty() {
                path
            } else {
                map_path(&path, &choices.path_map)
            };
            (name, mapped)
        })
        .collect()
}

/// How one add ended, as the runner counts it: what the add did, which is
/// not always what the plan asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Added {
    Seeded,
    Resumed,
    /// Put in a folder of its own, at `save_path`, because files at the path
    /// asked are another torrent's with other bytes. Its data is not trusted
    /// there, whatever the plan said.
    Isolated {
        save_path: String,
    },
    AlreadyThere,
}

/// What the runner hands the caller for each torrent.
pub struct AddRequest {
    pub bytes: Vec<u8>,
    pub category: String,
    pub tags: String,
    pub plan: AddPlan,
    pub uploaded: u64,
    pub downloaded: u64,
    /// Shown on the torrent once added: why it came in stopped.
    pub note: Option<String>,
    /// Share limits, speed caps and download order, set once it is added.
    pub settings: Settings,
    pub dates: AddDates,
    /// One priority per file, 0 for one not to download. Empty: all normal.
    pub file_prio: Vec<u8>,
}

pub type AddFn = Arc<dyn Fn(AddRequest) -> Result<Added, String> + Send + Sync>;
pub type CategoryFn = Arc<dyn Fn(&BTreeMap<String, String>) + Send + Sync>;

/// Run one import to completion: categories, then every torrent in order.
///
/// The adds and the filesystem checks run on the blocking pool: each one
/// takes the store lock and may stat a cold pool, and a library is hundreds of
/// thousands of them.
pub async fn run_job(
    cands: Vec<Candidate>,
    qbit: Option<Qbit>,
    choices: Choices,
    progress: Arc<Progress>,
    ensure_categories: CategoryFn,
    add: AddFn,
) {
    run_job_listed(
        cands,
        BTreeMap::new(),
        qbit,
        choices,
        progress,
        ensure_categories,
        add,
    )
    .await
}

/// `run_job` with the source's own category list.
pub async fn run_job_listed(
    cands: Vec<Candidate>,
    listed: BTreeMap<String, String>,
    qbit: Option<Qbit>,
    choices: Choices,
    progress: Arc<Progress>,
    ensure_categories: CategoryFn,
    add: AddFn,
) {
    // Added to: a retry may have counted torrents before the job started.
    progress.total.fetch_add(cands.len(), Ordering::Relaxed);

    progress.set_phase("categories");
    let cats = categories_planned(&cands, &listed, &choices);
    {
        let ensure = ensure_categories.clone();
        let cats = cats.clone();
        let _ = tokio::task::spawn_blocking(move || ensure(&cats)).await;
    }

    progress.set_phase("torrents");
    let mut failed_cands = Vec::new();
    // Network failures in a row, and the first one's name; a torrent that got
    // any answer (even a 409) or an export that worked ends the run.
    let mut net_streak = 0usize;
    let mut net_first = String::new();
    // The torrent whose login was refused, if the job stopped on one.
    let mut refused_at = String::new();
    let mut exported_any = false;
    let mut paused = false;
    let mut cands = cands.into_iter();
    while let Some(c) = cands.next() {
        *progress.current.write().unwrap() = c.name.clone();
        let stays_stopped = choices.start_stopped || c.stopped;
        // Kept whole for a retry; cheap next to the export it follows.
        let retry_copy = c.clone();
        let mut network_failure = false;
        let mut login_refused = false;
        let bytes = match &c.source {
            Source::Qbit(hash) => match &qbit {
                Some(q) => q.export(hash).await.map_err(|e| {
                    network_failure = e.network;
                    login_refused = e.login_refused;
                    e.message
                }),
                None => Err("no qBittorrent session".into()),
            },
            Source::File(path) => {
                let path = path.clone();
                tokio::task::spawn_blocking(move || read_capped(&path))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()))
            }
        };
        // Which files it leaves out. Failing that the torrent fails, and can be
        // retried: added without them, it would download what was refused.
        let mut listed = None;
        let bytes = match (&c.source, &qbit, bytes) {
            (Source::Qbit(hash), Some(q), Ok(bytes)) if c.skips_files => {
                match q.files(hash).await {
                    Ok(files) => {
                        listed = Some(files);
                        Ok(bytes)
                    }
                    Err(e) => {
                        network_failure = e.network;
                        login_refused = e.login_refused;
                        Err(e.message)
                    }
                }
            }
            (_, _, bytes) => bytes,
        };
        if login_refused {
            refused_at = retry_copy.name.clone();
        }
        if network_failure {
            if net_streak == 0 {
                net_first = retry_copy.name.clone();
                if exported_any {
                    let mut at = progress.stalled_at.write().unwrap();
                    if at.is_empty() {
                        *at = net_first.clone();
                    }
                }
            }
            net_streak += 1;
        } else {
            net_streak = 0;
            let exported = bytes.is_ok() && matches!(c.source, Source::Qbit(_));
            exported_any |= exported;
            // Frozen once a stall is named: it is the answer just before it.
            if exported && progress.stalled_at.read().unwrap().is_empty() {
                *progress.last_ok.write().unwrap() = retry_copy.name.clone();
            }
        }
        let (outcome, held_stopped) = match bytes {
            Err(e) => (Err(e), false),
            Ok(bytes) => {
                let add = add.clone();
                let choices = choices.clone();
                tokio::task::spawn_blocking(move || {
                    // The torrent's own name and layout, not the source's
                    // display name. Unreadable: the add refuses it anyway.
                    let mut file_prio = c.file_prio.clone();
                    let mut unmatched = false;
                    let (mut plan, mut note) =
                        match typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes) {
                            Ok(meta) => {
                                let lone = (meta.multi_file && meta.files.len() == 1)
                                    .then(|| meta.disk_rel(0).to_string_lossy().into_owned());
                                if let Some(listed) = &listed {
                                    let sizes: Vec<u64> =
                                        meta.files.iter().map(|f| f.length).collect();
                                    match file_priorities(listed, &sizes) {
                                        Some(p) => file_prio = p,
                                        None => unmatched = true,
                                    }
                                }
                                plan_placed(
                                    &c,
                                    &choices,
                                    |p| p.exists(),
                                    &meta.name,
                                    meta.multi_file,
                                    lone.as_deref(),
                                )
                            }
                            Err(_) => {
                                let content = content_seen(&c, &choices);
                                (plan(&c, &choices, Path::new(&content).exists()), None)
                            }
                        };
                    if unmatched {
                        plan.paused = true;
                        note.get_or_insert_with(|| {
                            "imported stopped: qBittorrent does not download some of its files, \
                             and the list it gave does not match the torrent. Set the files to \
                             skip, then start it"
                                .to_string()
                        });
                    }
                    let held = note.is_some();
                    let added = add(AddRequest {
                        bytes,
                        category: c.category.clone(),
                        tags: c.tags.join(","),
                        plan,
                        uploaded: c.uploaded,
                        downloaded: c.downloaded,
                        note,
                        settings: c.settings.clone(),
                        dates: c.dates,
                        file_prio,
                    });
                    (added, held)
                })
                .await
                .unwrap_or_else(|e| (Err(e.to_string()), false))
            }
        };
        if matches!(
            outcome,
            Ok(Added::Seeded) | Ok(Added::Resumed) | Ok(Added::Isolated { .. })
        ) {
            progress
                .carried_uploaded
                .fetch_add(retry_copy.uploaded, Ordering::Relaxed);
            let isolated = matches!(outcome, Ok(Added::Isolated { .. }));
            if stays_stopped || held_stopped || isolated {
                progress.stopped.fetch_add(1, Ordering::Relaxed);
            }
        }
        match outcome {
            Ok(Added::Seeded) => progress.seeded.fetch_add(1, Ordering::Relaxed),
            Ok(Added::Resumed) => progress.downloading.fetch_add(1, Ordering::Relaxed),
            Ok(Added::Isolated { save_path }) => {
                tracing::info!(name = %retry_copy.name, save_path = %save_path,
                    "import: torrent placed in a folder of its own, files at its path have other bytes");
                progress.isolations.lock().unwrap().push(Isolation {
                    name: retry_copy.name.clone(),
                    save_path,
                });
                progress.isolated.fetch_add(1, Ordering::Relaxed)
            }
            Ok(Added::AlreadyThere) => progress.skipped.fetch_add(1, Ordering::Relaxed),
            Err(e) => {
                tracing::warn!(name = %retry_copy.name, error = %e, "import: torrent not added");
                progress.failures.lock().unwrap().push(Failure {
                    name: retry_copy.name.clone(),
                    hash: match &retry_copy.source {
                        Source::Qbit(h) => h.clone(),
                        Source::File(p) => p.to_string_lossy().into_owned(),
                    },
                    error: e,
                });
                failed_cands.push(retry_copy);
                progress.failed.fetch_add(1, Ordering::Relaxed)
            }
        };
        progress.done.fetch_add(1, Ordering::Relaxed);
        if login_refused || net_streak >= NETWORK_STOP_AFTER {
            let rest: Vec<Candidate> = cands.by_ref().collect();
            if !rest.is_empty() {
                let n = rest.len();
                let torrents = if n == 1 { "torrent" } else { "torrents" };
                let msg = if login_refused {
                    format!(
                        "qBittorrent refused the login at {refused_at}; {n} {torrents} not attempted, check the username and password, then retry"
                    )
                } else {
                    format!(
                        "qBittorrent stopped answering at {net_first}; {n} {torrents} not attempted, retry when it is back"
                    )
                };
                let at = if login_refused {
                    &refused_at
                } else {
                    &net_first
                };
                tracing::warn!(
                    at = %at,
                    login_refused,
                    not_attempted = rest.len(),
                    "import: qBittorrent stopped answering or refused the login, job paused"
                );
                progress.not_attempted.store(rest.len(), Ordering::Relaxed);
                *progress.error.write().unwrap() = msg;
                failed_cands.extend(rest);
                paused = true;
            }
            break;
        }
    }
    if !failed_cands.is_empty() {
        *progress.retry.lock().unwrap() = Some(RetryKit {
            cands: failed_cands,
            creds: qbit.as_ref().map(|q| q.creds().clone()),
            choices: choices.clone(),
        });
    }
    progress.set_phase(if paused { "paused" } else { "done" });
    progress.finished.store(true, Ordering::Relaxed);
}

/// The provenance document after one more import, as `/api/provenance`
/// reads it from the store's `provenance` key.
///
/// 4.3 read this document and nothing ever wrote it: the stats card never
/// said where the counters came from, and the import offer came back on every
/// load of a library that had been imported. Several imports add up: the
/// counts and the carried bytes are summed, every client is named once, and
/// the date stays the FIRST import's -- the counters have been carried since
/// then. An import that added nothing changes nothing.
pub fn provenance_doc(
    previous: Option<&str>,
    client: &str,
    added: usize,
    carried_uploaded: u64,
    now: i64,
) -> Option<String> {
    let prev: serde_json::Value = previous
        .and_then(|d| serde_json::from_str(d).ok())
        .unwrap_or(serde_json::Value::Null);
    if added == 0 {
        return None;
    }
    let mut clients: Vec<String> = prev
        .get("source_client")
        .and_then(|c| c.as_str())
        .map(|c| {
            c.split(", ")
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    if !clients.iter().any(|c| c == client) {
        clients.push(client.to_string());
    }
    let date = prev
        .get("source_date")
        .and_then(|d| d.as_i64())
        .filter(|d| *d > 0)
        .unwrap_or(now);
    let count = prev
        .get("imported_count")
        .and_then(|n| n.as_u64())
        .unwrap_or(0)
        + added as u64;
    let carried = prev
        .get("carried_uploaded_bytes")
        .and_then(|n| n.as_u64())
        .unwrap_or(0)
        + carried_uploaded;
    Some(
        serde_json::json!({
            "source_client": clients.join(", "),
            "source_date": date,
            "imported_count": count,
            "carried_uploaded_bytes": carried,
        })
        .to_string(),
    )
}

/// Percent-encode one form or query value.
fn urlencoding(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(category: &str, save_path: &str) -> Candidate {
        Candidate {
            name: "x".into(),
            category: category.into(),
            save_path: save_path.into(),
            content: join(save_path, "x"),
            incomplete_dir: String::new(),
            complete: true,
            stopped: false,
            uploaded: 0,
            downloaded: 0,
            tags: vec![],
            source: Source::Qbit("aa".into()),
            size: 0,
            skips_files: false,
            file_prio: Vec::new(),
            settings: Default::default(),
            dates: Default::default(),
        }
    }

    #[test]
    fn a_category_takes_the_first_path_it_is_seen_with() {
        // qBittorrent allows a per-torrent override. Taking the last would let
        // one stray torrent redefine where every other torrent of that
        // category is supposed to live.
        let rows = vec![c("Films", "/data/films"), c("Films", "/tmp/oneoff")];
        let cats = categories_needed(&rows, &BTreeMap::new());
        assert_eq!(cats.get("Films").map(String::as_str), Some("/data/films"));
    }

    #[test]
    fn a_torrent_without_a_category_needs_none_created() {
        let rows = vec![c("", "/data/loose"), c("Books", "")];
        assert!(categories_needed(&rows, &BTreeMap::new()).is_empty());
    }

    fn listed(items: &[(&str, &str)]) -> BTreeMap<String, String> {
        items
            .iter()
            .map(|(n, p)| (n.to_string(), p.to_string()))
            .collect()
    }

    #[test]
    fn a_listed_save_path_beats_the_torrents() {
        let rows = vec![c("Films", "/data/films-old")];
        let cats = categories_needed(&rows, &listed(&[("Films", "/data/films")]));
        assert_eq!(cats.get("Films").map(String::as_str), Some("/data/films"));
    }

    #[test]
    fn a_listed_empty_save_path_takes_its_torrents_path() {
        let rows = vec![c("Films", "/data/films")];
        let cats = categories_needed(&rows, &listed(&[("Films", "")]));
        assert_eq!(cats.get("Films").map(String::as_str), Some("/data/films"));
    }

    #[test]
    fn a_listed_empty_save_path_stays_empty_without_torrents() {
        let cats = categories_needed(&[], &listed(&[("Films", "")]));
        assert_eq!(cats.get("Films").map(String::as_str), Some(""));
    }

    #[test]
    fn a_listed_category_without_torrents_is_created() {
        let cats = categories_needed(&[], &listed(&[("Empty", "/data/empty")]));
        assert_eq!(cats.get("Empty").map(String::as_str), Some("/data/empty"));
    }

    #[test]
    fn a_nested_category_keeps_its_full_name() {
        let cats = categories_needed(&[], &listed(&[("tv/anime", "/data/anime")]));
        assert_eq!(
            cats.keys().map(String::as_str).collect::<Vec<_>>(),
            ["tv/anime"]
        );
    }

    #[test]
    fn a_relative_listed_path_falls_back_to_the_torrents() {
        let rows = vec![c("Films", "/data/films")];
        let cats = categories_needed(&rows, &listed(&[("Films", "films"), ("Solo", "solo")]));
        assert_eq!(cats.get("Films").map(String::as_str), Some("/data/films"));
        assert!(
            !cats.contains_key("Solo"),
            "no torrent path to fall back on"
        );
        for abs in ["/a", "\\\\nas\\share", "C:", "C:\\a", "C:/a"] {
            assert!(is_absolute_path(abs), "{abs}");
        }
        for rel in ["a/b", "films", "..\\a"] {
            assert!(!is_absolute_path(rel), "{rel}");
        }
    }

    #[test]
    fn an_unlisted_category_with_an_empty_torrent_path_is_skipped() {
        let rows = vec![c("Books", "")];
        assert!(!categories_needed(&rows, &listed(&[("Other", "/o")])).contains_key("Books"));
    }

    #[test]
    fn the_preview_lists_the_categories_the_job_creates() {
        let rows = vec![c("Films", "/data/films"), c("Loose", "/data/loose")];
        let l = listed(&[("Films", "/mnt/films"), ("Empty", "")]);
        let choices = Choices::default();
        let p = preview_listed(&rows, &l, &choices, |_| true);
        let planned: BTreeMap<String, String> = p
            .categories
            .into_iter()
            .map(|c| (c.name, c.save_path))
            .collect();
        assert_eq!(planned, categories_planned(&rows, &l, &choices));
        assert_eq!(planned.len(), 3);
        assert_eq!(planned["Films"], "/mnt/films");
        assert_eq!(planned["Empty"], "");
    }

    #[test]
    fn a_password_is_escaped_before_it_is_posted() {
        // A password with an ampersand would otherwise end the field and turn
        // its tail into another form key.
        assert_eq!(urlencoding("p@ss&word"), "p%40ss%26word");
    }

    #[test]
    fn both_login_protocols_are_understood() {
        assert!(login_accepted(200, "Ok."), "4.x");
        assert!(login_accepted(204, ""), "5.x: 204, empty body");
        assert!(!login_accepted(200, "Fails."), "4.x refusal, with a 200");
        assert!(!login_accepted(401, "Unauthorized"), "5.x refusal");
        assert!(!login_accepted(403, ""));
    }

    #[test]
    fn qbit_rows_become_candidates_with_their_state() {
        let t = QbitTorrent {
            hash: "ab".into(),
            name: "Film".into(),
            save_path: "/downloads/films".into(),
            progress: 0.5,
            state: "pausedDL".into(),
            uploaded: 7,
            tags: "a, b,,".into(),
            download_path: "/downloads/incomplete".into(),
            ..Default::default()
        };
        let got = Candidate::from_qbit(&t);
        assert!(!got.complete);
        assert!(got.stopped);
        assert_eq!(got.incomplete_dir, "/downloads/incomplete");
        assert_eq!(
            got.content, "/downloads/films/Film",
            "no content_path: save_path/name"
        );
        assert_eq!(got.tags, vec!["a", "b"]);
        assert_eq!(got.source, Source::Qbit("ab".into()));
        let done = Candidate::from_qbit(&QbitTorrent {
            progress: 1.0,
            state: "uploading".into(),
            ..t
        });
        assert!(done.complete && !done.stopped);
    }

    fn qrow_json(json: &str) -> QbitTorrent {
        serde_json::from_str(json).unwrap()
    }

    /// #96: the dates qBittorrent gives come along, and a value that is not a
    /// date (unset, or qBittorrent 4's `u32::MAX`, or a day to come) does not.
    #[test]
    fn from_qbit_carries_the_dates_that_are_dates() {
        let dates = |added: i64, done: i64| {
            Candidate::from_qbit(&qrow_json(&format!(
                r#"{{"hash":"ab","added_on":{added},"completion_on":{done}}}"#
            )))
            .dates
        };
        assert_eq!(
            dates(1_500_000_000, 1_500_000_600),
            AddDates {
                added: Some(1_500_000_000),
                completed: Some(1_500_000_600),
            }
        );
        assert_eq!(dates(1_500_000_000, -1).completed, None, "not complete");
        assert_eq!(dates(1_500_000_000, 0).completed, None, "not complete");
        let max = i64::from(u32::MAX);
        assert_eq!(dates(max, max), AddDates::default(), "unset, or to come");
        assert_eq!(
            Candidate::from_qbit(&qrow_json(r#"{"hash":"ab"}"#)).dates,
            AddDates::default(),
            "a listing without them"
        );
    }

    #[test]
    fn from_qbit_carries_share_and_speed_limits_and_order() {
        let t = qrow_json(
            r#"{"hash":"ab","ratio_limit":2.5,"seeding_time_limit":120,
                "inactive_seeding_time_limit":30,"up_limit":1048576,"dl_limit":2048,
                "seq_dl":true,"f_l_piece_prio":true,"force_start":true,
                "super_seeding":true,"auto_tmm":true,"priority":4}"#,
        );
        let s = Candidate::from_qbit(&t).settings;
        assert_eq!(s.ratio, Some(2.5));
        assert_eq!(s.seeding_minutes, Some(120));
        assert_eq!(s.inactive_minutes, Some(30));
        assert_eq!(s.up_cap, Some(1_048_576));
        assert_eq!(s.dl_cap, Some(2048));
        assert!(s.sequential && s.first_last);
        assert!(s.force_start && s.super_seeding && s.auto_tmm);
        assert_eq!(s.queue_position, 4);
        // -1 is an explicit "no limit"; 0 would stop the seed at once, so it
        // reads as no limit too.
        let none = Candidate::from_qbit(&qrow_json(
            r#"{"hash":"ab","ratio_limit":-1,"seeding_time_limit":-1,"inactive_seeding_time_limit":0}"#,
        ))
        .settings;
        assert_eq!(none.ratio, Some(-1.0));
        assert_eq!(none.seeding_minutes, Some(-1));
        assert_eq!(none.inactive_minutes, Some(-1));
        let zero = Candidate::from_qbit(&qrow_json(r#"{"hash":"ab","ratio_limit":0}"#)).settings;
        assert_eq!(zero.ratio, Some(-1.0));
    }

    #[test]
    fn a_listing_without_the_new_fields_follows_the_engine() {
        let s = Candidate::from_qbit(&qrow_json(r#"{"hash":"ab","name":"old"}"#)).settings;
        assert_eq!(s, Settings::default());
        let t = qrow_json(r#"{"hash":"ab"}"#);
        assert_eq!(t.ratio_limit, -2.0);
        assert_eq!(t.seeding_time_limit, -2);
        assert_eq!(t.inactive_seeding_time_limit, -2);
        assert_eq!(QbitTorrent::default().ratio_limit, -2.0);
        assert_eq!(s.queue_position, 0);
    }

    #[test]
    fn zero_or_negative_speed_limit_is_no_cap() {
        for v in [0, -1] {
            let s = Candidate::from_qbit(&qrow_json(&format!(
                r#"{{"hash":"ab","up_limit":{v},"dl_limit":{v}}}"#
            )))
            .settings;
            assert_eq!((s.up_cap, s.dl_cap), (None, None), "limit {v}");
        }
    }

    #[test]
    fn preview_counts_what_is_carried_and_names_what_is_not() {
        let rows = [
            r#"{"hash":"a","ratio_limit":2,"up_limit":100,"seq_dl":true,"priority":1}"#,
            r#"{"hash":"b","seeding_time_limit":60,"force_start":true,"priority":2}"#,
            r#"{"hash":"c","f_l_piece_prio":true,"auto_tmm":true,"super_seeding":true}"#,
            r#"{"hash":"d","priority":0}"#,
        ];
        let cands: Vec<Candidate> = rows
            .iter()
            .map(|r| Candidate::from_qbit(&qrow_json(r)))
            .collect();
        let p = preview_listed(&cands, &BTreeMap::new(), &Choices::default(), |_| false);
        assert_eq!(p.limits_carried, 2);
        assert_eq!(p.caps_carried, 1);
        assert_eq!(p.order_carried, 2);
        let named: Vec<(&str, usize)> = p
            .not_carried
            .iter()
            .map(|n| (n.what.as_str(), n.count))
            .collect();
        assert_eq!(
            named,
            [
                ("force_start", 1),
                ("super_seeding", 1),
                ("auto_tmm", 1),
                ("queue_position", 2)
            ]
        );
        let clean = preview_listed(
            &[Candidate::from_qbit(&qrow_json(r#"{"hash":"z"}"#))],
            &BTreeMap::new(),
            &Choices::default(),
            |_| false,
        );
        assert!(clean.not_carried.is_empty());
    }

    #[test]
    fn a_pre_4_2_content_path_is_joined_on_the_source_separator() {
        // qBittorrent before 4.2 has no content_path: save_path/name is built
        // here, on the separator of the client's path, not of this node.
        let cand = |save_path: &str| {
            Candidate::from_qbit(&QbitTorrent {
                name: "Film".into(),
                save_path: save_path.into(),
                ..Default::default()
            })
            .content
        };
        assert_eq!(cand(r"C:\dl"), r"C:\dl\Film");
        assert_eq!(cand(r"C:\dl\"), r"C:\dl\Film");
        assert_eq!(cand("C:/dl/"), "C:/dl/Film");
        assert_eq!(cand(r"\\nas\share"), r"\\nas\share\Film");
        assert_eq!(cand("/dl"), "/dl/Film");
        assert_eq!(cand("/dl/"), "/dl/Film");
    }

    #[test]
    fn placement_reads_a_windows_path_the_windows_way() {
        let multi = |save: &str, content: &str| placement(save, content, "Film", true, None);
        assert_eq!(multi(r"C:\dl", r"C:\dl\Film"), Placement::AsNamed);
        assert_eq!(multi(r"C:\dl\", "c:/DL/Film/"), Placement::AsNamed);
        assert_eq!(multi(r"C:\dl", r"C:\dl\Other"), Placement::Elsewhere);
        assert_eq!(
            placement(
                r"C:\dl",
                r"C:\dl\Pack\Movie.mkv",
                "Pack",
                false,
                Some("Pack/Movie.mkv")
            ),
            Placement::AsNamed
        );
        assert_eq!(
            placement(r"C:\dl", r"C:\dl\Movie\Movie.mkv", "Movie.mkv", false, None),
            Placement::In(r"C:\dl\Movie".into())
        );
        assert_eq!(
            placement(r"C:\dl", r"D:\tmp\Movie.mkv", "Movie.mkv", false, None),
            Placement::Elsewhere,
            "a folder outside the save path is not the torrent's own"
        );
    }

    #[test]
    fn an_incomplete_folder_is_read_the_windows_way_for_a_windows_source() {
        // Compared on the source's rules, whatever this node is: `\` and `/`
        // alike, case ignored, a sibling folder not taken for it.
        let inc = r"D:\Incomplete";
        assert!(in_incomplete_dir(r"d:/incomplete/Film", r"D:\Done", inc));
        assert!(in_incomplete_dir(
            r"D:\Incomplete\Film\a.mkv",
            r"D:\Done",
            inc
        ));
        assert!(!in_incomplete_dir(r"D:\Incomplete2\Film", r"D:\Done", inc));
        assert!(!in_incomplete_dir(r"D:\Done\Film", r"D:\Done", inc));
        // A save path inside that folder says nothing about being unfinished.
        assert!(!in_incomplete_dir(
            r"D:\Incomplete\Film",
            r"D:\Incomplete\Show",
            inc
        ));
        // A POSIX folder keeps its case.
        assert!(!in_incomplete_dir(
            "/data/Incomplete/x",
            "/data/done",
            "/data/incomplete"
        ));
    }

    #[test]
    fn placement_reads_a_posix_path_the_posix_way() {
        let multi = |save: &str, content: &str| placement(save, content, "Film", true, None);
        assert_eq!(multi("/dl", "/dl/Film"), Placement::AsNamed);
        assert_eq!(multi("/dl/", "/dl//Film/"), Placement::AsNamed);
        assert_eq!(
            multi("/dl", "/DL/Film"),
            Placement::Elsewhere,
            "case counts"
        );
        assert_eq!(
            placement("/dl", "/dl/Movie/Movie.mkv", "Movie.mkv", false, None),
            Placement::In("/dl/Movie".into())
        );
        // `\` is part of a POSIX file name, not a folder separator.
        assert_eq!(
            placement("/dl", r"/dl/Pack\Movie.mkv", "Movie.mkv", false, None),
            Placement::Elsewhere
        );
    }

    #[test]
    fn a_path_is_mapped_by_the_longest_folder_on_a_component_boundary() {
        let map: BTreeMap<String, String> = [
            ("/downloads".to_string(), "/data".to_string()),
            ("/downloads/films/".to_string(), "/films".to_string()),
        ]
        .into();
        assert_eq!(map_path("/downloads/films/A", &map), "/films/A");
        assert_eq!(map_path("/downloads/films", &map), "/films");
        assert_eq!(map_path("/downloads/series/B", &map), "/data/series/B");
        assert_eq!(
            map_path("/downloads2/x", &map),
            "/downloads2/x",
            "not a component boundary"
        );
        assert_eq!(map_path("/elsewhere", &map), "/elsewhere");
    }

    /// qBittorrent reports `C:/Downloads/x` on Windows; a typed mapping says
    /// `C:\downloads`. Separators and case do not matter, and the user's
    /// separator is kept in the output.
    #[test]
    fn a_windows_path_matches_across_separators_and_case() {
        let map: BTreeMap<String, String> =
            [(r"C:\Downloads".to_string(), r"D:\data".to_string())].into();
        assert_eq!(map_path("C:/Downloads/x/y", &map), r"D:\data\x\y");
        assert_eq!(map_path("c:/downloads/Films", &map), r"D:\data\Films");
        assert_eq!(map_path("c:/downloads", &map), r"D:\data");
        assert_eq!(map_path("C:/Downloads2/x", &map), "C:/Downloads2/x");
        let to_linux: BTreeMap<String, String> =
            [(r"c:\downloads".to_string(), "/data".to_string())].into();
        assert_eq!(map_path("C:/Downloads/x", &to_linux), "/data/x");
    }

    /// A client on Windows: its paths use `\`, whatever this node runs on.
    #[test]
    fn a_windows_client_path_is_mapped_on_its_own_separators() {
        let map: BTreeMap<String, String> = [
            (r"C:\downloads".to_string(), "/data".to_string()),
            (r"D:\films\".to_string(), r"E:\films".to_string()),
        ]
        .into();
        assert_eq!(map_path(r"C:\downloads\series\B", &map), "/data/series/B");
        assert_eq!(map_path(r"C:\downloads", &map), "/data");
        assert_eq!(map_path(r"D:\films\A", &map), r"E:\films\A");
        assert_eq!(
            map_path(r"C:\downloads2\x", &map),
            r"C:\downloads2\x",
            "not a component boundary"
        );
        // A Linux file name may hold a backslash: it is not a separator there.
        let linux: BTreeMap<String, String> = [("/d/films".to_string(), "/x".to_string())].into();
        assert_eq!(map_path(r"/d/films\A", &linux), r"/d/films\A");
        // And a Linux source mapped onto a Windows folder takes `\`.
        let to_win: BTreeMap<String, String> =
            [("/downloads".to_string(), r"C:\data".to_string())].into();
        assert_eq!(map_path("/downloads/films/A", &to_win), r"C:\data\films\A");
    }

    #[test]
    fn windows_prefixes_drop_nested_ones() {
        let got = path_prefixes([r"C:\d\films", r"C:\d\films\hd", r"C:\e\"].into_iter());
        assert_eq!(got, vec![r"C:\d\films", r"C:\e"]);
    }

    /// Spellings of one Windows folder are not each covered by the other.
    #[test]
    fn mixed_spellings_of_a_windows_folder_leave_one_prefix() {
        assert_eq!(
            path_prefixes(["C:/Downloads/a", r"C:\Downloads"].into_iter()).len(),
            1
        );
        let got = path_prefixes([r"C:\Downloads", "c:/downloads", "C:/Downloads/x"].into_iter());
        assert_eq!(got.len(), 1);
        assert!(under("C:/Downloads/x", &got[0]));
    }

    #[test]
    fn prefixes_fold_onto_parents_and_drop_nested_ones() {
        let got = path_prefixes(["/d/films", "/d/films/hd", "/e/x"].into_iter());
        assert_eq!(got, vec!["/d/films", "/e/x"]);
        let many: Vec<String> = (0..100).map(|i| format!("/data/lib/{i}")).collect();
        assert_eq!(
            path_prefixes(many.iter().map(String::as_str)),
            vec!["/data/lib"]
        );
    }

    #[test]
    fn complete_data_is_trusted_only_where_it_was_found() {
        let mut x = c("", "/q/films");
        let ch = Choices {
            path_map: [("/q".to_string(), "/data".to_string())].into(),
            start_stopped: false,
        };
        assert_eq!(
            plan(&x, &ch, true),
            AddPlan {
                save_path: "/data/films".into(),
                paused: false,
                seed_mode: true
            }
        );
        assert!(
            !plan(&x, &ch, false).seed_mode,
            "complete but not found: check, never trust"
        );
        x.complete = false;
        assert!(!plan(&x, &ch, true).seed_mode, "partial: check and resume");
        x.stopped = true;
        assert!(
            plan(&x, &ch, true).paused,
            "stopped in the source stays stopped"
        );
    }

    #[test]
    fn provenance_is_written_by_an_import_that_added_something_and_adds_up() {
        assert_eq!(
            provenance_doc(None, "qBittorrent", 0, 0, 100),
            None,
            "nothing added, nothing claimed"
        );
        let first = provenance_doc(None, "qBittorrent", 3, 500, 100).unwrap();
        let v: serde_json::Value = serde_json::from_str(&first).unwrap();
        assert_eq!(v["source_client"], "qBittorrent");
        assert_eq!(
            (v["source_date"].as_i64(), v["imported_count"].as_u64()),
            (Some(100), Some(3))
        );
        assert_eq!(v["carried_uploaded_bytes"], 500);

        let again = provenance_doc(Some(&first), "qBittorrent", 2, 50, 200).unwrap();
        let v: serde_json::Value = serde_json::from_str(&again).unwrap();
        assert_eq!(v["source_client"], "qBittorrent", "named once");
        assert_eq!(v["source_date"], 100, "the first import's date");
        assert_eq!(
            (
                v["imported_count"].as_u64(),
                v["carried_uploaded_bytes"].as_u64()
            ),
            (Some(5), Some(550))
        );

        let both = provenance_doc(Some(&again), "Transmission", 1, 0, 300).unwrap();
        let v: serde_json::Value = serde_json::from_str(&both).unwrap();
        assert_eq!(v["source_client"], "qBittorrent, Transmission");
    }

    #[test]
    fn an_import_defaults_to_stopped() {
        let ch: Choices = serde_json::from_str(r#"{"url":"x"}"#).unwrap();
        assert!(ch.start_stopped);
    }

    #[test]
    fn the_preview_counts_and_samples_the_data() {
        let mut rows: Vec<Candidate> = (0..10).map(|i| c("Films", &format!("/d/{i}"))).collect();
        rows[0].complete = false;
        rows[1].stopped = true;
        rows[2].uploaded = 100;
        let p = preview(&rows, &Choices::default(), |path| path.starts_with("/d/1"));
        assert_eq!(
            (p.total, p.completed, p.incomplete, p.stopped),
            (10, 9, 1, 1)
        );
        assert_eq!(p.carried_uploaded_bytes, 100);
        assert_eq!(
            p.categories,
            vec![CategoryPlan {
                name: "Films".into(),
                save_path: "/d/0".into()
            }]
        );
        assert_eq!((p.data_checked, p.data_found), (10, 1));
    }

    /// qBittorrent in Docker sees `/downloads`, Hydranos the same data at
    /// `/data`: the preview samples through the wizard's mapping, as the
    /// import does, instead of finding nothing at the source's paths (#92).
    #[test]
    fn the_preview_samples_the_data_through_the_path_mapping() {
        let rows: Vec<Candidate> = (0..4)
            .map(|i| c("Films", &format!("/downloads/films/{i}")))
            .collect();
        let at_data = |path: &Path| path.starts_with("/data");
        let unmapped = preview(&rows, &Choices::default(), at_data);
        assert_eq!((unmapped.data_checked, unmapped.data_found), (4, 0));

        let body = r#"{"url":"x","path_map":{"/downloads":"/data"}}"#;
        let choices: Choices = serde_json::from_str(body).unwrap();
        let p = preview(&rows, &choices, at_data);
        assert_eq!((p.data_checked, p.data_found, p.data_elsewhere), (4, 4, 0));
        // The categories are created where Hydranos sees them; the wizard's
        // left column stays the source's folders.
        assert_eq!(p.categories[0].save_path, "/data/films/0");
        assert_eq!(p.path_prefixes, unmapped.path_prefixes);
        assert!(p.path_prefixes.iter().all(|x| x.starts_with("/downloads")));
    }
}

// ---------------------------------------------------------------------------
// Transmission
// ---------------------------------------------------------------------------

/// What a Transmission `.resume` file says about one torrent.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResumeFacts {
    pub destination: String,
    pub uploaded: u64,
    pub downloaded: u64,
    pub paused: bool,
    pub labels: Vec<String>,
    pub complete: bool,
    /// Unix seconds; 0 when the file does not say.
    pub added: i64,
    pub done: i64,
    /// Per file, in Transmission's own list: not to be downloaded, and its
    /// priority (-1, 0 or 1). Empty when the file does not say.
    pub unwanted: Vec<bool>,
    pub priorities: Vec<i64>,
    /// One bit per 16 KiB block it holds. Empty when it says it in a word.
    pub blocks: Vec<u8>,
}

impl ResumeFacts {
    /// One priority per file of `meta`; empty when all are normal, or when the
    /// two lists are not of the same files: a skip put on the wrong one would
    /// fetch what the user refused.
    ///
    /// Transmission lists the padding files too, which `meta` keeps as gaps
    /// between the others.
    fn file_prio(&self, meta: &typhon_engine::torrent::meta::TorrentMeta) -> Vec<u8> {
        use typhon_engine::torrent::piece_picker::{PRIO_HIGH, PRIO_NORMAL, PRIO_SKIP};
        let of = |n: usize| {
            let all_listed = n == meta.files.len();
            let mut at = 0;
            let (mut end, mut places) = (0, Vec::with_capacity(meta.files.len()));
            for f in &meta.files {
                at += usize::from(!all_listed && f.offset > end);
                places.push(at);
                at += 1;
                end = f.offset + f.length;
            }
            at += usize::from(!all_listed && meta.total_size > end);
            (at == n).then_some(places)
        };
        let unwanted = of(self.unwanted.len());
        let ranked = of(self.priorities.len());
        let prio: Vec<u8> = (0..meta.files.len())
            .map(|i| {
                if unwanted.as_ref().is_some_and(|p| self.unwanted[p[i]]) {
                    PRIO_SKIP
                } else if ranked.as_ref().is_some_and(|p| self.priorities[p[i]] > 0) {
                    PRIO_HIGH
                } else {
                    PRIO_NORMAL
                }
            })
            .collect();
        if prio.iter().all(|&p| p == PRIO_NORMAL) {
            Vec::new()
        } else {
            prio
        }
    }

    /// Whether it holds every piece of the files that are not skipped.
    fn holds_wanted(&self, meta: &typhon_engine::torrent::meta::TorrentMeta, prio: &[u8]) -> bool {
        const BLOCK: u64 = 16 << 10;
        let piece = u64::from(meta.piece_length.max(1));
        let held = |b: u64| {
            self.blocks
                .get((b / 8) as usize)
                .is_some_and(|byte| byte & (0x80 >> (b % 8)) != 0)
        };
        meta.files
            .iter()
            .zip(prio)
            .filter(|(f, &p)| f.length > 0 && p != typhon_engine::torrent::piece_picker::PRIO_SKIP)
            .all(|(f, _)| {
                let from = f.offset / piece * piece;
                let to = ((f.offset + f.length).div_ceil(piece) * piece).min(meta.total_size);
                (from / BLOCK..to.div_ceil(BLOCK)).all(held)
            })
    }
}

/// Read a Transmission `.resume` file (bencode).
///
/// Completion is read from the `progress` dict, which has spelt "everything"
/// three ways across versions: `have`, `blocks` or `pieces` set to the string
/// `all`. A `pieces` bitfield counts too when every one of the torrent's
/// pieces is set. Anything else reads as incomplete, which only costs a check.
pub fn resume_facts(data: &[u8], num_pieces: u32) -> Option<ResumeFacts> {
    let value = typhon_engine::torrent::metainfo::bencode_decode(data).ok()?;
    let dict = value.as_dict()?;
    let int = |k: &str| dict.get(k).and_then(|v| v.as_int()).unwrap_or(0);
    let ints = |k: &str| -> Vec<i64> {
        dict.get(k)
            .and_then(|v| v.as_list())
            .map(|l| l.iter().map(|x| x.as_int().unwrap_or(0)).collect())
            .unwrap_or_default()
    };
    let mut out = ResumeFacts {
        destination: dict
            .get("destination")
            .and_then(|v| v.as_bytes())
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default(),
        uploaded: int("uploaded").max(0) as u64,
        downloaded: int("downloaded").max(0) as u64,
        paused: int("paused") != 0,
        labels: dict
            .get("labels")
            .and_then(|v| v.as_list())
            .map(|l| {
                l.iter()
                    .filter_map(|x| x.as_string())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default(),
        complete: false,
        added: int("added-date"),
        done: int("done-date"),
        unwanted: ints("dnd").into_iter().map(|v| v != 0).collect(),
        priorities: ints("priority"),
        blocks: Vec::new(),
    };
    if let Some(progress) = dict.get("progress").and_then(|v| v.as_dict()) {
        let says_all = ["have", "blocks", "pieces"]
            .iter()
            .any(|k| progress.get(k).and_then(|v| v.as_bytes()) == Some(b"all".as_slice()));
        let bits_all = progress
            .get("pieces")
            .and_then(|v| v.as_bytes())
            .filter(|b| b != b"all" && num_pieces > 0)
            .map(|b| {
                (0..num_pieces as usize).all(|i| {
                    b.get(i / 8)
                        .is_some_and(|byte| byte & (0x80 >> (i % 8)) != 0)
                })
            })
            .unwrap_or(false);
        out.complete = says_all || bits_all;
        out.blocks = progress
            .get("blocks")
            .and_then(|v| v.as_bytes())
            .filter(|b| *b != b"all" && *b != b"none")
            .unwrap_or_default()
            .to_vec();
    }
    Some(out)
}

/// Read the destination out of a Transmission `.resume` file.
#[cfg(test)]
pub fn destination_from_resume(data: &[u8]) -> Option<String> {
    resume_facts(data, 0)
        .map(|f| f.destination)
        .filter(|d| !d.is_empty())
}

/// A Transmission config folder, read.
#[derive(Debug, Default)]
pub struct TransmissionScan {
    pub cands: Vec<Candidate>,
    pub problems: Vec<String>,
    pub without_resume: usize,
}

/// Read `torrents/` and `resume/` under a Transmission config folder.
///
/// The two are paired by file stem (`Name.a1b2c3d4.torrent` beside
/// `Name.a1b2c3d4.resume`, or `<hash>.torrent` since 4.0). A torrent whose
/// resume file is missing, or names no destination, is counted and skipped,
/// not guessed at: the resume file is the only thing that says where the data
/// lives, and a default path would re-download a library already on disk.
pub fn scan_transmission(
    dir: &Path,
    categories_from_dirs: bool,
    import_labels: bool,
) -> Result<TransmissionScan, String> {
    let tdir = dir.join("torrents");
    // One answer whatever the cause (missing, not a folder, not readable), and
    // neither the path nor the OS error in it: this is reachable with any
    // folder name, so a detailed refusal would tell what exists where.
    let entries = std::fs::read_dir(&tdir).map_err(|e| {
        tracing::debug!(error = %e, "transmission import: torrents folder not readable");
        "no torrents folder found there, or it cannot be read".to_string()
    })?;
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "torrent"))
        .collect();
    files.sort();

    let mut out = TransmissionScan::default();
    for path in files {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let meta = match read_capped(&path)
            .and_then(|b| typhon_engine::torrent::metainfo::parse_torrent_bytes(&b))
        {
            Ok(m) => m,
            Err(e) => {
                // The file name only: the folder is the caller's, not a result.
                let shown = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                out.problems.push(format!("{shown}: {e}"));
                continue;
            }
        };
        let facts = read_capped(&dir.join("resume").join(format!("{stem}.resume")))
            .ok()
            .and_then(|b| resume_facts(&b, meta.num_pieces()));
        let Some(f) = facts.filter(|f| !f.destination.is_empty()) else {
            out.without_resume += 1;
            continue;
        };
        let category = if categories_from_dirs {
            Path::new(&f.destination)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let file_prio = f.file_prio(&meta);
        let skips_files = file_prio.contains(&typhon_engine::torrent::piece_picker::PRIO_SKIP);
        // Which files is not known: started, it would fetch them all.
        let unmatched = !skips_files && f.unwanted.contains(&true);
        if unmatched {
            out.problems.push(format!(
                "{}: Transmission does not download some of its files, and its list does not match the torrent: imported stopped. Set the files to skip, then start it",
                meta.name
            ));
        }
        out.cands.push(Candidate {
            content: join(&f.destination, &meta.name),
            incomplete_dir: String::new(),
            name: meta.name.clone(),
            category,
            save_path: f.destination.clone(),
            complete: f.complete || (skips_files && f.holds_wanted(&meta, &file_prio)),
            stopped: f.paused || unmatched,
            uploaded: f.uploaded,
            downloaded: f.downloaded,
            tags: if import_labels {
                f.labels.clone()
            } else {
                vec![]
            },
            source: Source::File(path),
            size: meta.total_size,
            skips_files,
            file_prio,
            settings: Default::default(),
            dates: source_dates(f.added, f.done, unix_now()),
        });
    }
    Ok(out)
}

/// The most a `.torrent` or `.resume` file of a config folder is read: far
/// above a torrent of a hundred thousand files, and not whatever size the file
/// claims to be.
const FILE_MAX_BYTES: u64 = 64 << 20;

/// `std::fs::read`, refusing a file past `FILE_MAX_BYTES`.
fn read_capped(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    f.take(FILE_MAX_BYTES + 1)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() as u64 > FILE_MAX_BYTES {
        return Err(format!("larger than {} MB", FILE_MAX_BYTES >> 20));
    }
    Ok(out)
}

/// Upper bounds on an uploaded config zip. A Transmission folder is `.torrent`
/// and `.resume` files: a million of them is a few GB, and an archive past
/// this is not one.
const ZIP_MAX_ENTRIES: usize = 2_000_000;
const ZIP_MAX_BYTES: u64 = 8 << 30;

/// Unpack an uploaded Transmission config folder and find where it starts.
///
/// The zip may hold the folder itself or its contents; the answer is the
/// first folder (at most two levels down) that has a `torrents/` inside.
/// Entries escaping the target (`../`, absolute names) are refused, not
/// skipped: an archive carrying one is not a Transmission folder.
#[cfg(test)]
pub fn unpack_zip(bytes: &[u8], into: &Path) -> Result<PathBuf, String> {
    unpack_zip_from(std::io::Cursor::new(bytes), into)
}

/// `unpack_zip`, reading the archive from a file rather than from memory.
pub fn unpack_zip_file(archive: &Path, into: &Path) -> Result<PathBuf, String> {
    let f = std::fs::File::open(archive).map_err(|e| format!("{}: {e}", archive.display()))?;
    unpack_zip_from(f, into)
}

fn unpack_zip_from<R: std::io::Read + std::io::Seek>(
    archive: R,
    into: &Path,
) -> Result<PathBuf, String> {
    use std::io::Read;
    let mut zip = zip::ZipArchive::new(archive).map_err(|e| format!("not a zip: {e}"))?;
    if zip.len() > ZIP_MAX_ENTRIES {
        return Err(format!("{} entries: not a Transmission folder", zip.len()));
    }
    let mut written: u64 = 0;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| format!("zip entry {i}: {e}"))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err(format!(
                "zip entry {:?} points outside the archive",
                entry
                    .name()
                    .map_or_else(|e| e.to_string(), |n| n.into_owned())
            ));
        };
        let target = into.join(rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&target).map_err(|e| format!("{}: {e}", target.display()))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        // Its owner's only: a `.torrent` carries the tracker passkey.
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut out = options
            .open(&target)
            .map_err(|e| format!("{}: {e}", target.display()))?;
        let n = std::io::copy(
            &mut (&mut entry).take(ZIP_MAX_BYTES - written + 1),
            &mut out,
        )
        .map_err(|e| format!("{}: {e}", target.display()))?;
        written += n;
        if written > ZIP_MAX_BYTES {
            return Err("archive unpacks to more than 8 GB: not a Transmission folder".into());
        }
    }
    find_config_root(into).ok_or_else(|| "no torrents/ folder in the archive".to_string())
}

fn find_config_root(dir: &Path) -> Option<PathBuf> {
    if dir.join("torrents").is_dir() {
        return Some(dir.to_path_buf());
    }
    let mut subs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    subs.sort();
    subs.iter()
        .find(|p| p.join("torrents").is_dir())
        .cloned()
        .or_else(|| {
            subs.iter().find_map(|p| {
                let mut inner: Vec<PathBuf> = std::fs::read_dir(p)
                    .ok()?
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .collect();
                inner.sort();
                inner.into_iter().find(|q| q.join("torrents").is_dir())
            })
        })
}

#[cfg(test)]
mod transmission_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn an_oversized_torrent_file_is_not_read_whole() {
        let dir = std::env::temp_dir().join(format!("tr-oversized-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("torrents")).unwrap();
        std::fs::File::create(dir.join("torrents/big.torrent"))
            .unwrap()
            .set_len(FILE_MAX_BYTES + 1)
            .unwrap();
        let s = scan_transmission(&dir, true, true).unwrap();
        assert_eq!(s.problems, vec!["big.torrent: larger than 64 MB"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn unpacked_files_are_readable_by_their_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let into = std::env::temp_dir().join(format!("tr-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&into);
        std::fs::create_dir_all(&into).unwrap();
        unpack_zip(&zip_of(&[("torrents/a.torrent", b"x")]), &into).unwrap();
        let mode = std::fs::metadata(into.join("torrents/a.torrent"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");
        let _ = std::fs::remove_dir_all(&into);
    }

    #[test]
    fn the_destination_is_read_out_of_the_bencode() {
        // d11:destination10:/data/dl1:xi1ee -- destination plus a key we ignore
        let data = b"d11:destination8:/data/dl1:xi1ee";
        assert_eq!(destination_from_resume(data).as_deref(), Some("/data/dl"));
        assert_eq!(destination_from_resume(b"d1:xi1ee"), None);
        assert_eq!(destination_from_resume(b"not bencode"), None);
    }

    #[test]
    fn resume_facts_read_progress_counters_and_labels() {
        let data = b"d11:destination5:/data10:downloadedi20e6:labelsl1:a1:be6:pausedi1e8:progressd6:blocks3:alle8:uploadedi10ee";
        let f = resume_facts(data, 4).unwrap();
        assert_eq!(f.destination, "/data");
        assert_eq!(
            (f.uploaded, f.downloaded, f.paused, f.complete),
            (10, 20, true, true)
        );
        assert_eq!(f.labels, vec!["a", "b"]);
        assert_eq!((f.added, f.done), (0, 0), "it gives no date");
        // A pieces bitfield: 4 pieces, all set (0xF0) is complete; 0xE0 is not.
        let bits = |b: u8| {
            let mut v = b"d11:destination1:/8:progressd6:pieces1:".to_vec();
            v.push(b);
            v.extend_from_slice(b"ee");
            v
        };
        assert!(resume_facts(&bits(0xF0), 4).unwrap().complete);
        assert!(!resume_facts(&bits(0xE0), 4).unwrap().complete);
        assert!(
            !resume_facts(b"d11:destination1:/e", 4).unwrap().complete,
            "no progress: check"
        );
    }

    fn torrent(name: &str) -> Vec<u8> {
        let piece = [0u8; 20];
        let mut v = format!(
            "d4:infod6:lengthi5e4:name{}:{}12:piece lengthi16384e6:pieces20:",
            name.len(),
            name
        )
        .into_bytes();
        v.extend_from_slice(&piece);
        v.extend_from_slice(b"ee");
        v
    }

    #[test]
    fn a_config_folder_is_paired_by_stem_and_a_missing_resume_is_skipped() {
        let dir = std::env::temp_dir().join(format!("tr-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("torrents")).unwrap();
        std::fs::create_dir_all(dir.join("resume")).unwrap();
        std::fs::write(dir.join("torrents/A.a1.torrent"), torrent("Alpha")).unwrap();
        std::fs::write(dir.join("torrents/B.b2.torrent"), torrent("Bravo")).unwrap();
        std::fs::write(dir.join("torrents/C.c3.torrent"), b"junk").unwrap();
        std::fs::write(
            dir.join("resume/A.a1.resume"),
            b"d10:added-datei1500000000e11:destination11:/data/films9:done-datei1500000600e6:labelsl1:xe8:progressd4:have3:alle8:uploadedi9ee",
        )
        .unwrap();
        let s = scan_transmission(&dir, true, true).unwrap();
        assert_eq!(s.cands.len(), 1);
        let a = &s.cands[0];
        assert_eq!(
            a.dates,
            AddDates {
                added: Some(1_500_000_000),
                completed: Some(1_500_000_600),
            }
        );
        assert_eq!(
            (a.name.as_str(), a.category.as_str(), a.save_path.as_str()),
            ("Alpha", "films", "/data/films")
        );
        assert_eq!(a.content, join("/data/films", "Alpha"));
        #[cfg(unix)]
        assert_eq!(a.content, "/data/films/Alpha");
        assert!(a.complete);
        assert_eq!((a.uploaded, a.tags.clone()), (9, vec!["x".to_string()]));
        // Guessing a path would make the engine re-download a library that is
        // already sitting on disk.
        assert_eq!(s.without_resume, 1);
        assert_eq!(s.problems.len(), 1, "an unreadable .torrent is reported");
        let plain = scan_transmission(&dir, false, false).unwrap();
        assert!(plain.cands[0].category.is_empty() && plain.cands[0].tags.is_empty());
        assert!(scan_transmission(&dir.join("nope"), true, true)
            .unwrap_err()
            .contains("no torrents folder"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_transmission_scan_refusal_does_not_echo_the_path_or_the_os_error() {
        let dir = std::env::temp_dir().join(format!("hy-tr-uniform-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("torrents")).unwrap();
        std::fs::write(dir.join("torrents/C.c3.torrent"), b"junk").unwrap();
        let shown = dir.to_string_lossy().into_owned();

        // Missing folder, and a folder that is a plain file: one answer.
        let missing = scan_transmission(&dir.join("nope"), true, true).unwrap_err();
        let plain_file = dir.join("afile");
        std::fs::write(&plain_file, b"x").unwrap();
        let not_dir = scan_transmission(&plain_file, true, true).unwrap_err();
        assert_eq!(
            missing, not_dir,
            "not-found and not-a-directory must read alike"
        );
        assert!(
            !missing.contains(&shown),
            "the probed path is echoed: {missing}"
        );
        assert!(!missing.to_lowercase().contains("os error"), "{missing}");

        // A torrent that does not parse is named by its file name, not its path.
        let s = scan_transmission(&dir, true, true).unwrap();
        assert_eq!(s.problems.len(), 1);
        assert!(
            !s.problems[0].contains(&shown),
            "a full path is echoed: {}",
            s.problems[0]
        );
        assert!(s.problems[0].contains("C.c3.torrent"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Files of a block each, the second one padding.
    fn padded() -> Vec<u8> {
        let mut v = b"d4:infod5:filesl".to_vec();
        for (attr, path) in [("", "1:a"), ("4:attr1:p", "1:p"), ("", "1:b"), ("", "1:c")] {
            v.extend_from_slice(format!("d{attr}6:lengthi16384e4:pathl{path}ee").as_bytes());
        }
        v.extend_from_slice(b"e4:name4:pack12:piece lengthi16384e6:pieces80:");
        v.extend_from_slice(&[7; 80]);
        v.extend_from_slice(b"ee");
        v
    }

    /// The files Transmission does not download are not downloaded here, and
    /// the torrent counts as complete once the others are there.
    #[test]
    fn files_left_out_in_transmission_are_left_out_here() {
        let dir = std::env::temp_dir().join(format!("tr-dnd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("torrents")).unwrap();
        std::fs::create_dir_all(dir.join("resume")).unwrap();
        std::fs::write(dir.join("torrents/A.torrent"), padded()).unwrap();
        let read = |dnd: &str, priority: &str, blocks: u8| {
            let mut r = format!(
                "d11:destination5:/data3:dndl{dnd}e8:priorityl{priority}e8:progressd6:blocks1:"
            )
            .into_bytes();
            r.push(blocks);
            r.extend_from_slice(b"ee");
            std::fs::write(dir.join("resume/A.resume"), r).unwrap();
            let c = scan_transmission(&dir, true, true).unwrap().cands.remove(0);
            (c.file_prio, c.skips_files, c.complete)
        };
        let normal = "i0ei0ei0ei0e";
        // Padding is in Transmission's list, not in this one.
        assert_eq!(
            read("i0ei0ei1ei0e", "i0ei0ei0ei1e", 0b1101_0000),
            (vec![1, 0, 6], true, true)
        );
        assert_eq!(
            read("i0ei0ei1ei0e", normal, 0b1100_0000),
            (vec![1, 0, 1], true, false),
            "the last file is missing"
        );
        assert_eq!(read(normal, normal, 0b1101_0000), (vec![], false, false));
        // A list of other files does not say which: not started.
        assert_eq!(read("i1ei0e", normal, 0xF0).0, Vec::<u8>::new());
        let s = scan_transmission(&dir, true, true).unwrap();
        assert!(s.cands[0].stopped && s.problems.len() == 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            for (name, data) in entries {
                z.start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                z.write_all(data).unwrap();
            }
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn an_uploaded_zip_is_unpacked_and_its_config_root_found() {
        let into = std::env::temp_dir().join(format!("tr-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&into);
        std::fs::create_dir_all(&into).unwrap();
        let z = zip_of(&[
            ("transmission/torrents/A.torrent", b"x"),
            ("transmission/resume/A.resume", b"y"),
        ]);
        let root = unpack_zip(&z, &into).unwrap();
        assert_eq!(root, into.join("transmission"));
        assert!(root.join("resume/A.resume").exists());
        let _ = std::fs::remove_dir_all(&into);

        std::fs::create_dir_all(&into).unwrap();
        let evil = zip_of(&[("../escape.txt", b"x")]);
        assert!(unpack_zip(&evil, &into).unwrap_err().contains("outside"));
        assert!(!into.parent().unwrap().join("escape.txt").exists());
        assert!(unpack_zip(&zip_of(&[("readme.txt", b"x")]), &into)
            .unwrap_err()
            .contains("no torrents/"));
        let _ = std::fs::remove_dir_all(&into);
    }

    /// A symlink entry (unix mode S_IFLNK) is stored by zip as a file whose
    /// content is the link target. Unpacking must write it as that plain file:
    /// never a link, and nothing created or written at the place it points to.
    #[cfg(unix)]
    #[test]
    fn a_symlink_entry_never_becomes_a_symlink_nor_reaches_outside() {
        let base = std::env::temp_dir().join(format!("tr-zip-lnk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let into = base.join("into");
        let outside = base.join("outside");
        std::fs::create_dir_all(&into).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("transmission/torrents/A.torrent", opts)
                .unwrap();
            z.write_all(b"x").unwrap();
            // A link out of the folder, then a file written "through" it.
            z.add_symlink("transmission/escape", "../../outside", opts)
                .unwrap();
            z.add_symlink("transmission/abs", outside.to_str().unwrap(), opts)
                .unwrap();
            z.start_file("transmission/escape/pwned.txt", opts).unwrap();
            z.write_all(b"pwned").unwrap();
            z.finish().unwrap();
        }
        let bytes = buf.into_inner();
        // Whether the archive is accepted or refused, the guarantees hold.
        let _ = unpack_zip(&bytes, &into);

        fn symlinks_under(dir: &Path, found: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                let ft = e.file_type().unwrap();
                if ft.is_symlink() {
                    found.push(p);
                } else if ft.is_dir() {
                    symlinks_under(&p, found);
                }
            }
        }
        let mut links = Vec::new();
        symlinks_under(&into, &mut links);
        assert!(links.is_empty(), "no symlink may be created: {links:?}");
        assert_eq!(
            std::fs::read_dir(&outside).unwrap().count(),
            0,
            "nothing may appear outside `into`"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// A qBittorrent WebUI on HTTPS with a self-signed certificate, as most are.
#[cfg(test)]
pub mod self_signed_qbit {
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::rustls;

    /// Start one on a free local port and return its address. It logs anyone
    /// in, says WebAPI 2.11.2 and lists one complete torrent, `behind tls`.
    pub async fn start() -> std::net::SocketAddr {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        // A throwaway certificate for `localhost` and `127.0.0.1`, signed by
        // its own key and made for this run: no key sits in the source. Not a
        // CA: a plain server certificate that no authority vouches for, which
        // is what a WebUI is given.
        let made = rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])
            .unwrap();
        let cert = CertificateDer::from(made.cert.der().to_vec());
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(made.key_pair.serialize_der()));
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    // A client that refuses the certificate stops here.
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let Some(path) = read_request(&mut tls).await else {
                        return;
                    };
                    let _ = tls.write_all(answer(&path).as_bytes()).await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        addr
    }

    /// The path of one HTTP/1.1 request, its body read and dropped: closing
    /// with unread bytes would reset the connection under the answer.
    async fn read_request<S: tokio::io::AsyncRead + Unpin>(s: &mut S) -> Option<String> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            let n = s.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
        let length: usize = head
            .lines()
            .filter_map(|l| l.split_once(':'))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse().ok())
            .unwrap_or(0);
        let mut have = buf.len() - head_end;
        while have < length {
            let n = s.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            have += n;
        }
        let target = head.lines().next()?.split_whitespace().nth(1)?;
        Some(target.split('?').next()?.to_string())
    }

    fn answer(path: &str) -> String {
        let (status, extra, body) = match path {
            // qBittorrent 5.x: a 204 with an empty body.
            "/api/v2/auth/login" => ("204 No Content", "Set-Cookie: SID=tls; path=/\r\n", ""),
            "/api/v2/app/webapiVersion" => ("200 OK", "", "2.11.2"),
            "/api/v2/torrents/info" => (
                "200 OK",
                "Content-Type: application/json\r\n",
                r#"[{"hash":"aa","name":"behind tls","save_path":"/nowhere","progress":1.0}]"#,
            ),
            _ => ("404 Not Found", "", ""),
        };
        format!(
            "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }
}

/// The import against a fake qBittorrent: what happens when it misbehaves.
#[cfg(test)]
mod qbit_session_tests {
    use super::*;
    use axum::extract::{Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        logins: AtomicUsize,
        /// Once set, every login is refused, as after a password change.
        refuse_logins: std::sync::atomic::AtomicBool,
        /// Once set, every login never answers in time.
        hang_logins: std::sync::atomic::AtomicBool,
        calls: Mutex<HashMap<String, usize>>,
    }

    /// Hash names a behaviour: `flaky` fails twice with a 500, `expired`
    /// refuses the first session, `magnet` is qBit's 409, `down` never answers
    /// anything but 503.
    async fn export(
        State(f): State<Arc<Fake>>,
        Query(q): Query<HashMap<String, String>>,
        headers: HeaderMap,
    ) -> axum::response::Response {
        let hash = q.get("hash").cloned().unwrap_or_default();
        let n = {
            let mut calls = f.calls.lock().unwrap();
            let n = calls.entry(hash.clone()).or_default();
            *n += 1;
            *n
        };
        let cookie = headers
            .get("cookie")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let ok = (StatusCode::OK, b"d4:infode".to_vec()).into_response();
        if ["partial", "other", "unlisted"].contains(&hash.as_str()) {
            let t = format!(
                "d4:infod5:filesld6:lengthi3e4:pathl1:aeed6:lengthi5e4:pathl1:beee\
                 4:name1:P12:piece lengthi16384e6:pieces20:{}ee",
                "h".repeat(20)
            );
            return (StatusCode::OK, t.into_bytes()).into_response();
        }
        match hash.as_str() {
            "flaky" if n <= 2 => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            "expired" if cookie == "SID=1" => StatusCode::FORBIDDEN.into_response(),
            "magnet" => StatusCode::CONFLICT.into_response(),
            "hybrid" => (
                StatusCode::CONFLICT,
                "Unable to export torrent file. Error: a piece layer is invalid\n",
            )
                .into_response(),
            "novel" => (StatusCode::CONFLICT, "x".repeat(5000)).into_response(),
            "slow" => {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                ok
            }
            "down" => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            // What qBittorrent answers for a hash it does not hold.
            "gone" => (StatusCode::NOT_FOUND, "Not Found").into_response(),
            _ => ok,
        }
    }

    /// `partial` is one file of 3 bytes downloaded and one of 5 left out.
    async fn files(Query(q): Query<HashMap<String, String>>) -> axum::response::Response {
        match q.get("hash").map(String::as_str) {
            Some("partial") => {
                r#"[{"index":0,"name":"P/a","size":3,"priority":6},{"index":1,"name":"P/b","size":5,"priority":0}]"#
                    .into_response()
            }
            Some("other") => r#"[{"index":0,"size":9,"priority":0}]"#.into_response(),
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }

    async fn login(State(f): State<Arc<Fake>>) -> axum::response::Response {
        let n = f.logins.fetch_add(1, Ordering::Relaxed) + 1;
        if f.hang_logins.load(Ordering::Relaxed) {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
        if f.refuse_logins.load(Ordering::Relaxed) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        ([("set-cookie", format!("SID={n}; HttpOnly"))], "Ok.").into_response()
    }

    /// ⭐ A torrent with files left out: qBittorrent calls it complete, and it
    /// went in trusted whole, into error over the files that are not there.
    /// It is added for a check instead, with the priorities; stopped when they
    /// cannot be matched; not at all when they cannot be read.
    #[tokio::test]
    async fn skipped_files_are_carried_and_never_trusted() {
        let dir = std::env::temp_dir().join(format!("imp-skip-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("P")).unwrap();
        let cand = |hash: &str| {
            Candidate::from_qbit(&QbitTorrent {
                hash: hash.into(),
                name: "P".into(),
                save_path: dir.to_string_lossy().into_owned(),
                progress: 1.0,
                total_size: 8,
                size: Some(3),
                ..Default::default()
            })
        };
        assert!(
            !Candidate::from_qbit(&QbitTorrent {
                total_size: 8,
                size: Some(8),
                ..Default::default()
            })
            .skips_files
        );
        let (_f, q) = fake().await;
        let got = Arc::new(Mutex::new(Vec::new()));
        let seen = got.clone();
        let add: AddFn = Arc::new(move |r| {
            let mut g = seen.lock().unwrap();
            g.push((r.plan, r.file_prio, r.note.is_some()));
            Ok(Added::Resumed)
        });
        let progress = Arc::new(Progress::default());
        let choices = Choices {
            start_stopped: false,
            ..Default::default()
        };
        run_job(
            vec![cand("partial"), cand("other"), cand("unlisted")],
            Some(q),
            choices,
            progress.clone(),
            Arc::new(|_| {}),
            add,
        )
        .await;
        let got = got.lock().unwrap().clone();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(!got[0].0.seed_mode && !got[0].0.paused && !got[0].2);
        assert_eq!(got[0].1, vec![6, 0]);
        assert!(
            !got[1].0.seed_mode && got[1].0.paused && got[1].2,
            "{got:?}"
        );
        assert!(got[1].1.is_empty());
        let failures = progress.failures.lock().unwrap().clone();
        assert_eq!(failures.len(), 1);
        assert!(failures[0].error.contains("files unlisted"), "{failures:?}");
        std::fs::remove_dir_all(dir).ok();
    }

    async fn fake() -> (Arc<Fake>, Qbit) {
        let f = Arc::new(Fake::default());
        let app = axum::Router::new()
            .route("/api/v2/auth/login", axum::routing::post(login))
            .route("/api/v2/torrents/export", axum::routing::get(export))
            .route("/api/v2/torrents/files", axum::routing::get(files))
            .with_state(f.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let creds = QbitCreds {
            url: format!("http://{addr}"),
            username: "u".into(),
            password: "p".into(),
            insecure: false,
        };
        let mut q = Qbit::login(&creds).await.expect("login");
        q.backoff = std::time::Duration::from_millis(1);
        (f, q)
    }

    fn calls(f: &Fake, hash: &str) -> usize {
        f.calls.lock().unwrap().get(hash).copied().unwrap_or(0)
    }

    #[tokio::test]
    async fn a_transient_error_is_retried_until_the_torrent_comes() {
        let (f, q) = fake().await;
        assert!(q.export("flaky").await.is_ok());
        assert_eq!(calls(&f, "flaky"), 3);
    }

    #[tokio::test]
    async fn an_expired_session_is_renewed_and_the_export_carries_on() {
        let (f, q) = fake().await;
        assert!(q.export("expired").await.is_ok());
        assert_eq!(f.logins.load(Ordering::Relaxed), 2, "logged in again once");
        assert_eq!(calls(&f, "expired"), 2);
    }

    #[tokio::test]
    async fn a_refused_relogin_ends_the_export_at_once() {
        let (f, q) = fake().await;
        f.refuse_logins.store(true, Ordering::Relaxed);
        let err = q.export("expired").await.unwrap_err();
        assert!(err.login_refused, "{err}");
        assert!(!err.network, "qBittorrent answered");
        assert!(err.message.contains("refused the login"), "{err}");
        assert_eq!(calls(&f, "expired"), 1, "no further export attempts");
        assert_eq!(
            f.logins.load(Ordering::Relaxed),
            2,
            "one login after the first, then no more"
        );
    }

    #[tokio::test]
    async fn a_login_that_gets_no_answer_is_a_network_failure_not_a_refusal() {
        let (f, mut q) = fake().await;
        // Keep the session cookie (SID=1, which the fake expires) and only
        // shorten the client's timeout, so a login can time out.
        q.client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(100))
            .build()
            .unwrap();
        f.hang_logins.store(true, Ordering::Relaxed);
        let err = q.export("expired").await.unwrap_err();
        assert!(err.network, "no answer is a network failure: {err}");
        assert!(!err.login_refused, "not a refusal: {err}");
        assert!(err.message.contains("cannot reach"), "{err}");
        assert_eq!(
            calls(&f, "expired"),
            EXPORT_ATTEMPTS as usize,
            "retried like a network failure, not stopped at once"
        );
    }

    #[tokio::test]
    async fn a_refused_login_stops_the_job_and_keeps_the_rest_for_a_retry() {
        let (f, q) = fake().await;
        f.refuse_logins.store(true, Ordering::Relaxed);
        // The first export finds the session gone and the login is refused;
        // the other three (two that would answer, one that hangs) never run.
        let mut cands = qbit_cands(4);
        cands[0].source = Source::Qbit("expired".into());
        let (progress, added) = run(cands, q).await;

        assert_eq!(*added.lock().unwrap(), 0);
        assert_eq!(progress.failed.load(Ordering::Relaxed), 1);
        assert_eq!(progress.not_attempted.load(Ordering::Relaxed), 3);
        assert_eq!(calls(&f, "expired"), 1);
        assert_eq!(calls(&f, "ok0"), 0);
        assert_eq!(calls(&f, "slow"), 0);
        assert_eq!(progress.phase.read().unwrap().as_str(), "paused");
        let err = progress.error.read().unwrap().clone();
        assert!(err.contains("refused the login"), "{err}");
        assert!(err.contains("3 torrents not attempted"), "{err}");
        assert!(progress.retry.lock().unwrap().is_some(), "retry kit kept");
    }

    #[tokio::test]
    async fn a_magnet_without_metadata_is_not_asked_again() {
        let (f, q) = fake().await;
        let err = q.export("magnet").await.unwrap_err();
        assert!(err.message.contains("http 409"), "{err}");
        assert!(!err.network, "qBittorrent answered");
        assert_eq!(calls(&f, "magnet"), 1);
    }

    #[tokio::test]
    async fn a_client_that_stays_down_fails_after_a_bounded_number_of_tries() {
        let (f, q) = fake().await;
        let err = q.export("down").await.unwrap_err();
        assert!(err.message.contains("gave up"), "{err}");
        assert_eq!(calls(&f, "down"), EXPORT_ATTEMPTS as usize);
    }

    #[tokio::test]
    async fn a_409_carries_what_qbittorrent_said() {
        let (_f, q) = fake().await;
        let err = q.export("hybrid").await.unwrap_err();
        assert!(
            err.message.ends_with(
                "http 409: Unable to export torrent file. Error: a piece layer is invalid"
            ),
            "{err}"
        );
        assert!(!err.message.contains("no metadata"), "{err}");
        let long = q.export("novel").await.unwrap_err();
        assert!(
            long.message.len() < 300 && long.message.ends_with("..."),
            "capped: {}",
            long.message.len()
        );
    }

    #[tokio::test]
    async fn a_404_says_the_torrent_is_no_longer_in_qbittorrent() {
        let (f, q) = fake().await;
        let err = q.export("gone").await.unwrap_err();
        assert_eq!(
            err.message, "export gone: http 404: no longer in qBittorrent",
            "{err}"
        );
        assert!(!err.network, "an answer, not a network failure");
        assert_eq!(calls(&f, "gone"), 1, "asking again changes nothing");
    }

    #[tokio::test]
    async fn a_refused_connection_names_its_cause() {
        let (_f, mut q) = fake().await;
        // A port nothing listens on: bind one, then drop it.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        q.base = format!("http://127.0.0.1:{port}");
        let err = q.export("aa").await.unwrap_err();
        assert!(err.network);
        assert!(err.message.contains("error sending request"), "{err}");
        assert!(
            names_a_refusal(&err.message),
            "the cause must follow: {err}"
        );
    }

    #[tokio::test]
    async fn a_timeout_names_its_cause() {
        let (_f, q) = fake().await;
        let creds = q.creds().clone();
        let q = Qbit::login_with_timeout(&creds, std::time::Duration::from_millis(150))
            .await
            .unwrap();
        let err = q.fetch_once("export", "slow").await.unwrap_err().0;
        assert!(err.network);
        assert!(
            err.message.to_lowercase().contains("timed out"),
            "the cause must follow: {err}"
        );
    }

    /// A listing that is gzipped only when the client asks, and slower than
    /// the per-request timeout: it must still arrive, and decode.
    #[tokio::test]
    async fn a_large_listing_is_gzipped_and_outlives_the_request_timeout() {
        use std::io::Write;
        async fn listing(headers: HeaderMap) -> axum::response::Response {
            let accepts_gzip = headers
                .get("accept-encoding")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("gzip"));
            if !accepts_gzip {
                return StatusCode::NOT_ACCEPTABLE.into_response();
            }
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            enc.write_all(br#"[{"hash":"aa","name":"big one","ratio_limit":2.0,"seeding_time_limit":60,"inactive_seeding_time_limit":30,"up_limit":1000,"dl_limit":0,"priority":1,"force_start":false,"seq_dl":true,"f_l_piece_prio":false,"super_seeding":false,"auto_tmm":false},{"hash":"bb","name":"two"}]"#)
                .unwrap();
            let gz = enc.finish().unwrap();
            ([("content-encoding", "gzip")], gz).into_response()
        }
        let app = axum::Router::new()
            .route("/api/v2/auth/login", axum::routing::post(login))
            .route("/api/v2/torrents/info", axum::routing::get(listing))
            .with_state(Arc::new(Fake::default()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let creds = QbitCreds {
            url: format!("http://{addr}"),
            username: "u".into(),
            password: "p".into(),
            insecure: false,
        };
        // The client gives up on any request after 150 ms; the listing alone
        // is allowed far longer.
        let q = Qbit::login_with_timeout(&creds, std::time::Duration::from_millis(150))
            .await
            .unwrap();
        let list = q.torrents().await.expect("the listing arrives and decodes");
        let names: Vec<_> = list.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["big one", "two"]);
        assert_eq!(list[0].ratio_limit, 2.0);
        assert_eq!(list[0].up_limit, 1000);
        assert!(list[0].seq_dl);
        assert_eq!(
            list[1].ratio_limit, -2.0,
            "a row without the fields follows"
        );
    }

    fn https_creds(addr: std::net::SocketAddr, insecure: bool) -> QbitCreds {
        QbitCreds {
            url: format!("https://{addr}"),
            username: "u".into(),
            password: "p".into(),
            insecure,
        }
    }

    /// Issue #94: the wizard said "error sending request" for a self-signed
    /// WebUI, the same words as for a host that is down.
    #[tokio::test]
    async fn a_self_signed_webui_is_refused_by_default_with_an_error_that_names_the_certificate() {
        let addr = super::self_signed_qbit::start().await;
        let err = Qbit::login(&https_creds(addr, false))
            .await
            .err()
            .expect("an untrusted certificate is never accepted by default");
        assert!(
            err.contains("certificate this system does not trust"),
            "{err}"
        );
        // rustls' own reason travels too.
        assert!(err.contains("UnknownIssuer"), "{err}");
        // And the way past it.
        assert!(
            err.contains("Trust this qBittorrent's certificate"),
            "{err}"
        );
        assert!(!err.contains("cannot reach"), "{err}");
    }

    #[tokio::test]
    async fn a_self_signed_webui_is_imported_from_when_the_user_trusts_its_certificate() {
        let addr = super::self_signed_qbit::start().await;
        let q = Qbit::login(&https_creds(addr, true))
            .await
            .expect("the certificate is trusted for this import");
        let list = q
            .torrents()
            .await
            .expect("the listing comes over the same client");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "behind tls");
        // A retry of the failed ones logs in from these, so it connects the
        // same way without asking again.
        assert!(q.creds().insecure);
        // Trusting it for one import trusts it for nothing else.
        let err = Qbit::login(&https_creds(addr, false)).await.err();
        assert!(err.is_some_and(|e| e.contains("does not trust")));
    }

    /// A host that does not answer keeps its own words: only a refused
    /// certificate is called one.
    #[tokio::test]
    async fn an_unreachable_https_webui_is_not_called_a_certificate_problem() {
        let creds = QbitCreds {
            url: "https://127.0.0.1:1".into(),
            username: "u".into(),
            password: "p".into(),
            insecure: false,
        };
        let err = Qbit::login(&creds).await.err().unwrap();
        assert!(
            err.starts_with("cannot reach qBittorrent at https://127.0.0.1:1"),
            "{err}"
        );
    }

    #[test]
    fn the_certificate_is_checked_unless_the_body_says_insecure() {
        let plain: QbitCreds = serde_json::from_str(r#"{"url":"https://q:8080"}"#).unwrap();
        assert!(!plain.insecure);
        let trusted: QbitCreds =
            serde_json::from_str(r#"{"url":"https://q:8080","insecure":true}"#).unwrap();
        assert!(trusted.insecure);
    }

    #[test]
    fn webapi_version_reads_three_numbers_and_nothing_else() {
        assert_eq!(webapi_version("2.8.11\n"), Some((2, 8, 11)));
        assert_eq!(webapi_version("2.7.0"), Some((2, 7, 0)));
        assert_eq!(webapi_version("2.8"), None);
        assert_eq!(webapi_version("2.8.11.1"), None); // leak-ok: a version, not an IP
        assert_eq!(webapi_version("<html>"), None);
        assert!(webapi_version("2.7.9").unwrap() < EXPORT_WEBAPI);
        assert!(webapi_version("2.8.11").unwrap() >= EXPORT_WEBAPI);
    }

    /// A qBittorrent that logs in and answers `webapiVersion` with `version`,
    /// or with a 404 when it has no such endpoint (older than 4.1).
    async fn old_qbit(version: Option<&'static str>) -> Qbit {
        let app = axum::Router::new()
            .route(
                "/api/v2/auth/login",
                axum::routing::post(|| async { "Ok." }),
            )
            .route(
                "/api/v2/app/webapiVersion",
                axum::routing::get(move || async move {
                    match version {
                        Some(v) => v.into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let creds = QbitCreds {
            url: format!("http://{addr}"),
            username: "u".into(),
            password: "p".into(),
            insecure: false,
        };
        Qbit::login(&creds).await.expect("login")
    }

    #[tokio::test]
    async fn a_qbittorrent_older_than_4_5_is_refused_before_the_library_is_asked_for() {
        let err = old_qbit(Some("2.7.0"))
            .await
            .check_export_supported()
            .await
            .unwrap_err();
        assert!(err.contains("4.5"), "{err}");
        assert!(err.contains("2.7.0"), "{err}");
    }

    #[tokio::test]
    async fn a_qbittorrent_without_a_webapi_version_endpoint_is_refused() {
        let err = old_qbit(None)
            .await
            .check_export_supported()
            .await
            .unwrap_err();
        assert!(err.contains("older than 4.5"), "{err}");
    }

    /// A qBittorrent that logs in and answers its category list with `reply`
    /// (a status and a body).
    async fn qbit_with_categories(status: u16, body: &'static str) -> Qbit {
        let app = axum::Router::new()
            .route(
                "/api/v2/auth/login",
                axum::routing::post(|| async { "Ok." }),
            )
            .route(
                "/api/v2/torrents/categories",
                axum::routing::get(move || async move {
                    (StatusCode::from_u16(status).unwrap(), body).into_response()
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let creds = QbitCreds {
            url: format!("http://{addr}"),
            username: "u".into(),
            password: "p".into(),
            insecure: false,
        };
        Qbit::login(&creds).await.expect("login")
    }

    #[tokio::test]
    async fn the_category_list_is_read_with_nested_names_and_extra_fields() {
        let q = qbit_with_categories(
            200,
            r#"{"tv/anime":{"name":"tv/anime","savePath":"/data/anime","download_path":false},
                "Empty":{"name":"Empty","savePath":"","download_path":null}}"#,
        )
        .await;
        let got = q.categories().await;
        assert_eq!(got.len(), 2);
        assert_eq!(got["tv/anime"], "/data/anime");
        assert_eq!(got["Empty"], "");
    }

    #[tokio::test]
    async fn a_failing_category_list_gives_an_empty_map() {
        assert!(qbit_with_categories(404, "Not Found")
            .await
            .categories()
            .await
            .is_empty());
        assert!(qbit_with_categories(500, "x")
            .await
            .categories()
            .await
            .is_empty());
        assert!(qbit_with_categories(200, "not json")
            .await
            .categories()
            .await
            .is_empty());
    }

    #[tokio::test]
    async fn the_job_creates_a_listed_category_with_no_torrent_and_survives_a_404() {
        for (status, body, expect) in [
            (
                200,
                r#"{"Empty":{"name":"Empty","savePath":"/data/empty"}}"#,
                Some("/data/empty"),
            ),
            (404, "Not Found", None),
        ] {
            let q = qbit_with_categories(status, body).await;
            let listed = q.categories().await;
            let seen = Arc::new(std::sync::Mutex::new(BTreeMap::new()));
            let s = seen.clone();
            let cats: CategoryFn = Arc::new(move |m| *s.lock().unwrap() = m.clone());
            let add: AddFn = Arc::new(|_| Ok(Added::Seeded));
            let progress = Arc::new(Progress::default());
            run_job_listed(
                vec![],
                listed,
                None,
                Choices::default(),
                progress,
                cats,
                add,
            )
            .await;
            let got = seen.lock().unwrap().get("Empty").cloned();
            assert_eq!(got.as_deref(), expect);
        }
    }

    #[tokio::test]
    async fn a_qbittorrent_4_5_or_newer_passes_the_check() {
        assert!(old_qbit(Some("2.8.11"))
            .await
            .check_export_supported()
            .await
            .is_ok());
        assert!(old_qbit(Some("2.11.2"))
            .await
            .check_export_supported()
            .await
            .is_ok());
    }

    #[test]
    fn a_source_already_in_the_parent_text_is_not_repeated() {
        #[derive(Debug)]
        struct E(&'static str, Option<Box<E>>);
        impl std::fmt::Display for E {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.0)
            }
        }
        impl std::error::Error for E {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                self.1.as_deref().map(|e| e as _)
            }
        }
        let e = E(
            "top: mid",
            Some(Box::new(E("mid", Some(Box::new(E("root", None)))))),
        );
        assert_eq!(error_chain(&e), "top: mid: root");
    }

    /// Candidates for the fake: the first two answer, the rest hang.
    fn qbit_cands(n: usize) -> Vec<Candidate> {
        (0..n)
            .map(|i| Candidate {
                source: Source::Qbit(if i < 2 {
                    format!("ok{i}")
                } else {
                    "slow".into()
                }),
                name: format!("torrent {i}"),
                ..file_cand("x", PathBuf::new())
            })
            .collect()
    }

    async fn run(cands: Vec<Candidate>, q: Qbit) -> (Arc<Progress>, Arc<Mutex<usize>>) {
        let added = Arc::new(Mutex::new(0usize));
        let counter = added.clone();
        let add: AddFn = Arc::new(move |_| {
            *counter.lock().unwrap() += 1;
            Ok(Added::Seeded)
        });
        let cats: CategoryFn = Arc::new(|_| {});
        let progress = Arc::new(Progress::default());
        run_job(
            cands,
            Some(q),
            Choices::default(),
            progress.clone(),
            cats,
            add,
        )
        .await;
        (progress, added)
    }

    /// The same fake, with a client that gives up on a request after 100 ms.
    async fn fast_qbit(q: &Qbit) -> Qbit {
        let mut q2 = Qbit::login_with_timeout(q.creds(), std::time::Duration::from_millis(100))
            .await
            .unwrap();
        q2.backoff = std::time::Duration::from_millis(1);
        q2
    }

    #[tokio::test]
    async fn a_client_that_stops_answering_pauses_the_job_and_names_the_suspect() {
        let (f, q) = fake().await;
        let q = fast_qbit(&q).await;
        // 2 exports answer, then 3 hang (the stop), then 5 are never tried.
        let (progress, added) = run(qbit_cands(10), q).await;

        assert_eq!(*added.lock().unwrap(), 2);
        assert_eq!(progress.seeded.load(Ordering::Relaxed), 2);
        assert_eq!(progress.failed.load(Ordering::Relaxed), NETWORK_STOP_AFTER);
        assert_eq!(progress.not_attempted.load(Ordering::Relaxed), 5);
        assert_eq!(
            progress.done.load(Ordering::Relaxed),
            2 + NETWORK_STOP_AFTER
        );
        assert_eq!(
            calls(&f, "slow"),
            NETWORK_STOP_AFTER * EXPORT_ATTEMPTS as usize
        );
        assert!(progress.finished.load(Ordering::Relaxed));
        assert_eq!(progress.phase.read().unwrap().as_str(), "paused");
        let err = progress.error.read().unwrap().clone();
        assert_eq!(
            err,
            "qBittorrent stopped answering at torrent 2; 5 torrents not attempted, retry when it is back"
        );
        assert_eq!(progress.stalled_at.read().unwrap().as_str(), "torrent 2");
        let kit = progress.retry.lock().unwrap().clone().expect("a retry kit");
        let names: Vec<_> = kit.cands.iter().map(|c| c.name.clone()).collect();
        assert_eq!(
            names,
            (2..10).map(|i| format!("torrent {i}")).collect::<Vec<_>>(),
            "the failed and the untried, in order"
        );
        let json = progress.as_json();
        assert_eq!(json["not_attempted"], 5);
        assert_eq!(json["stalled_at"], "torrent 2");
        // The other candidate: the last torrent qBittorrent answered for.
        assert_eq!(json["last_ok"], "torrent 1");
        assert_eq!(json["retryable"], true);
        let fails = progress.failures.lock().unwrap().clone();
        assert!(
            fails[0].error.to_lowercase().contains("timed out"),
            "{}",
            fails[0].error
        );
    }

    #[tokio::test]
    async fn an_answer_ends_the_run_of_network_failures() {
        // slow, slow, 409, slow, slow: never three in a row, so no pause.
        let (_f, q) = fake().await;
        let q = fast_qbit(&q).await;
        let cands: Vec<Candidate> = ["ok0", "slow", "slow", "magnet", "slow", "slow", "ok1"]
            .iter()
            .enumerate()
            .map(|(i, h)| Candidate {
                source: Source::Qbit((*h).into()),
                name: format!("t{i}"),
                ..file_cand("x", PathBuf::new())
            })
            .collect();
        let (progress, added) = run(cands, q).await;
        assert_eq!(*added.lock().unwrap(), 2, "the last one still went in");
        assert_eq!(progress.not_attempted.load(Ordering::Relaxed), 0);
        assert_eq!(progress.phase.read().unwrap().as_str(), "done");
        assert!(progress.error.read().unwrap().is_empty());
        assert_eq!(progress.failed.load(Ordering::Relaxed), 5);
        assert_eq!(
            progress.stalled_at.read().unwrap().as_str(),
            "t1",
            "the first no-answer after a success"
        );
    }

    #[tokio::test]
    async fn a_client_that_is_down_from_the_start_has_no_suspect_but_still_pauses() {
        let (_f, mut q) = fake().await;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        q.base = format!("http://127.0.0.1:{port}");
        let cands = qbit_cands(6).into_iter().skip(2).collect();
        let (progress, added) = run(cands, q).await;
        assert_eq!(*added.lock().unwrap(), 0);
        assert_eq!(progress.not_attempted.load(Ordering::Relaxed), 1);
        assert!(progress.stalled_at.read().unwrap().is_empty());
        assert!(progress
            .error
            .read()
            .unwrap()
            .starts_with("qBittorrent stopped answering at torrent 2;"));
        let fails = progress.failures.lock().unwrap().clone();
        assert!(names_a_refusal(&fails[0].error), "{}", fails[0].error);
    }

    /// The OS wording is translated on Windows; its code (WSAECONNREFUSED) is not.
    fn names_a_refusal(msg: &str) -> bool {
        msg.to_lowercase().contains("refused") || msg.contains("os error 10061")
    }

    fn file_cand(name: &str, path: PathBuf) -> Candidate {
        Candidate {
            name: name.into(),
            category: String::new(),
            save_path: "/nowhere".into(),
            content: "/nowhere".into(),
            incomplete_dir: String::new(),
            complete: true,
            stopped: false,
            uploaded: 0,
            downloaded: 0,
            tags: Vec::new(),
            source: Source::File(path),
            size: 0,
            skips_files: false,
            file_prio: Vec::new(),
            settings: Default::default(),
            dates: Default::default(),
        }
    }

    /// A one-piece torrent: one file `name` when `files` is empty, else a
    /// `name/` folder holding `files` (a `files` list of one entry included).
    fn torrent_file(dir: &Path, name: &str, files: &[&str]) -> PathBuf {
        let mut info = Vec::new();
        if files.is_empty() {
            info.extend_from_slice(b"d6:lengthi2e");
        } else {
            info.extend_from_slice(b"d5:filesl");
            for f in files {
                info.extend_from_slice(format!("d6:lengthi1e4:pathl{}:{f}ee", f.len()).as_bytes());
            }
            info.push(b'e');
        }
        info.extend_from_slice(format!("4:name{}:{name}", name.len()).as_bytes());
        info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
        info.extend_from_slice(&[7u8; 20]);
        info.push(b'e');
        let mut out = b"d4:info".to_vec();
        out.extend_from_slice(&info);
        out.push(b'e');
        let path = dir.join(format!("{name}.torrent"));
        std::fs::write(&path, out).unwrap();
        path
    }

    /// How the import would add these: every plan, in order.
    async fn plans_for(cands: Vec<Candidate>, choices: Choices) -> Vec<AddPlan> {
        let plans = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = plans.clone();
        let add: AddFn = Arc::new(move |r| {
            seen.lock().unwrap().push(r.plan.clone());
            Ok(Added::Seeded)
        });
        let cats: CategoryFn = Arc::new(|_| {});
        run_job(
            cands,
            None,
            choices,
            Arc::new(Progress::default()),
            cats,
            add,
        )
        .await;
        let out = plans.lock().unwrap().clone();
        out
    }

    /// A single-file torrent that qBittorrent's "Create subfolder" layout put
    /// in a folder of its own is added in that folder, trusted as complete:
    /// added at qBit's save path, it went into error over a file it could not
    /// find, and only moving it by hand brought it back.
    #[tokio::test]
    async fn a_single_file_kept_in_a_subfolder_is_added_in_that_subfolder() {
        let dir = std::env::temp_dir().join(format!("imp-subfolder-{}", std::process::id()));
        let save = dir.join("films");
        std::fs::create_dir_all(save.join("Movie")).unwrap();
        std::fs::write(save.join("Movie/Movie.mkv"), b"xx").unwrap();
        let mut c = file_cand("Movie.mkv", torrent_file(&dir, "Movie.mkv", &[]));
        c.save_path = save.to_string_lossy().into_owned();
        c.content = save.join("Movie/Movie.mkv").to_string_lossy().into_owned();
        let plans = plans_for(vec![c], Choices::default()).await;
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].save_path, save.join("Movie").to_string_lossy());
        assert!(plans[0].seed_mode, "its data is where it is now added");
        std::fs::remove_dir_all(dir).ok();
    }

    /// Data the source keeps in a layout the import does not reproduce -- a
    /// renamed file, a multi-file torrent without its folder -- goes in stopped
    /// and untrusted, even when the wizard says start: trusted, it sat in
    /// error; started, a check finding nothing would download it all again.
    #[tokio::test]
    async fn data_kept_where_hydranos_does_not_look_is_added_stopped_and_untrusted() {
        let dir = std::env::temp_dir().join(format!("imp-elsewhere-{}", std::process::id()));
        let save = dir.join("dl");
        std::fs::create_dir_all(&save).unwrap();
        std::fs::write(save.join("renamed.mkv"), b"xx").unwrap();
        std::fs::write(save.join("a"), b"x").unwrap();
        let mut renamed = file_cand("Show.mkv", torrent_file(&dir, "Show.mkv", &[]));
        renamed.save_path = save.to_string_lossy().into_owned();
        renamed.content = save.join("renamed.mkv").to_string_lossy().into_owned();
        // qBit's "Don't create subfolder": the files sit in the save path.
        let mut rootless = file_cand("Pack", torrent_file(&dir, "Pack", &["a", "b"]));
        rootless.save_path = save.to_string_lossy().into_owned();
        rootless.content = save.to_string_lossy().into_owned();
        // A folder torrent's only file, renamed: in the right folder, under
        // a name Hydranos will not look for.
        std::fs::create_dir_all(save.join("Solo")).unwrap();
        std::fs::write(save.join("Solo/renamed.mkv"), b"x").unwrap();
        let mut lone = file_cand("Solo", torrent_file(&dir, "Solo", &["Movie.mkv"]));
        lone.save_path = save.to_string_lossy().into_owned();
        lone.content = save.join("Solo/renamed.mkv").to_string_lossy().into_owned();
        // A single file in a folder outside the save path (qBittorrent's
        // folder for incomplete torrents), as qBittorrent writes it until it
        // is complete: only `Temp.mkv.!qB` is there. Not made the torrent's
        // home, and not downloaded again next to it either.
        std::fs::create_dir_all(dir.join("incomplete")).unwrap();
        std::fs::write(dir.join("incomplete/Temp.mkv.!qB"), b"x").unwrap();
        let mut temp = file_cand("Temp.mkv", torrent_file(&dir, "Temp.mkv", &[]));
        temp.save_path = save.to_string_lossy().into_owned();
        temp.content = dir
            .join("incomplete/Temp.mkv")
            .to_string_lossy()
            .into_owned();
        let start = Choices {
            path_map: BTreeMap::new(),
            start_stopped: false,
        };
        let plans = plans_for(vec![renamed, rootless, lone, temp], start).await;
        assert_eq!(plans.len(), 4);
        assert_eq!(plans[3].save_path, save.to_string_lossy());
        for p in &plans {
            assert!(p.paused, "{p:?}");
            assert!(!p.seed_mode, "{p:?}");
        }
        std::fs::remove_dir_all(dir).ok();
    }

    /// A folder torrent holding one file is where Hydranos looks: qBittorrent
    /// names that file as its content (`save/Pack/Movie.mkv`), not the folder,
    /// and that is no reason to hold it. Added trusted, as the wizard says.
    #[tokio::test]
    async fn a_folder_torrent_of_one_file_in_place_is_added_as_it_is() {
        let dir = std::env::temp_dir().join(format!("imp-onefile-{}", std::process::id()));
        let save = dir.join("dl");
        std::fs::create_dir_all(save.join("Pack")).unwrap();
        std::fs::write(save.join("Pack/Movie.mkv"), b"x").unwrap();
        let mut c = file_cand("Pack", torrent_file(&dir, "Pack", &["Movie.mkv"]));
        c.save_path = save.to_string_lossy().into_owned();
        c.content = save.join("Pack/Movie.mkv").to_string_lossy().into_owned();
        let start = Choices {
            path_map: BTreeMap::new(),
            start_stopped: false,
        };
        let plans = plans_for(vec![c.clone()], start).await;
        assert_eq!(plans[0].save_path, save.to_string_lossy());
        assert!(!plans[0].paused && plans[0].seed_mode, "{:?}", plans[0]);
        let p = preview(&[c], &Choices::default(), |_| true);
        assert_eq!((p.data_found, p.data_elsewhere), (1, 0));
        std::fs::remove_dir_all(dir).ok();
    }

    /// The wizard's "data found" counts what the import will find: a file in
    /// its own subfolder is found, data in a layout it does not reproduce is
    /// not -- counting it promised a seed that ended in error.
    #[test]
    fn the_preview_counts_only_data_the_import_will_find() {
        let cand = |name: &str, content: &str| Candidate {
            name: name.into(),
            save_path: "/dl".into(),
            content: content.into(),
            ..file_cand(name, PathBuf::new())
        };
        let cands = vec![
            cand("Film.mkv", "/dl/Film.mkv"),
            cand("Movie.mkv", "/dl/Movie/Movie.mkv"),
            cand("Show.mkv", "/dl/renamed.mkv"),
        ];
        let p = preview(&cands, &Choices::default(), |_| true);
        assert_eq!(p.data_checked, 3);
        assert_eq!(p.data_found, 2);
    }

    /// Data that is gone is not held: its source path does not match where
    /// Hydranos looks, but nothing is there to protect, so it goes in as the
    /// wizard says, without a note naming an empty place.
    #[tokio::test]
    async fn data_that_is_gone_is_neither_held_nor_noted() {
        let dir = std::env::temp_dir().join(format!("imp-gone-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("dl")).unwrap();
        let mut c = file_cand("Show.mkv", torrent_file(&dir, "Show.mkv", &[]));
        c.save_path = dir.join("dl").to_string_lossy().into_owned();
        c.content = dir.join("dl/renamed.mkv").to_string_lossy().into_owned();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let add: AddFn = Arc::new(move |r| {
            log.lock().unwrap().push((r.plan.clone(), r.note.clone()));
            Ok(Added::Resumed)
        });
        let start = Choices {
            path_map: BTreeMap::new(),
            start_stopped: false,
        };
        let cats: CategoryFn = Arc::new(|_| {});
        run_job(
            vec![c],
            None,
            start,
            Arc::new(Progress::default()),
            cats,
            add,
        )
        .await;
        let (plan, note) = seen.lock().unwrap()[0].clone();
        assert!(!plan.paused && !plan.seed_mode, "{plan:?}");
        assert_eq!(note, None);
        std::fs::remove_dir_all(dir).ok();
    }

    /// Every plan and note, in order.
    async fn added_with_notes(
        cands: Vec<Candidate>,
        choices: Choices,
    ) -> Vec<(AddPlan, Option<String>)> {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let add: AddFn = Arc::new(move |r| {
            log.lock().unwrap().push((r.plan.clone(), r.note.clone()));
            Ok(Added::Resumed)
        });
        let cats: CategoryFn = Arc::new(|_| {});
        run_job(
            cands,
            None,
            choices,
            Arc::new(Progress::default()),
            cats,
            add,
        )
        .await;
        let out = seen.lock().unwrap().clone();
        out
    }

    /// A torrent qBittorrent had not finished sits in its incomplete folder
    /// (`download_path`), here one inside the save path. It is held stopped
    /// and untrusted, at the save path, with a note the operator can follow:
    /// the generic "put the data there" said nothing of the folder nor of the
    /// `.!qB` ending, and a single file was taken in as living in that folder.
    #[tokio::test]
    async fn a_torrent_in_the_incomplete_folder_is_held_with_a_note_that_can_be_followed() {
        let dir = std::env::temp_dir().join(format!("imp-incomplete-{}", std::process::id()));
        let save = dir.join("dl");
        let incomplete = save.join(".incomplete");
        std::fs::create_dir_all(incomplete.join("Pack")).unwrap();
        std::fs::write(incomplete.join("Pack/a.!qB"), b"x").unwrap();
        std::fs::write(incomplete.join("Movie.mkv"), b"x").unwrap();
        let in_progress = |name: &str, files: &[&str]| {
            let mut c = file_cand(name, torrent_file(&dir, name, files));
            c.save_path = save.to_string_lossy().into_owned();
            c.content = incomplete.join(name).to_string_lossy().into_owned();
            c.incomplete_dir = incomplete.to_string_lossy().into_owned();
            c
        };
        let pack = in_progress("Pack", &["a", "b"]);
        let movie = in_progress("Movie.mkv", &[]);
        let start = Choices {
            path_map: BTreeMap::new(),
            start_stopped: false,
        };
        let got = added_with_notes(vec![pack.clone(), movie], start).await;
        assert_eq!(got.len(), 2);
        for ((plan, note), name) in got.iter().zip(["Pack", "Movie.mkv"]) {
            assert!(plan.paused && !plan.seed_mode, "{plan:?}");
            assert_eq!(plan.save_path, save.to_string_lossy(), "not its home");
            let note = note.as_deref().expect("a note");
            assert!(note.contains("incomplete folder"), "{note}");
            assert!(note.contains(".!qB"), "{note}");
            assert!(note.contains(&*save.join(name).to_string_lossy()), "{note}");
        }
        let p = preview(&[pack], &Choices::default(), |path| path.exists());
        assert_eq!(
            (p.data_incomplete, p.data_elsewhere, p.data_found),
            (1, 0, 0)
        );
        std::fs::remove_dir_all(dir).ok();
    }

    /// A single file qBittorrent is still writing exists only as `file.!qB`:
    /// its content path names a file that is not there. It was added with no
    /// note and downloaded again next to the partial copy.
    #[tokio::test]
    async fn a_single_file_present_only_as_a_part_file_is_held_with_a_note() {
        let dir = std::env::temp_dir().join(format!("imp-partfile-{}", std::process::id()));
        let save = dir.join("dl");
        let incomplete = dir.join("incomplete");
        std::fs::create_dir_all(&save).unwrap();
        std::fs::create_dir_all(&incomplete).unwrap();
        std::fs::write(incomplete.join("Show.mkv.!qB"), b"x").unwrap();
        let mut c = file_cand("Show.mkv", torrent_file(&dir, "Show.mkv", &[]));
        c.complete = false;
        c.save_path = save.to_string_lossy().into_owned();
        c.content = incomplete.join("Show.mkv").to_string_lossy().into_owned();
        c.incomplete_dir = incomplete.to_string_lossy().into_owned();
        let start = Choices {
            path_map: BTreeMap::new(),
            start_stopped: false,
        };
        let got = added_with_notes(vec![c.clone()], start).await;
        let (plan, note) = &got[0];
        assert!(plan.paused && !plan.seed_mode, "{plan:?}");
        let note = note.as_deref().expect("a note");
        assert!(note.contains(&c.content), "{note}");
        assert!(note.contains("download it again"), "{note}");
        let p = preview(&[c], &Choices::default(), |path| path.exists());
        assert_eq!(
            (p.data_incomplete, p.data_elsewhere, p.data_found),
            (1, 0, 0)
        );
        std::fs::remove_dir_all(dir).ok();
    }

    /// The incomplete folder is checked at the mapped path too: qBittorrent in
    /// Docker keeps it at `/downloads/incomplete`, Hydranos sees `/data/...`.
    /// Unmapped, the preview finds nothing there; mapped, it counts the torrent
    /// as not finished, as the import will hold it (#92, #150).
    #[test]
    fn the_preview_maps_the_incomplete_folder_and_the_isolation_check() {
        let mut inc = file_cand("x", PathBuf::new());
        inc.save_path = "/downloads/films".into();
        inc.complete = false;
        inc.content = "/downloads/incomplete/x".into();
        inc.incomplete_dir = "/downloads/incomplete".into();
        let at_data = |path: &Path| path.starts_with("/data/incomplete");
        let unmapped = preview(&[inc.clone()], &Choices::default(), at_data);
        assert_eq!(
            (
                unmapped.data_incomplete,
                unmapped.data_elsewhere,
                unmapped.data_found
            ),
            (0, 0, 0)
        );
        let body = r#"{"path_map":{"/downloads":"/data"}}"#;
        let choices: Choices = serde_json::from_str(body).unwrap();
        let p = preview(&[inc], &choices, at_data);
        assert_eq!(
            (p.data_incomplete, p.data_elsewhere, p.data_found),
            (1, 0, 0)
        );

        // Two source folders mapped onto one are the same path to Hydranos.
        let mut a = file_cand("x", PathBuf::new());
        a.save_path = "/a".into();
        a.content = "/a/x".into();
        a.size = 10;
        let mut b = file_cand("x", PathBuf::new());
        b.save_path = "/b".into();
        b.content = "/b/x".into();
        b.size = 20;
        assert_eq!(
            preview(&[a.clone(), b.clone()], &Choices::default(), |_| false).likely_isolated,
            0
        );
        let body = r#"{"path_map":{"/a":"/data","/b":"/data"}}"#;
        let choices: Choices = serde_json::from_str(body).unwrap();
        assert_eq!(preview(&[a, b], &choices, |_| false).likely_isolated, 1);
    }

    /// The torrent says why it came in stopped, and where its data is.
    #[tokio::test]
    async fn a_torrent_held_stopped_carries_a_note_naming_its_data() {
        let dir = std::env::temp_dir().join(format!("imp-note-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("dl")).unwrap();
        std::fs::write(dir.join("dl/renamed.mkv"), b"xx").unwrap();
        let mut c = file_cand("Show.mkv", torrent_file(&dir, "Show.mkv", &[]));
        c.save_path = dir.join("dl").to_string_lossy().into_owned();
        c.content = dir.join("dl/renamed.mkv").to_string_lossy().into_owned();
        let notes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = notes.clone();
        let add: AddFn = Arc::new(move |r| {
            seen.lock().unwrap().push(r.note.clone());
            Ok(Added::Resumed)
        });
        let progress = Arc::new(Progress::default());
        let cats: CategoryFn = Arc::new(|_| {});
        let start = Choices {
            path_map: BTreeMap::new(),
            start_stopped: false,
        };
        run_job(vec![c.clone()], None, start, progress.clone(), cats, add).await;
        let note = notes.lock().unwrap()[0].clone().expect("a note");
        assert!(note.contains(&c.content), "{note}");
        assert_eq!(
            progress.stopped.load(Ordering::Relaxed),
            1,
            "counted stopped"
        );
        assert_eq!(
            preview(&[c], &Choices::default(), |_| true).data_elsewhere,
            1,
            "and announced as such before the import"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    /// The summary says what is stopped, and a failed torrent is kept, whole,
    /// for the retry.
    #[tokio::test]
    async fn failures_are_listed_and_kept_for_a_retry_and_stopped_ones_counted() {
        let dir = std::env::temp_dir().join(format!("imp-retry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("good.torrent");
        std::fs::write(&good, b"x").unwrap();
        let cands = vec![
            file_cand("good", good),
            file_cand("missing", dir.join("missing.torrent")),
        ];
        let progress = Arc::new(Progress::default());
        let add: AddFn = Arc::new(|_| Ok(Added::Seeded));
        let cats: CategoryFn = Arc::new(|_| {});
        run_job(cands, None, Choices::default(), progress.clone(), cats, add).await;

        assert_eq!(progress.seeded.load(Ordering::Relaxed), 1);
        assert_eq!(
            progress.stopped.load(Ordering::Relaxed),
            1,
            "the wizard's default leaves it stopped"
        );
        assert_eq!(progress.failed.load(Ordering::Relaxed), 1);
        let failures = progress.failures.lock().unwrap().clone();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].name, "missing");
        let kit = progress.retry.lock().unwrap().clone().expect("a retry kit");
        assert_eq!(kit.cands.len(), 1);
        assert_eq!(kit.cands[0].name, "missing");
        assert!(
            kit.creds.is_none(),
            "a Transmission import has no password to keep"
        );
        let json = progress.as_json();
        assert_eq!(json["retryable"], true);
        assert_eq!(json["failures"][0]["name"], "missing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cross-seed whose files at that path have other bytes (#99) is
    /// placed in a folder of its own, its data not trusted: the job counts it
    /// as isolated and stopped, never as "complete, data found", and lists
    /// where it went.
    #[tokio::test]
    async fn an_isolated_torrent_is_reported_isolated_not_seeded() {
        let dir = std::env::temp_dir().join(format!("imp-isolated-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t = dir.join("repack.torrent");
        std::fs::write(&t, b"x").unwrap();
        let progress = Arc::new(Progress::default());
        let add: AddFn = Arc::new(|_| {
            Ok(Added::Isolated {
                save_path: "/dl/Show [abcdef12]".into(),
            })
        });
        let cats: CategoryFn = Arc::new(|_| {});
        let start = Choices {
            path_map: BTreeMap::new(),
            start_stopped: false,
        };
        run_job(
            vec![file_cand("Show", t)],
            None,
            start,
            progress.clone(),
            cats,
            add,
        )
        .await;

        assert_eq!(progress.seeded.load(Ordering::Relaxed), 0);
        assert_eq!(progress.isolated.load(Ordering::Relaxed), 1);
        assert_eq!(
            progress.stopped.load(Ordering::Relaxed),
            1,
            "kept stopped though the wizard asked to start"
        );
        let json = progress.as_json();
        assert_eq!(json["isolated"], 1);
        assert_eq!(json["isolations"][0]["name"], "Show");
        assert_eq!(json["isolations"][0]["save_path"], "/dl/Show [abcdef12]");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The preview flags the torrents a later add will isolate: the same
    /// content path as an earlier one, at another size. The same size is the
    /// usual cross-seed, and an unknown size says nothing.
    #[test]
    fn the_preview_flags_a_second_size_at_one_path() {
        let cand = |content: &str, size: u64| Candidate {
            content: content.into(),
            size,
            ..file_cand("x", PathBuf::new())
        };
        let cands = vec![
            cand("/dl/Show", 1000),
            cand("/dl/Show", 1000),
            cand("/dl/Show/", 900),
            cand("/dl/Show", 0),
            cand("/dl/Other", 900),
        ];
        assert_eq!(
            preview(&cands, &Choices::default(), |_| false).likely_isolated,
            1
        );
    }

    #[test]
    fn only_a_server_side_or_session_failure_is_retried() {
        assert_eq!(export_retry(500), Retry::Later);
        assert_eq!(export_retry(429), Retry::Later);
        assert_eq!(export_retry(403), Retry::Relogin);
        assert_eq!(export_retry(409), Retry::Never);
        assert_eq!(export_retry(404), Retry::Never);
    }

    fn qrow(hash: &str, name: &str, save_path: &str) -> QbitTorrent {
        QbitTorrent {
            hash: hash.into(),
            name: name.into(),
            save_path: save_path.into(),
            ..Default::default()
        }
    }

    /// The retry acts on qBittorrent as it is now: a torrent moved, finished
    /// and recategorised since the failed job is taken with its new row, one
    /// removed is a failure that says so, and a file candidate is kept.
    #[test]
    fn a_retry_takes_each_torrent_as_qbittorrent_has_it_now() {
        let old = vec![
            Candidate::from_qbit(&QbitTorrent {
                progress: 0.5,
                state: "pausedDL".into(),
                ..qrow("aa", "moved", "/old")
            }),
            Candidate::from_qbit(&qrow("bb", "deleted", "/old")),
            file_cand("file", PathBuf::from("/t/x.torrent")),
        ];
        let now = QbitTorrent {
            category: "films".into(),
            progress: 1.0,
            state: "uploading".into(),
            uploaded: 9,
            // qBittorrent's spelling of a hash is not ours to rely on.
            ..qrow("AA", "moved", "/new")
        };
        let (fresh, gone) = refresh(old.clone(), std::slice::from_ref(&now));
        assert_eq!(fresh, vec![Candidate::from_qbit(&now), old[2].clone()]);
        assert_eq!(fresh[0].save_path, "/new");
        assert!(fresh[0].complete && !fresh[0].stopped);
        assert_eq!(gone.len(), 1);
        assert_eq!(
            (
                gone[0].name.as_str(),
                gone[0].hash.as_str(),
                gone[0].error.as_str()
            ),
            ("deleted", "bb", GONE_FROM_QBIT)
        );
    }

    #[test]
    fn a_retry_replaces_the_mapping_only_when_it_brings_one() {
        let choices = Choices {
            path_map: [("/q".to_string(), "/data".to_string())].into(),
            start_stopped: false,
        };
        let kept = RetryChoices::default().apply(choices.clone());
        assert_eq!(kept.path_map, choices.path_map);
        assert!(!kept.start_stopped);
        let body: RetryChoices =
            serde_json::from_str(r#"{"path_map":{"/q/films":"/mnt/films"}}"#).unwrap();
        let new = body.apply(choices);
        assert_eq!(
            new.path_map,
            [("/q/films".to_string(), "/mnt/films".to_string())].into()
        );
        assert!(!new.start_stopped, "the rest of the choices stay");
    }

    /// The status frame offers the failed torrents' folders, each with where
    /// the failed job mapped it, for the retry to correct.
    #[test]
    fn the_retry_offers_the_failed_folders_with_their_mapping() {
        let at = |save_path: &str| Candidate {
            save_path: save_path.into(),
            ..file_cand("x", PathBuf::new())
        };
        let kit = RetryKit {
            cands: vec![at("/q/films"), at("/other")],
            creds: None,
            choices: Choices {
                path_map: [
                    ("/q".to_string(), "/data".to_string()),
                    ("/unused".to_string(), "/mnt".to_string()),
                ]
                .into(),
                start_stopped: true,
            },
        };
        // `/q/films` folds into the mapped `/q`, which keeps its target.
        assert_eq!(
            kit.paths(),
            vec![
                ("/other".to_string(), "/other".to_string()),
                ("/q".to_string(), "/data".to_string()),
                ("/unused".to_string(), "/mnt".to_string()),
            ]
        );
        let progress = Progress::default();
        assert_eq!(progress.as_json()["retry_paths"], serde_json::json!([]));
        *progress.retry.lock().unwrap() = Some(kit);
        let json = progress.as_json();
        assert_eq!(json["retryable"], true);
        assert_eq!(
            json["retry_paths"][1],
            serde_json::json!({"from": "/q", "to": "/data"})
        );
    }

    /// Torrents a retry found gone count in its totals and failures, and are
    /// not offered for another retry: asking qBittorrent again cannot bring
    /// them back.
    #[tokio::test]
    async fn torrents_gone_before_a_retry_count_but_are_not_retried_again() {
        let (_f, q) = fake().await;
        let progress = Arc::new(Progress::default());
        progress.fail_before_start(vec![Failure {
            name: "deleted".into(),
            hash: "bb".into(),
            error: GONE_FROM_QBIT.into(),
        }]);
        let add: AddFn = Arc::new(|_| Ok(Added::Seeded));
        let cats: CategoryFn = Arc::new(|_| {});
        let cands = vec![Candidate {
            source: Source::Qbit("ok0".into()),
            ..file_cand("still there", PathBuf::new())
        }];
        run_job(
            cands,
            Some(q),
            Choices::default(),
            progress.clone(),
            cats,
            add,
        )
        .await;
        let json = progress.as_json();
        assert_eq!(
            (
                &json["total"],
                &json["done"],
                &json["failed"],
                &json["seeded"]
            ),
            (
                &serde_json::json!(2),
                &serde_json::json!(2),
                &serde_json::json!(1),
                &serde_json::json!(1)
            ),
            "{json}"
        );
        assert_eq!(json["failures"][0]["error"], GONE_FROM_QBIT);
        assert_eq!(json["retryable"], false, "{json}");
    }
}

#[cfg(test)]
mod body_cap_tests {
    use super::*;

    fn response(body: Vec<u8>) -> reqwest::Response {
        reqwest::Response::from(axum::http::Response::new(body))
    }

    #[tokio::test]
    async fn a_body_past_its_cap_is_refused() {
        assert_eq!(
            body_within(response(vec![1; 100]), 100)
                .await
                .unwrap()
                .len(),
            100
        );
        assert!(matches!(
            body_within(response(vec![1; 101]), 100).await,
            Err(BodyError::TooLarge(100))
        ));
        let text = short_text(response(vec![b'a'; MAX_SHORT_BODY * 2])).await;
        assert_eq!(text.len(), MAX_SHORT_BODY);
    }

    #[test]
    fn a_compressed_body_cannot_expand_past_its_cap() {
        use std::io::Write;
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        e.write_all(&vec![0; 1 << 20]).unwrap();
        let small = e.finish().unwrap();
        assert!(small.len() < 4096);
        assert!(gunzip_within(&small, 4096).is_err());
        assert_eq!(gunzip_within(&small, 1 << 20).unwrap().len(), 1 << 20);
    }

    /// A server that answers every request with `answer`, and how many it got.
    async fn canned(answer: String) -> (std::net::SocketAddr, Arc<AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                seen.fetch_add(1, Ordering::Relaxed);
                let answer = answer.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    let _ = s.write_all(answer.as_bytes()).await;
                    let _ = s.shutdown().await;
                    // What is left of the request: closing over it would reset
                    // the connection under the answer.
                    while matches!(s.read(&mut buf).await, Ok(n) if n > 0) {}
                });
            }
        });
        (addr, hits)
    }

    fn answer(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn at(url: String) -> QbitCreds {
        QbitCreds {
            url,
            username: "u".into(),
            password: "p".into(),
            insecure: false,
        }
    }

    /// A refused login gives the status, not what the server at that address
    /// answered: it may be anything, and is not for the caller to read.
    #[tokio::test]
    async fn a_refused_login_does_not_quote_the_answer() {
        for status in [
            "500 Internal Server Error",
            "404 Not Found",
            "403 Forbidden",
            "401 Unauthorized",
        ] {
            let (addr, _) = canned(answer(status, "", "PRIVATE-PAGE")).await;
            let err = Qbit::login(&at(format!("http://{addr}")))
                .await
                .err()
                .expect("refused");
            assert!(!err.contains("PRIVATE-PAGE"), "{err}");
            assert!(err.contains("refused the login"), "{err}");
            assert!(err.contains(&status[..3]), "{err}");
        }
        // qBittorrent's own refusal is still named.
        let (addr, _) = canned(answer("200 OK", "", "Fails.")).await;
        let err = Qbit::login(&at(format!("http://{addr}"))).await.err();
        assert!(err.is_some_and(|e| e.contains("Fails.")));
    }

    /// The address is a base the API paths are added to: one with a query or a
    /// fragment would swallow them and ask for another page.
    #[tokio::test]
    async fn an_address_with_a_query_or_a_fragment_is_refused_unasked() {
        let (addr, hits) = canned(answer("200 OK", "", "Ok.")).await;
        for tail in ["/page#", "/page?", "/page?a=1", "/#/"] {
            let r = Qbit::login(&at(format!("http://{addr}{tail}"))).await;
            assert!(r.is_err(), "{tail} was accepted");
        }
        assert_eq!(hits.load(Ordering::Relaxed), 0, "nothing was asked");
    }

    /// A redirect to another host is not followed; one on the same host is.
    #[tokio::test]
    async fn a_login_is_not_redirected_to_another_host() {
        let (target, hits) = canned(answer("200 OK", "", "Ok.")).await;
        let to = |host: &str| {
            answer(
                "307 Temporary Redirect",
                &format!("Location: http://{host}:{}/x\r\n", target.port()),
                "",
            )
        };
        let (addr, _) = canned(to("localhost")).await;
        let r = Qbit::login(&at(format!("http://{addr}"))).await;
        assert_eq!(hits.load(Ordering::Relaxed), 0, "another host was asked");
        assert!(r.is_err());
        let (addr, _) = canned(to("127.0.0.1")).await;
        let r = Qbit::login(&at(format!("http://{addr}"))).await;
        assert_eq!(r.err(), None, "the same host, another port");
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }
}
