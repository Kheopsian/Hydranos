//! What every engine is doing, from counters already kept.
//!
//! One reader for `/metrics`, `/health`, `/api/engines` and the anomaly
//! report, so the four cannot disagree. Nothing here walks the catalogue:
//! the per-state counts and the swarm gauges come from the once-a-second
//! `update_rates` walk, the announce figures from the scheduler's and the
//! cache's atomics, the seed size from the last tracker pass. A scrape costs
//! the same at a hundred torrents and at a million.

use std::sync::atomic::Ordering::Relaxed;

use crate::api::AppState;
use crate::engines::{Engine, EngineHost};
use typhon_engine::torrent::{STATUS_PAUSED, STATUS_SLOTS};

/// The names of the per-state slots, in `TorrentManager::status_counts`
/// order. `error` is a torrent whose data is gone (a read hit ENOENT).
pub const STATE_NAMES: [&str; STATUS_SLOTS] = [
    "stopped",
    "checking",
    "downloading",
    "seeding",
    "error",
    "paused",
];

/// One engine, as observed now.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct EngineStats {
    pub id: String,
    pub role: String,
    pub torrents: usize,
    /// Keyed by `STATE_NAMES`, plus `seed_only`: the incomplete torrents barred
    /// from downloading, taken out of `downloading`. `paused` overlaps the
    /// others: a paused torrent is also counted under its status.
    pub states: std::collections::BTreeMap<&'static str, usize>,
    pub upload_rate: u64,
    pub download_rate: u64,
    pub peers: usize,
    pub with_peers: usize,
    pub uploading: usize,
    /// Lifetime bytes of the torrents loaded now. Falls when a torrent is
    /// removed: a gauge, not a counter.
    pub lifetime_uploaded: u64,
    pub lifetime_downloaded: u64,
    /// Bytes moved since the process started. Only grows.
    pub session_uploaded: u64,
    pub session_downloaded: u64,
    /// Sum of the seeding torrents' sizes per tracker, from the last tracker
    /// pass (every 30 s); `None` before the first one.
    pub seed_size: Option<i64>,
    pub announces_ok: u64,
    pub announces_failed: u64,
    pub announce_in_flight: u64,
    pub announce_limit: u64,
    pub announce_late: u64,
    pub announce_needed_per_s: f64,
    /// Bytes/s, 0 = no cap.
    pub upload_limit: u64,
    pub download_limit: u64,
    pub choking: bool,
    pub unchoke_slots: Option<usize>,
    pub listening: bool,
    /// Dials and announces held by `start_paused` until released.
    pub held: bool,
    /// Pieces being fetched across the engine's torrents, and the bytes of
    /// block data they hold: what downloading costs in memory, right now.
    pub pieces_in_flight: u64,
    pub piece_buffer_bytes: u64,
    /// Assembled pieces waiting for their write, and the budget the pieces in
    /// flight and these writes share (0 = none).
    pub piece_write_bytes: u64,
    pub piece_budget_bytes: u64,
}

pub fn engine_stats(host: &EngineHost) -> Vec<EngineStats> {
    let trackers = crate::benchsampler::latest_trackers();
    host.engines()
        .iter()
        .map(|e| one(e, trackers.as_deref()))
        .collect()
}

fn one(e: &Engine, trackers: Option<&[crate::benchsampler::TrackerRow]>) -> EngineStats {
    let m = &e.manager;
    let counts = m.status_counts();
    let mut states: std::collections::BTreeMap<&'static str, usize> =
        STATE_NAMES.iter().copied().zip(counts).collect();
    // A seed-only torrent that is not complete runs as `Downloading`, but
    // never asks for a piece: counted as a download it made 637 of a hoard's
    // 645, and the list's own "downloading" filter showed 8.
    let seed_only = m.seed_only_incomplete();
    if let Some(n) = states.get_mut("downloading") {
        *n = n.saturating_sub(seed_only);
    }
    states.insert("seed_only", seed_only);
    let (lu, ld) = m.totals();
    let (su, sd) = m.moved();
    let (ok, failed) = e.announce_cache.outcomes();
    let a = &e.admission;
    let rates = m.rates();
    let policy = m.policy();
    EngineStats {
        id: e.id.clone(),
        role: e.role.clone(),
        torrents: m.len(),
        states,
        upload_rate: m.upload_rate.get(),
        download_rate: m.download_rate.get(),
        peers: m.cached_active_peers.load(Relaxed),
        with_peers: m.cached_torrents_with_peers.load(Relaxed),
        uploading: m.cached_torrents_uploading.load(Relaxed),
        lifetime_uploaded: lu,
        lifetime_downloaded: ld,
        session_uploaded: su,
        session_downloaded: sd,
        seed_size: trackers.map(|rows| {
            rows.iter()
                .filter(|r| r.engine == e.id)
                .map(|r| r.seed_size)
                .sum()
        }),
        announces_ok: ok,
        announces_failed: failed,
        announce_in_flight: a.in_flight.load(Relaxed),
        announce_limit: a.concurrency.load(Relaxed),
        announce_late: a.late.load(Relaxed),
        announce_needed_per_s: a.needed_milli.load(Relaxed) as f64 / 1000.0,
        upload_limit: rates.engine.up.rate(),
        download_limit: rates.engine.down.rate(),
        choking: policy.choking(),
        unchoke_slots: policy.unchoke_slots(),
        listening: e.listening.load(Relaxed),
        held: m.limiter().dials_paused(),
        pieces_in_flight: m.piece_mem().pieces(),
        piece_buffer_bytes: m.piece_mem().bytes(),
        piece_write_bytes: m.piece_mem().writing(),
        piece_budget_bytes: m.piece_mem().budget(),
    }
}

/// How the store answers right now.
#[derive(Debug, Clone, PartialEq)]
pub enum StoreState {
    Ok,
    /// Someone holds the read connection; not a failure, and not waited for.
    Busy,
    /// Held by one request for this many seconds: everything behind it waits.
    Unavailable(u64),
    Error(String),
}

pub fn store_state(state: &AppState) -> StoreState {
    use crate::store::Probe;
    // Reads what is known, never the file: the holders of the connections and
    // the last ping, made apart from this request (`refresh_store`, and the
    // `store-heal` thread that also reopens what stopped answering).
    match state.store.probe() {
        Probe::Ok => StoreState::Ok,
        Probe::Busy => StoreState::Busy,
        Probe::Blocked(d) => StoreState::Unavailable(d.as_secs()),
        Probe::Error(e) => StoreState::Error(e),
    }
}

/// Bring the store's last ping up to date before `/health` reads it: a stale
/// one is asked again on a thread of its own, and waited for a second at most.
pub async fn refresh_store(state: &AppState) {
    state.store.refreshed().await;
}

/// `/health` once the router is served: 200 `healthy` or `degraded`, 503
/// `unhealthy`.
///
/// 503 is kept for a daemon that cannot do its job at all -- the store does
/// not answer, or no engine is on the network. One engine without a
/// listener among several is `degraded`: the others still seed, and a
/// restart would cost them their swarms for nothing it can fix.
pub fn health(state: &AppState) -> (bool, serde_json::Value) {
    let mut problems: Vec<serde_json::Value> = Vec::new();
    let mut fatal = false;
    let store = store_state(state);
    let mut blocked_secs = None;
    let store_word = match &store {
        StoreState::Ok => "ok".to_string(),
        StoreState::Busy => "busy".to_string(),
        StoreState::Unavailable(secs) => {
            fatal = true;
            blocked_secs = Some(*secs);
            problems.push(serde_json::json!({
                "check": "store", "severity": "fail",
                "detail": format!("the store has been held by one request for {secs} s: everything that needs it waits"),
            }));
            "unavailable".to_string()
        }
        StoreState::Error(e) => {
            fatal = true;
            problems.push(serde_json::json!({"check": "store", "severity": "fail", "detail": e}));
            "error".to_string()
        }
    };
    // Only an engine `connect` put on the network is expected to listen: one
    // left offline (`HYDRANOS_ENGINE_NET=0`, a test host) has no listener by
    // design, and calling that a fault would make the probe lie the other way.
    let online = |e: &Engine| {
        e.engine_config
            .get()
            .is_some_and(|c| c.i2p_session.as_ref().is_none_or(|sam| !sam.stopped()))
    };
    // ... and one that chose not to listen (`listen_when_proxied = false`)
    // is not expected to.
    let expects_listener = |e: &Engine| e.engine_config.get().is_some_and(|c| c.listens());
    let engines: Vec<serde_json::Value> = state
        .engines
        .engines()
        .iter()
        .map(|e| {
            if e.engine_config.get().and_then(|c| c.i2p_session.as_ref()).is_some_and(|sam| sam.stopped()) {
                problems.push(serde_json::json!({"check":"engine", "engine":e.id, "severity":"warn", "detail":"I2P SAM session disconnected; restart after router recovery"}));
            }
            let listening = e.listening.load(Relaxed);
            let held = e.manager.limiter().dials_paused();
            if expects_listener(e) && !listening {
                problems.push(serde_json::json!({
                    "check": "engine", "engine": e.id, "severity": "warn",
                    "detail": format!("engine {} is not listening for peers (port {} not bound, or its tunnel is down)", e.id, e.listen_port),
                }));
            }
            // Kept off the network by the kill switch: the others still
            // seed, and a restart changes nothing until the config does, so
            // `degraded` and never `unhealthy` -- not even when it is every
            // engine (none of them counts as "online" below).
            let blocked = e.blocked.get();
            if let Some(why) = blocked {
                problems.push(serde_json::json!({
                    "check": "engine", "engine": e.id, "severity": "warn",
                    "detail": format!("engine {} is blocked by the kill switch: {why}", e.id),
                }));
            }
            if held {
                problems.push(serde_json::json!({
                    "check": "engine", "engine": e.id, "severity": "warn",
                    "detail": format!("engine {} is held by start_paused: no announce, no dial until released", e.id),
                }));
            }
            serde_json::json!({
                "id": e.id, "torrents": e.manager.len(), "online": online(e),
                "listening": listening, "held": held, "blocked": blocked,
            })
        })
        .collect();
    let on: Vec<&Engine> = state
        .engines
        .engines()
        .iter()
        .filter(|e| expects_listener(e))
        .collect();
    if !on.is_empty() && on.iter().all(|e| !e.listening.load(Relaxed)) {
        fatal = true;
        problems.push(serde_json::json!({
            "check": "engines", "severity": "fail",
            "detail": "no engine is listening for peers",
        }));
    }
    // A whole volume in fault is the one disk condition that is fatal. Read
    // from the last 30 s pass: the route walks nothing.
    for (volume, detail) in state.engines.volume_faults() {
        fatal = true;
        problems.push(serde_json::json!({
            "check": "volume", "severity": "fail", "volume": volume, "detail": detail,
        }));
    }
    let status = if fatal {
        "unhealthy"
    } else if problems.is_empty() {
        "healthy"
    } else {
        "degraded"
    };
    let mut checks = serde_json::json!({"store": store_word, "engines": engines});
    if let Some(secs) = blocked_secs {
        checks["store_blocked_secs"] = secs.into();
    }
    (
        !fatal,
        serde_json::json!({
            "status": status,
            "version": crate::api::HYDRANOS_VERSION,
            "uptime": crate::startup::uptime_secs() as f64,
            "checks": checks,
            "problems": problems,
        }),
    )
}

/// A single torrent is an accident, not a volume.
const VOLUME_FAULT_MIN_TORRENTS: usize = 2;

/// Volumes (as `volumes` names them: device of the save path, shown by mount
/// point) whose every active torrent -- at least two, across all engines -- is
/// in error. Returns `(mount point, reason)`.
///
/// `TorrentStatus::Error` is only ever set by `mark_error`, `mark_write_error`
/// and `mark_data_lost`, which are all disk causes (data missing, save path
/// gone, unreadable, write refused, sync failed): trackers and metadata never
/// set it. No age limit: a volume that stays unmounted keeps its torrents in
/// error, and it stays in fault until a recheck or a write clears them.
///
/// Conservative on purpose: `/health` is what an orchestrator restarts a
/// container on. One torrent erroring, or a volume with a torrent still
/// checking, seeding or downloading, never counts. Not called by the route
/// (see `refresh_volume_faults`): it walks every torrent in place, comparing
/// save paths under their read lock and cloning one only the first time it is
/// seen; the disk is only touched afterwards, once per distinct path and
/// outside every lock.
pub fn volume_faults(engines: &EngineHost) -> Vec<(String, String)> {
    use typhon_engine::torrent::meta::TorrentStatus;
    // save path -> (active, in error)
    let mut by_path: std::collections::HashMap<std::path::PathBuf, (usize, usize)> =
        Default::default();
    for e in engines.engines() {
        e.manager.for_each(|t| {
            let status = t.status.load(Relaxed);
            if status == TorrentStatus::Stopped as u8 || t.is_paused.load(Relaxed) {
                return;
            }
            let bad = (status == TorrentStatus::Error as u8) as usize;
            let path = t.save_path.read();
            if let Some(c) = by_path.get_mut(path.as_path()) {
                c.0 += 1;
                c.1 += bad;
            } else {
                by_path.insert(path.clone(), (1, bad));
            }
        });
    }
    // dev -> (sample path, active, in error)
    let mut by_dev: std::collections::HashMap<u64, (std::path::PathBuf, usize, usize)> =
        Default::default();
    for (path, (active, errored)) in by_path {
        let Some(dev) = crate::volumes::device_of_nearest(&path) else {
            continue;
        };
        let entry = by_dev.entry(dev).or_insert((path, 0, 0));
        entry.1 += active;
        entry.2 += errored;
    }
    let mut out: Vec<(String, String)> = by_dev
        .into_values()
        .filter(|(_, active, errored)| *active >= VOLUME_FAULT_MIN_TORRENTS && errored == active)
        .map(|(path, active, errored)| {
            let mount = crate::volumes::mount_point_of(&path).display().to_string();
            let detail = format!(
                "volume {mount} is failing: {errored} of {active} active torrents on it are in disk error"
            );
            (mount, detail)
        })
        .collect();
    out.sort();
    out
}

/// Recompute the volumes in fault and publish them for `/health`, which reads
/// the last result and never walks the catalogue (a million torrents is
/// hundreds of ms and a Vec of Arcs per probe). Run every 30 s by
/// `workers::spawn_volume_fault_scan`: a volume turns `/health` unhealthy at
/// most that long after its last torrent fails.
pub fn refresh_volume_faults(engines: &EngineHost) {
    engines.publish_volume_faults(volume_faults(engines));
}

/// Free space below this on a volume holding torrent data is reported.
const DISK_LOW_BYTES: u64 = 5 << 30;
/// ... or below this share of the volume, whichever is larger.
const DISK_LOW_PCT: f64 = 2.0;

/// `/api/health/anomalies`, and the MCP `health` tool.
///
/// Until 4.4 only `efficiency` and the historical re-download figures were
/// real; every other counter was a constant 0 and `anomalies` was always
/// null, while the invariant scanner that should have filled them sat in
/// `health.rs`, never spawned. The torrent checks come from its last pass
/// (every 5 minutes, `generated_at` says when); the tracker, announce,
/// engine and disk figures are read live from counters already kept.
pub fn anomalies(state: &AppState) -> serde_json::Value {
    let cfg = state.cfg();
    let last = crate::health::latest();

    // Torrent invariants, from the last pass.
    let kinds = [
        crate::health::FILES_MISSING,
        crate::health::GHOST,
        crate::health::FAKE_SEED,
        crate::health::STARVED,
        crate::health::REDL,
        crate::health::DUAL_SEED,
        crate::health::PATH_COLLISION,
        crate::health::STARTUP_SKIPPED,
    ];
    let mut counts = serde_json::Map::new();
    for k in kinds {
        let n = last
            .as_ref()
            .and_then(|r| r.2.counts.get(k).copied())
            .unwrap_or(0);
        counts.insert(k.to_string(), n.into());
    }

    // Trackers failing now: distinct hosts by the Trackers tab's own rule.
    let mut failing: std::collections::BTreeMap<String, (&'static str, Vec<String>)> =
        Default::default();
    for e in state.engines.engines() {
        let vers = e.announce_cache.verifications();
        for (host, classes) in e.announce_cache.error_breakdown() {
            let names: Vec<&str> = classes.iter().map(|(c, _)| c.as_str()).collect();
            let verdict = vers.get(&host).map(|v| v.verdict()).unwrap_or("");
            let sev = crate::api::tracker_severity(
                cfg.announce_hidden.contains_key(&host),
                cfg.announce_muted.contains_key(&host),
                &names,
                verdict,
            );
            if sev != "red" && sev != "amber" {
                continue;
            }
            let entry = failing.entry(host).or_insert((sev, Vec::new()));
            if sev == "red" {
                entry.0 = "red";
            }
            entry.1.push(e.id.clone());
        }
    }
    let red = failing.values().filter(|(s, _)| *s == "red").count();
    counts.insert("trackers_failing".into(), failing.len().into());

    // Announces behind schedule, and engines holding theirs.
    let stats = engine_stats(&state.engines);
    let late: u64 = stats.iter().map(|s| s.announce_late).sum();
    let held: Vec<&str> = stats
        .iter()
        .filter(|s| s.held)
        .map(|s| s.id.as_str())
        .collect();
    counts.insert("announces_late".into(), late.into());
    counts.insert("engines_held".into(), held.len().into());

    // Free space where the data is: the active torrents' save paths from the
    // last pass, plus data_dir, one line per filesystem.
    let mut paths: Vec<std::path::PathBuf> = vec![std::path::PathBuf::from(&cfg.daemon.data_dir)];
    if let Some(r) = &last {
        paths.extend(r.2.save_paths.iter().cloned());
    }
    let mut seen_dev = std::collections::HashSet::new();
    let mut disks = Vec::new();
    let mut low = 0usize;
    for p in paths {
        let Some(dev) = crate::volumes::device_of_nearest(&p) else {
            continue;
        };
        if !seen_dev.insert(dev) {
            continue;
        }
        let Some((_used, total, free)) = crate::platform::usage(&p) else {
            continue;
        };
        let pct = if total > 0 {
            free as f64 * 100.0 / total as f64
        } else {
            0.0
        };
        let is_low = total > 0 && (free < DISK_LOW_BYTES || pct < DISK_LOW_PCT);
        low += is_low as usize;
        disks.push(serde_json::json!({
            "path": crate::volumes::mount_point_of(&p).display().to_string(),
            "free_bytes": free,
            "total_bytes": total,
            "free_pct": (pct * 10.0).round() / 10.0,
            "low": is_low,
        }));
    }
    counts.insert("disks_low".into(), low.into());

    let engines: serde_json::Map<String, serde_json::Value> = stats
        .iter()
        .map(|s| {
            (
                s.id.clone(),
                serde_json::json!({"torrents": s.torrents, "states": s.states}),
            )
        })
        .collect();
    let (generated_at, took, listed, truncated, wasted, eff, redl_n, redl_b, scanned) = match &last
    {
        Some(r) => {
            let (at, ms, rep) = (&r.0, &r.1, &r.2);
            (
                serde_json::json!(at),
                serde_json::json!(ms),
                serde_json::to_value(&rep.anomalies).unwrap_or_default(),
                rep.truncated(),
                rep.wasted_bytes,
                rep.efficiency(),
                rep.redl_historical,
                rep.redl_historical_bytes,
                serde_json::to_value(&rep.scanned).unwrap_or_default(),
            )
        }
        None => (
            serde_json::Value::Null,
            serde_json::Value::Null,
            serde_json::json!([]),
            false,
            0,
            1.0,
            0,
            0,
            serde_json::json!({}),
        ),
    };
    serde_json::json!({
        // "pending" until the first pass, two minutes after the start: an
        // empty list then means "not looked yet", which `generated_at: null`
        // also says.
        "scan": if last.is_some() { "done" } else { "pending" },
        "generated_at": generated_at,
        "scan_duration_ms": took,
        "scanned": scanned,
        "scanned_race": scanned.get("race").cloned().unwrap_or(0.into()),
        "scanned_hoard": scanned.get("hoard").cloned().unwrap_or(0.into()),
        "counts": counts,
        "anomalies": listed,
        "anomalies_truncated": truncated,
        "wasted_bytes": wasted,
        "efficiency": eff,
        "redl_historical": redl_n,
        "redl_historical_bytes": redl_b,
        "trackers": failing
            .iter()
            .map(|(h, (sev, engines))| serde_json::json!({"host": h, "severity": sev, "engines": engines}))
            .collect::<Vec<_>>(),
        "trackers_red": red,
        "announces": {"late": late, "held_engines": held},
        "disks": disks,
        "engines": engines,
    })
}

/// A Prometheus label value: backslash, quote and newline escaped.
fn label(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Prometheus text, exposition format 0.0.4.
pub struct Exposition {
    out: String,
}

impl Exposition {
    pub fn new() -> Self {
        Exposition {
            out: String::with_capacity(8 << 10),
        }
    }

    /// `# HELP` and `# TYPE` for a family, then its samples.
    pub fn family(
        &mut self,
        name: &str,
        kind: &str,
        help: &str,
        samples: &[(Vec<(&str, String)>, f64)],
    ) {
        if samples.is_empty() {
            return;
        }
        self.out
            .push_str(&format!("# HELP {name} {help}\n# TYPE {name} {kind}\n"));
        for (labels, v) in samples {
            self.out.push_str(name);
            if !labels.is_empty() {
                let l: Vec<String> = labels
                    .iter()
                    .map(|(k, v)| format!("{k}=\"{}\"", label(v)))
                    .collect();
                self.out.push('{');
                self.out.push_str(&l.join(","));
                self.out.push('}');
            }
            if v.fract() == 0.0 && v.abs() < 1e15 {
                self.out.push_str(&format!(" {}\n", *v as i64));
            } else {
                self.out.push_str(&format!(" {v}\n"));
            }
        }
    }

    pub fn finish(self) -> String {
        self.out
    }
}

/// The serve-side read cache, one for the whole daemon: what it answers from
/// memory, what it reads, and what it holds. No engine label: every engine
/// serves through the same one.
fn read_cache_families(x: &mut Exposition) {
    use std::sync::atomic::Ordering::Relaxed;
    use typhon_engine::disk::readcache as rc;
    let cache = typhon_engine::disk::ReadCache::process();
    let mut requests = Vec::new();
    for (result, n) in [
        ("hit", &rc::HIT),
        ("read", &rc::MISS),
        ("joined", &rc::JOINED),
        ("bypass", &rc::BYPASS),
    ] {
        requests.push((vec![("result", result.to_string())], n.load(Relaxed) as f64));
    }
    x.family(
        "hydra_read_cache_requests_total",
        "counter",
        "Peer requests by how the read cache answered: hit (from memory), read (its slice read from disk), joined (waited on a read already under way), bypass (across two slices, or outside the held pieces kept of its slice, read alone).",
        &requests,
    );
    x.family(
        "hydra_read_cache_stale_total",
        "counter",
        "Requests that found their slice older than a minute and read it again.",
        &[(vec![], rc::STALE.load(Relaxed) as f64)],
    );
    let mut prefetch = Vec::new();
    for (result, n) in [
        ("issued", &rc::PREFETCH_ISSUED),
        ("hit", &rc::PREFETCH_HIT),
        ("wasted", &rc::PREFETCH_WASTED),
    ] {
        prefetch.push((vec![("result", result.to_string())], n.load(Relaxed) as f64));
    }
    x.family(
        "hydra_read_cache_prefetch_total",
        "counter",
        "Slices read ahead for a peer walking a piece in order: issued (read from disk), hit (then used by a request), wasted (left the cache unused).",
        &prefetch,
    );
    x.family(
        "hydra_read_cache_bytes",
        "gauge",
        "Bytes held by the read cache now.",
        &[(vec![], cache.bytes() as f64)],
    );
    x.family(
        "hydra_read_cache_budget_bytes",
        "gauge",
        "The read cache's budget ([daemon] read_cache_mb).",
        &[(vec![], cache.budget() as f64)],
    );
}

/// The pieces checked before being sent (`[daemon] verify_on_upload`).
fn proof_families(x: &mut Exposition) {
    use typhon_engine::torrent::proof;
    let checked: Vec<_> = [
        ("good", &proof::GOOD),
        ("bad", &proof::BAD),
        ("unknown", &proof::UNKNOWN),
    ]
    .into_iter()
    .map(|(r, n)| (vec![("result", r.to_string())], n.load(Relaxed) as f64))
    .collect();
    x.family(
        "hydra_upload_checks_total",
        "counter",
        "Pieces read and hashed before their first block was sent: good, bad (not sent, no longer held), unknown (could not be judged).",
        &checked,
    );
    x.family(
        "hydra_upload_changed_files_total",
        "counter",
        "Files whose size or date changed since their pieces were checked.",
        &[(vec![], proof::CHANGED_FILES.load(Relaxed) as f64)],
    );
}

/// The whole `/metrics` page.
pub fn metrics(state: &AppState) -> String {
    let stats = engine_stats(&state.engines);
    let mut x = Exposition::new();
    x.family(
        "hydra_up",
        "gauge",
        "1 while the process answers.",
        &[(vec![], 1.0)],
    );
    x.family(
        "hydra_build_info",
        "gauge",
        "The running version, as a label.",
        &[(
            vec![("version", crate::api::HYDRANOS_VERSION.to_string())],
            1.0,
        )],
    );
    x.family(
        "hydra_uptime_seconds",
        "gauge",
        "Seconds since the process started, the catalogue load included.",
        &[(vec![], crate::startup::uptime_secs() as f64)],
    );
    read_cache_families(&mut x);
    proof_families(&mut x);

    // One family per figure, one sample per engine.
    let per = |f: &dyn Fn(&EngineStats) -> f64| -> Vec<(Vec<(&str, String)>, f64)> {
        stats
            .iter()
            .map(|s| (vec![("engine", s.id.clone())], f(s)))
            .collect()
    };
    x.family(
        "hydra_torrents",
        "gauge",
        "Torrents loaded in the engine.",
        &per(&|s| s.torrents as f64),
    );
    let mut by_state = Vec::new();
    for s in &stats {
        for (name, n) in &s.states {
            if *name == STATE_NAMES[STATUS_PAUSED] {
                continue;
            }
            by_state.push((
                vec![("engine", s.id.clone()), ("state", name.to_string())],
                *n as f64,
            ));
        }
    }
    x.family(
        "hydra_torrents_by_state",
        "gauge",
        "Torrents per state; error means the data is missing.",
        &by_state,
    );
    x.family(
        "hydra_torrents_paused",
        "gauge",
        "Torrents stopped by the operator (also counted under their state).",
        &per(&|s| s.states.get("paused").copied().unwrap_or(0) as f64),
    );
    x.family(
        "hydra_upload_rate_bytes",
        "gauge",
        "Upload rate, bytes per second.",
        &per(&|s| s.upload_rate as f64),
    );
    x.family(
        "hydra_download_rate_bytes",
        "gauge",
        "Download rate, bytes per second.",
        &per(&|s| s.download_rate as f64),
    );
    x.family(
        "hydra_session_uploaded_bytes_total",
        "counter",
        "Bytes uploaded since the process started.",
        &per(&|s| s.session_uploaded as f64),
    );
    x.family(
        "hydra_session_downloaded_bytes_total",
        "counter",
        "Bytes downloaded since the process started.",
        &per(&|s| s.session_downloaded as f64),
    );
    x.family(
        "hydra_lifetime_uploaded_bytes",
        "gauge",
        "Lifetime upload of the torrents loaded now; falls when one is removed.",
        &per(&|s| s.lifetime_uploaded as f64),
    );
    x.family(
        "hydra_lifetime_downloaded_bytes",
        "gauge",
        "Lifetime download of the torrents loaded now; falls when one is removed.",
        &per(&|s| s.lifetime_downloaded as f64),
    );
    x.family(
        "hydra_peers",
        "gauge",
        "Connected peers.",
        &per(&|s| s.peers as f64),
    );
    x.family(
        "hydra_torrents_with_peers",
        "gauge",
        "Torrents with at least one peer.",
        &per(&|s| s.with_peers as f64),
    );
    x.family(
        "hydra_torrents_uploading",
        "gauge",
        "Torrents uploading now.",
        &per(&|s| s.uploading as f64),
    );
    let with_seed: Vec<_> = stats
        .iter()
        .filter_map(|s| {
            s.seed_size
                .map(|v| (vec![("engine", s.id.clone())], v as f64))
        })
        .collect();
    x.family(
        "hydra_seed_size_bytes",
        "gauge",
        "Size of the seeding torrents, as trackers credit it (a cross-seed counts per tracker).",
        &with_seed,
    );
    let mut announces = Vec::new();
    for s in &stats {
        announces.push((
            vec![("engine", s.id.clone()), ("result", "ok".into())],
            s.announces_ok as f64,
        ));
        announces.push((
            vec![("engine", s.id.clone()), ("result", "failed".into())],
            s.announces_failed as f64,
        ));
    }
    x.family(
        "hydra_announces_total",
        "counter",
        "Announces since the process started.",
        &announces,
    );
    let mut per_tracker = Vec::new();
    let mut errors = Vec::new();
    for e in state.engines.engines() {
        for (host, ok, failed) in e.announce_cache.host_outcomes() {
            per_tracker.push((
                vec![
                    ("engine", e.id.clone()),
                    ("tracker", host.clone()),
                    ("result", "ok".into()),
                ],
                ok as f64,
            ));
            per_tracker.push((
                vec![
                    ("engine", e.id.clone()),
                    ("tracker", host),
                    ("result", "failed".into()),
                ],
                failed as f64,
            ));
        }
        let mut breakdown: Vec<_> = e.announce_cache.error_breakdown().into_iter().collect();
        breakdown.sort();
        for (host, classes) in breakdown {
            for (class, n) in classes {
                errors.push((
                    vec![
                        ("engine", e.id.clone()),
                        ("tracker", host.clone()),
                        ("class", class),
                    ],
                    n as f64,
                ));
            }
        }
    }
    x.family(
        "hydra_tracker_announces_total",
        "counter",
        "Announces per tracker since the process started.",
        &per_tracker,
    );
    x.family(
        "hydra_tracker_errors_last_hour",
        "gauge",
        "Failed announces per tracker and error class over the last 60 minutes.",
        &errors,
    );
    x.family(
        "hydra_announce_in_flight",
        "gauge",
        "Announces out now.",
        &per(&|s| s.announce_in_flight as f64),
    );
    x.family(
        "hydra_announce_slots",
        "gauge",
        "Announces allowed out at once (the scheduler's concurrency).",
        &per(&|s| s.announce_limit as f64),
    );
    x.family(
        "hydra_announce_late",
        "gauge",
        "Torrents whose announce deadline passed more than 5 s ago.",
        &per(&|s| s.announce_late as f64),
    );
    x.family(
        "hydra_announce_needed_per_second",
        "gauge",
        "Announces per second the catalogue's intervals require.",
        &per(&|s| s.announce_needed_per_s),
    );
    let mut limits = Vec::new();
    for s in &stats {
        limits.push((
            vec![("engine", s.id.clone()), ("direction", "up".into())],
            s.upload_limit as f64,
        ));
        limits.push((
            vec![("engine", s.id.clone()), ("direction", "down".into())],
            s.download_limit as f64,
        ));
    }
    let client = state.engines.client_rates();
    limits.push((
        vec![("engine", "client".into()), ("direction", "up".into())],
        client.up.rate() as f64,
    ));
    limits.push((
        vec![("engine", "client".into()), ("direction", "down".into())],
        client.down.rate() as f64,
    ));
    x.family(
        "hydra_rate_limit_bytes",
        "gauge",
        "Active speed cap in bytes per second, 0 = none; engine=\"client\" is the cap above every engine.",
        &limits,
    );
    x.family(
        "hydra_choking",
        "gauge",
        "1 when the choker is on (choking = true).",
        &per(&|s| s.choking as u8 as f64),
    );
    let slots: Vec<_> = stats
        .iter()
        .filter_map(|s| {
            s.unchoke_slots
                .map(|n| (vec![("engine", s.id.clone())], n as f64))
        })
        .collect();
    x.family(
        "hydra_unchoke_slots",
        "gauge",
        "Upload slots per torrent while the choker is on.",
        &slots,
    );
    x.family(
        "hydra_listening",
        "gauge",
        "1 when the engine's peer listener is bound.",
        &per(&|s| s.listening as u8 as f64),
    );
    x.family(
        "hydra_held",
        "gauge",
        "1 while start_paused holds the engine's dials and announces.",
        &per(&|s| s.held as u8 as f64),
    );
    x.family(
        "hydra_pieces_in_flight",
        "gauge",
        "Pieces being fetched (reserved by a peer or a webseed, not yet verified).",
        &per(&|s| s.pieces_in_flight as f64),
    );
    x.family(
        "hydra_piece_buffer_bytes",
        "gauge",
        "Bytes of received blocks held by the pieces in flight.",
        &per(&|s| s.piece_buffer_bytes as f64),
    );
    x.family(
        "hydra_piece_write_bytes",
        "gauge",
        "Bytes of complete pieces handed to the disk and not yet written.",
        &per(&|s| s.piece_write_bytes as f64),
    );
    x.family(
        "hydra_piece_budget_bytes",
        "gauge",
        "Download memory budget: no new piece is started while the pieces in flight (at full size) and the writes in progress reach it. 0 = none.",
        &per(&|s| s.piece_budget_bytes as f64),
    );
    if let Some((allocated, resident)) = crate::allocdiag::memory() {
        x.family(
            "hydra_memory_allocated_bytes",
            "gauge",
            "Bytes the process holds, as jemalloc counts them.",
            &[(vec![], allocated as f64)],
        );
        x.family(
            "hydra_memory_resident_bytes",
            "gauge",
            "Resident bytes jemalloc maps; much above allocated means pages SIGUSR2 can return.",
            &[(vec![], resident as f64)],
        );
    }
    x.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::testing::{state_from, TestState};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    const KEY: &str = "obs-test-key";

    fn torrent_bytes(name: &str) -> Vec<u8> {
        let mut info = Vec::new();
        info.extend_from_slice(format!("d6:lengthi16384e4:name{}:{name}", name.len()).as_bytes());
        info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
        let mut piece = [0xCDu8; 20];
        piece[0] = name.as_bytes()[0];
        piece[1] = name.len() as u8;
        info.extend_from_slice(&piece);
        info.push(b'e');
        let announce = "https://tracker.example/announce";
        let mut out = Vec::new();
        out.extend_from_slice(format!("d8:announce{}:{announce}4:info", announce.len()).as_bytes());
        out.extend_from_slice(&info);
        out.push(b'e');
        out
    }

    /// race, hoard and an `[[engine]]` block, one torrent in each.
    fn three_engines(tag: &str) -> (TestState, Vec<String>) {
        let s = state_from(
            tag,
            &format!(
                "[daemon]\napi_key = \"{KEY}\"\n\n[[engine]]\nname = \"vpn7\"\nrole = \"race\"\n[engine.session]\nlisten_port = 26991\n"
            ),
        );
        let mut hashes = Vec::new();
        // skip_checking stats the files it vouches for: they have to be there.
        let data = s.dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let save = data.to_string_lossy().into_owned();
        for (engine, name) in [("race", "alpha"), ("hoard", "bravo"), ("vpn7", "charlie")] {
            std::fs::write(data.join(name), vec![0u8; 16384]).unwrap();
            let (h, _) = crate::api::add_torrent_bytes(
                &s.state,
                &torrent_bytes(name),
                "",
                &save,
                "",
                false,
                true,
                engine,
            )
            .unwrap_or_else(|e| panic!("add to {engine}: {e}"));
            hashes.push(h);
        }
        // The per-state counts come from the once-a-second walk.
        for e in s.state.engines.engines() {
            e.manager.update_rates();
        }
        (s, hashes)
    }

    async fn get(s: &TestState, path: &str) -> (StatusCode, String) {
        let resp = crate::api::router(s.state.clone())
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("X-Api-Key", KEY)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn get_with(s: &TestState, path: &str, key: Option<&str>) -> (StatusCode, String) {
        let mut req = Request::builder().uri(path);
        if let Some(k) = key {
            req = req.header("X-Api-Key", k);
        }
        let resp = crate::api::router(s.state.clone())
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    fn with_daemon_options(tag: &str, options: &str) -> TestState {
        state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n{options}\n"))
    }

    /// `health_detail_requires_key`: without a key `/health` is the status
    /// word and the version (what a probe and the installer read); the
    /// engines, the store and the problems need the key, by default;
    /// `health_detail_requires_key = false` leaves everything public.
    #[tokio::test]
    async fn health_detail_can_require_a_key() {
        let open = with_daemon_options("obs-health-open", "health_detail_requires_key = false");
        let (st, body) = get_with(&open, "/health", None).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(v["checks"].is_object(), "false leaves it public: {v}");

        // The default is the same as `true`.
        let s = with_daemon_options("obs-health-gated", "");
        let (st, body) = get_with(&s, "/health", None).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["status"], "healthy");
        assert!(
            v["version"].is_string(),
            "the installer reads the version here: {v}"
        );
        assert!(
            v.get("checks").is_none() && v.get("problems").is_none() && v.get("uptime").is_none(),
            "{v}"
        );

        let (st, body) = get_with(&s, "/health", Some(KEY)).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(
            v["checks"]["engines"].is_array(),
            "the key brings the detail back: {v}"
        );
    }

    /// `metrics_require_key`: `/metrics` answers 401 without a key, by
    /// default. `false` makes it public.
    #[tokio::test]
    async fn metrics_can_require_a_key() {
        let open = with_daemon_options("obs-metrics-open", "metrics_require_key = false");
        let (st, _) = get_with(&open, "/metrics", None).await;
        assert_eq!(st, StatusCode::OK, "false leaves it public");

        let s = with_daemon_options("obs-metrics-gated", "");
        let (st, body) = get_with(&s, "/metrics", None).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{body}");
        assert!(!body.contains("hydra_up"), "{body}");
        let (st, _) = get_with(&s, &format!("/metrics?apikey={KEY}"), None).await;
        assert_eq!(
            st,
            StatusCode::UNAUTHORIZED,
            "the key in the address is refused by default"
        );
        let q = with_daemon_options("obs-metrics-query", "api_key_in_query = true");
        let (st, body) = get_with(&q, &format!("/metrics?apikey={KEY}"), None).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let (st, body) = get_with(&s, "/metrics", Some(KEY)).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert!(body.contains("hydra_up"), "{body}");
    }

    /// #88: one series per engine, the extra one included, with HELP and
    /// TYPE, from counters -- not the three lines 4.3 printed.
    #[tokio::test]
    async fn metrics_have_per_engine_series_for_every_engine() {
        let (s, _) = three_engines("obs-metrics");
        s.state
            .engines
            .get("vpn7")
            .unwrap()
            .announce_cache
            .count_ok("tracker.example");
        let (st, text) = get(&s, "/metrics").await;
        assert_eq!(st, StatusCode::OK);
        for line in [
            "# TYPE hydra_torrents gauge",
            "hydra_torrents{engine=\"vpn7\"} 1",
            "hydra_torrents_by_state{engine=\"vpn7\",state=\"seeding\"} 1",
            "# TYPE hydra_announces_total counter",
            "hydra_announces_total{engine=\"vpn7\",result=\"ok\"} 1",
            "hydra_tracker_announces_total{engine=\"vpn7\",tracker=\"tracker.example\",result=\"ok\"} 1",
            "hydra_upload_rate_bytes{engine=\"hoard\"} 0",
            "hydra_rate_limit_bytes{engine=\"client\",direction=\"up\"} 0",
            "hydra_announce_slots{engine=\"race\"}",
            "hydra_session_uploaded_bytes_total{engine=\"race\"} 0",
            "hydra_build_info{version=",
            // The read cache is the daemon's, not an engine's: no label.
            "# TYPE hydra_read_cache_requests_total counter",
            "hydra_read_cache_requests_total{result=\"hit\"} ",
            "hydra_read_cache_requests_total{result=\"joined\"} ",
            "hydra_read_cache_prefetch_total{result=\"issued\"} ",
            "hydra_read_cache_prefetch_total{result=\"wasted\"} ",
            "hydra_read_cache_bytes ",
            "hydra_read_cache_budget_bytes ",
        ] {
            assert!(text.contains(line), "missing {line:?} in:\n{text}");
        }
        #[cfg(unix)]
        assert!(
            text.contains("hydra_memory_resident_bytes "),
            "jemalloc figures on Unix"
        );
    }

    /// The pieces in flight are read from the engine's counters, which the
    /// pickers keep: a block received shows at once, and goes with its piece.
    #[tokio::test]
    async fn metrics_show_the_pieces_in_flight_and_what_they_hold() {
        use typhon_engine::torrent::piece_picker::PiecePicker;
        let (s, _) = three_engines("obs-pieces");
        let (_, text) = get(&s, "/metrics").await;
        assert!(
            text.contains("# TYPE hydra_pieces_in_flight gauge"),
            "{text}"
        );
        assert!(
            text.contains("hydra_piece_buffer_bytes{engine=\"hoard\"} 0"),
            "{text}"
        );

        let mem = s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .piece_mem()
            .clone();
        let mut p = PiecePicker::new(4);
        p.attach_mem(mem);
        p.start_piece(2, 4 << 20, 16384, 1);
        p.receive_block(2, 0, &[7u8; 16384]);
        let (_, text) = get(&s, "/metrics").await;
        assert!(
            text.contains("hydra_pieces_in_flight{engine=\"hoard\"} 1"),
            "{text}"
        );
        assert!(
            text.contains("hydra_piece_buffer_bytes{engine=\"hoard\"} 16384"),
            "one block held, not the 4 MiB piece: {text}"
        );
        assert!(
            text.contains("hydra_pieces_in_flight{engine=\"race\"} 0"),
            "{text}"
        );
        drop(p);
        let (_, text) = get(&s, "/metrics").await;
        assert!(
            text.contains("hydra_piece_buffer_bytes{engine=\"hoard\"} 0"),
            "{text}"
        );
    }

    /// #87: /health looks. An offline test host is healthy (nothing was
    /// meant to listen); the store answering is part of it.
    #[tokio::test]
    async fn health_reports_its_checks() {
        let (s, _) = three_engines("obs-health");
        let (st, body) = get(&s, "/health").await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["status"], "healthy");
        assert_eq!(v["checks"]["store"], "ok");
        assert_eq!(v["checks"]["engines"].as_array().unwrap().len(), 3);
        assert!(
            v["version"].is_string(),
            "the page reads its version labels here"
        );
    }

    /// A file-backed store, writer and reader, in place of the in-memory one.
    fn file_store(s: &mut TestState, tag: &str) -> std::path::PathBuf {
        let dir = s.dir.join(tag);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hydra.db");
        let writer = crate::store::Store::open(&path, false).unwrap();
        let reader = crate::store::Store::open(&path, true).unwrap();
        s.state.store =
            std::sync::Arc::new(crate::store::StoreLock::with_reader(writer, Some(reader)));
        path
    }

    /// After a network mount reconnects, the connections opened before it
    /// answer every query with an error although the file is fine. The store
    /// closes and reopens them by itself, and `/health` says so.
    #[tokio::test]
    async fn the_store_reopens_its_connections_when_they_break() {
        let mut s = state_from(
            "obs-store-heal",
            &format!("[daemon]\napi_key = \"{KEY}\"\n"),
        );
        file_store(&mut s, "heal");
        s.state
            .store
            .lock()
            .unwrap()
            .put_meta("k", "before")
            .unwrap();
        let (st, body) = get(&s, "/health").await;
        assert_eq!(st, StatusCode::OK, "{body}");

        s.state.store.break_connections_for_tests();

        // `/health` no longer pings: it reads the last ping, up to 2 s old,
        // and the break is only found by the next one. Let the one just made
        // go stale, so the loop below reads a ping made after the break.
        tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
        let mut last = (StatusCode::OK, String::new());
        for _ in 0..40 {
            last = get(&s, "/health").await;
            if last.0 == StatusCode::OK {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        assert_eq!(
            last.0,
            StatusCode::OK,
            "the store stayed broken: {}",
            last.1
        );
        let v: serde_json::Value = serde_json::from_str(&last.1).unwrap();
        assert_eq!(v["checks"]["store"], "ok", "{v:#}");
        let doc = s.state.store.lock().unwrap().meta_doc("k");
        assert_eq!(doc.as_deref(), Some("before"), "the writer reads again");
        s.state
            .store
            .lock()
            .unwrap()
            .put_meta("k", "after")
            .unwrap();
        assert_eq!(
            s.state.store.read().unwrap().meta_doc("k").as_deref(),
            Some("after"),
            "the reader sees it"
        );
    }

    /// A request that holds the store for seconds (a query stuck on a hung
    /// network mount) must not take `/health` with it: it answers at once,
    /// first "busy" and, once the hold has lasted too long, 503 with
    /// `store: unavailable` and how long the store has been held.
    #[tokio::test]
    async fn health_does_not_wait_for_a_store_held_for_seconds() {
        let s = state_from(
            "obs-store-held",
            &format!("[daemon]\napi_key = \"{KEY}\"\n"),
        );
        let store = s.state.store.clone();
        let holder = std::thread::spawn(move || {
            let guard = store.lock().unwrap();
            std::thread::sleep(std::time::Duration::from_secs(8));
            drop(guard);
        });
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let t = std::time::Instant::now();
        let (st, body) = get(&s, "/health").await;
        assert!(
            t.elapsed() < std::time::Duration::from_secs(2),
            "/health waited for the store"
        );
        assert_eq!(
            st,
            StatusCode::OK,
            "held for half a second is busy, not broken: {body}"
        );

        tokio::time::sleep(std::time::Duration::from_millis(5500)).await;
        let t = std::time::Instant::now();
        let (st, body) = get(&s, "/health").await;
        assert!(
            t.elapsed() < std::time::Duration::from_secs(2),
            "/health waited for the store"
        );
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["checks"]["store"], "unavailable", "{v:#}");
        assert!(
            v["checks"]["store_blocked_secs"].as_u64().unwrap_or(0) >= 5,
            "{v:#}"
        );
        assert!(
            v["problems"][0]["detail"]
                .as_str()
                .unwrap_or("")
                .contains("held"),
            "{v:#}"
        );

        holder.join().unwrap();
        let (st, body) = get(&s, "/health").await;
        assert_eq!(st, StatusCode::OK, "released, healthy again: {body}");
    }

    /// Requests that wait for a store held by a query stuck on a frozen mount
    /// must not take every runtime worker with them: they did, and nothing
    /// else ran -- not `/health`, not a request that never touches the store.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn requests_waiting_for_a_held_store_leave_the_runtime_free() {
        let s = state_from(
            "obs-store-runtime",
            &format!("[daemon]\napi_key = \"{KEY}\"\n"),
        );
        let store = s.state.store.clone();
        let holder = std::thread::spawn(move || {
            let guard = store.lock().unwrap();
            std::thread::sleep(std::time::Duration::from_secs(6));
            drop(guard);
        });
        // std sleeps: a tokio one would itself wait for a free worker.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let waiters: Vec<_> = (0..4)
            .map(|_| {
                let st = s.state.store.clone();
                tokio::spawn(async move {
                    let _g = st.lock().unwrap();
                })
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(300));
        // Wall clock, not `tokio::time::timeout`: the runtime's timer is
        // driven by the very workers that are stuck.
        let t = std::time::Instant::now();
        let other = tokio::spawn(async { 42 }).await;
        assert_eq!(other.unwrap(), 42);
        assert!(
            t.elapsed() < std::time::Duration::from_secs(2),
            "a task that never touches the store waited {:?} behind the ones that do",
            t.elapsed()
        );
        holder.join().unwrap();
        for w in waiters {
            w.await.unwrap();
        }
    }

    /// The store's own ping is what hangs on a frozen mount, not only a
    /// request: the watcher's reopening check or `/health`'s probe holding the
    /// only connection must show as a hold like any other, or `/health` says
    /// "busy" for ever and the log says nothing.
    #[tokio::test]
    async fn a_ping_stuck_on_the_store_is_seen_as_a_hold() {
        let s = state_from(
            "obs-store-ping-stuck",
            &format!("[daemon]\napi_key = \"{KEY}\"\n"),
        );
        let store = s.state.store.clone();
        let stuck = std::thread::spawn(move || {
            crate::store::PING_STALL_MS.with(|c| c.set(8000));
            store.heal_now();
        });
        tokio::time::sleep(std::time::Duration::from_millis(6000)).await;
        let t = std::time::Instant::now();
        let (st, body) = get(&s, "/health").await;
        assert!(
            t.elapsed() < std::time::Duration::from_secs(2),
            "/health waited for the store"
        );
        assert_eq!(
            st,
            StatusCode::SERVICE_UNAVAILABLE,
            "a ping held for 6 s is the store held: {body}"
        );
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["checks"]["store"], "unavailable", "{v:#}");
        assert_eq!(
            s.state.store.watch_holds(std::time::Duration::from_secs(5)),
            1,
            "the watchdog reports the ping that is stuck"
        );
        stuck.join().unwrap();
        let (st, body) = get(&s, "/health").await;
        assert_eq!(st, StatusCode::OK, "released, healthy again: {body}");
    }

    async fn get_owned(state: AppState, path: &str) -> (StatusCode, String) {
        let resp = crate::api::router(state)
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("X-Api-Key", KEY)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// On a frozen mount nobody holds the connection when `/health` comes: it
    /// is `/health`'s own ping that would hang, on the request's thread. It
    /// must never touch the file: it answers at once from what it knows, and
    /// the ping that hangs elsewhere shows as a hold, so 503 `unavailable`
    /// once it has lasted 5 s.
    #[tokio::test]
    async fn health_does_not_ping_the_store_on_its_own_path() {
        let s = state_from(
            "obs-store-health-ping",
            &format!("[daemon]\napi_key = \"{KEY}\"\n"),
        );
        s.state.store.stall_pings_for_tests(8000);
        let frozen = std::time::Instant::now();
        loop {
            let t = std::time::Instant::now();
            let (st, body) = get(&s, "/health").await;
            // Wall clock: the runtime's timer can itself be held up.
            assert!(
                t.elapsed() < std::time::Duration::from_secs(2),
                "/health took {:?} with the store's ping frozen {:?} ago",
                t.elapsed(),
                frozen.elapsed()
            );
            if frozen.elapsed() < std::time::Duration::from_secs(4) {
                assert_eq!(
                    st,
                    StatusCode::OK,
                    "frozen for under 4 s is busy, not broken: {body}"
                );
            }
            if frozen.elapsed() >= std::time::Duration::from_millis(5600) {
                assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{body}");
                let v: serde_json::Value = serde_json::from_str(&body).unwrap();
                assert_eq!(v["checks"]["store"], "unavailable", "{v:#}");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        // The ping ends, nothing stalls it any more: the store is healthy again.
        s.state.store.stall_pings_for_tests(0);
        let mut last = (StatusCode::SERVICE_UNAVAILABLE, String::new());
        for _ in 0..40 {
            last = get(&s, "/health").await;
            if last.0 == StatusCode::OK {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        assert_eq!(
            last.0,
            StatusCode::OK,
            "released, healthy again: {}",
            last.1
        );
    }

    /// Several `/health` at once while the ping is frozen, on a runtime with
    /// two workers: none of them takes a worker down with the ping.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn parallel_health_requests_all_answer_while_the_store_ping_is_frozen() {
        let s = state_from(
            "obs-store-health-par",
            &format!("[daemon]\napi_key = \"{KEY}\"\n"),
        );
        s.state.store.stall_pings_for_tests(8000);
        for round in 0..3 {
            let asked: Vec<_> = (0..6)
                .map(|_| {
                    let state = s.state.clone();
                    tokio::spawn(async move {
                        let t = std::time::Instant::now();
                        let r = get_owned(state, "/health").await;
                        (t.elapsed(), r)
                    })
                })
                .collect();
            for a in asked {
                let (took, (st, body)) = a.await.unwrap();
                assert!(
                    took < std::time::Duration::from_secs(2),
                    "round {round}: a /health took {took:?} while the ping is frozen ({st}): {body}"
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        s.state.store.stall_pings_for_tests(0);
    }

    /// A store that is still unreadable after the reopening stays an error in
    /// `/health`, and its file is never touched.
    #[tokio::test]
    async fn a_store_that_stays_unreadable_stays_an_error_and_its_file_is_left_alone() {
        let mut s = state_from(
            "obs-store-stays",
            &format!("[daemon]\napi_key = \"{KEY}\"\n"),
        );
        let path = file_store(&mut s, "stays");
        s.state.store.break_connections_for_tests();
        let junk = vec![0x5Au8; 8192];
        std::fs::write(&path, &junk).unwrap();
        for _ in 0..3 {
            let (st, body) = get(&s, "/health").await;
            assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{body}");
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["checks"]["store"], "error", "{v:#}");
        }
        assert_eq!(
            std::fs::read(&path).unwrap(),
            junk,
            "the file is never repaired or rewritten"
        );
    }

    /// A mount that drops can leave an empty folder where the database was.
    /// Reopening must not create a fresh, empty store there and call it
    /// healthy: the daemon would run on it and every write would go to a
    /// file the real one hides once the mount is back. The store stays an
    /// error, and nothing is created.
    #[tokio::test]
    async fn a_store_whose_file_is_gone_is_not_recreated_by_the_reopening() {
        let mut s = state_from(
            "obs-store-gone",
            &format!("[daemon]\napi_key = \"{KEY}\"\n"),
        );
        let path = file_store(&mut s, "gone");
        s.state
            .store
            .lock()
            .unwrap()
            .put_meta("k", "before")
            .unwrap();
        s.state.store.break_connections_for_tests();
        for ext in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
        for _ in 0..3 {
            let (st, body) = get(&s, "/health").await;
            assert_eq!(
                st,
                StatusCode::SERVICE_UNAVAILABLE,
                "an empty folder is not a healthy store: {body}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        assert!(
            !s.state.store.heal_now(),
            "a reopening with no file to open has failed"
        );
        assert!(
            !path.exists(),
            "no database is created where the old one was"
        );

        // An empty SQLite file left there is not the store either.
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE other(x)")
            .unwrap();
        assert!(
            !s.state.store.heal_now(),
            "a database without the store's tables is not reopened as the store"
        );
        let (st, body) = get(&s, "/health").await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    }

    /// `/health` goes unhealthy for a whole volume in fault, never for one
    /// torrent: an orchestrator may restart the container on a 503, and a
    /// single bad torrent must not cost the others their swarms.
    fn fail_writes(s: &TestState, hashes: &[String]) {
        for (h, e) in hashes.iter().zip(["race", "hoard", "vpn7"]) {
            let ih = typhon_engine::torrent::hex_decode(h).unwrap();
            let t = s.state.engines.get(e).unwrap().manager.get(&ih).unwrap();
            t.mark_write_error("cannot write to disk: No space left on device");
        }
    }

    #[tokio::test]
    async fn one_torrent_in_disk_error_leaves_health_healthy() {
        let (s, hashes) = three_engines("obs-health-one");
        fail_writes(&s, &hashes[..1]);
        refresh_volume_faults(&s.state.engines);
        let (st, body) = get(&s, "/health").await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["status"], "healthy", "{v:#}");
    }

    #[tokio::test]
    async fn every_torrent_of_a_volume_in_disk_error_makes_health_unhealthy_and_it_recovers() {
        let (s, hashes) = three_engines("obs-health-volume");
        fail_writes(&s, &hashes);
        refresh_volume_faults(&s.state.engines);
        let (st, body) = get(&s, "/health").await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["status"], "unhealthy", "{v:#}");
        let p = v["problems"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["check"] == "volume")
            .expect("a volume problem");
        assert_eq!(p["severity"], "fail");
        // A mount point: `/...`, or a drive root like `C:\` on Windows.
        assert!(
            std::path::Path::new(p["volume"].as_str().unwrap()).is_absolute(),
            "{v:#}"
        );
        assert!(p["detail"].as_str().unwrap().contains("3 of 3"), "{v:#}");
        // The disk is dealt with: errors cleared, torrents seeding again.
        for (h, e) in hashes.iter().zip(["race", "hoard", "vpn7"]) {
            let ih = typhon_engine::torrent::hex_decode(h).unwrap();
            let t = s.state.engines.get(e).unwrap().manager.get(&ih).unwrap();
            t.clear_error();
            t.status.store(
                typhon_engine::torrent::meta::TorrentStatus::Seeding as u8,
                Relaxed,
            );
        }
        refresh_volume_faults(&s.state.engines);
        let (st, body) = get(&s, "/health").await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["status"], "healthy", "{v:#}");
    }

    /// A volume that stays unmounted keeps its torrents in error for good:
    /// nothing but a recovery may turn it healthy again, not the passing of
    /// time. Asked again, it says the same.
    #[tokio::test]
    async fn a_volume_whose_torrents_stay_in_error_stays_unhealthy() {
        let (s, hashes) = three_engines("obs-health-old");
        fail_writes(&s, &hashes);
        for _ in 0..2 {
            refresh_volume_faults(&s.state.engines);
            let (st, body) = get(&s, "/health").await;
            assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{body}");
            refresh_volume_faults(&s.state.engines);
        }
    }

    #[tokio::test]
    async fn some_torrents_of_a_volume_in_disk_error_leave_health_healthy() {
        let (s, hashes) = three_engines("obs-health-some");
        fail_writes(&s, &hashes[..2]);
        refresh_volume_faults(&s.state.engines);
        let (st, body) = get(&s, "/health").await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["status"], "healthy", "{v:#}");
    }

    /// An engine the kill switch keeps off the network is `degraded`, still
    /// 200: a restart would not bring it back, and an orchestrator restarting
    /// "unhealthy" containers would only cost the other engines their swarms.
    #[tokio::test]
    async fn an_engine_blocked_by_the_kill_switch_is_degraded_not_unhealthy() {
        let (s, _) = three_engines("obs-health-blocked");
        let vpn = s.state.engines.get("vpn7").unwrap();
        vpn.blocked.set("not assigned to a tunnel".into()).unwrap();
        let (st, body) = get(&s, "/health").await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["status"], "degraded", "{v:#}");
        let p = &v["problems"][0];
        assert_eq!(p["engine"], "vpn7");
        assert!(
            p["detail"].as_str().unwrap().contains("kill switch"),
            "{v:#}"
        );
        let e = v["checks"]["engines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "vpn7")
            .unwrap()
            .clone();
        assert_eq!(e["blocked"], "not assigned to a tunnel");
        assert_eq!(e["online"], false, "never put on the network");
    }

    /// #89: a torrent whose data is gone is counted and listed, from the
    /// background pass; nothing is a constant 0 any more.
    /// The pass publishes to one process-wide report: tests that run it and
    /// read it back take turns.
    static HEALTH_PASS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn anomalies_count_what_the_pass_found() {
        let _turn = HEALTH_PASS.lock().await;
        let (s, hashes) = three_engines("obs-anomalies");
        let vpn = s.state.engines.get("vpn7").unwrap();
        let ih = typhon_engine::torrent::hex_decode(&hashes[2]).unwrap();
        let t = vpn.manager.get(&ih).unwrap();
        t.status.store(
            typhon_engine::torrent::meta::TorrentStatus::Error as u8,
            Relaxed,
        );
        crate::workers::health_pass(&s.state.engines);

        let (st, body) = get(&s, "/api/health/anomalies").await;
        assert_eq!(st, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["scan"], "done");
        assert!(v["counts"]["files_missing"].as_i64().unwrap() >= 1, "{v}");
        assert!(
            v["anomalies"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["info_hash"] == hashes[2] && a["type"] == "files_missing"),
            "{v}"
        );
        for gone in [
            "persistent_counters",
            "goroutines",
            "gc_cpu_pct",
            "orphan_files",
            "ghost_files",
            "errors",
        ] {
            assert!(
                v.get(gone).is_none(),
                "{gone} was a constant and is removed"
            );
        }
        assert!(
            v["engines"]["vpn7"]["states"].is_object(),
            "every engine, the extra one included"
        );
        assert!(
            v["disks"].as_array().is_some_and(|d| !d.is_empty()),
            "data_dir's filesystem at least"
        );
    }

    /// ⭐ A torrent whose record the engine could not bring back at startup
    /// is in the anomaly report with its hash and why, instead of being a
    /// torrent that is simply not in any list.
    #[tokio::test]
    async fn a_record_the_engine_did_not_restore_is_in_the_anomalies() {
        let _turn = HEALTH_PASS.lock().await;
        let (s, hashes) = three_engines("obs-skipped");
        let vpn = s.state.engines.get("vpn7").unwrap();
        // The store has lost the metainfo the record points at.
        vpn.manager
            .set_blob_source(std::sync::Arc::new(|_: &str| None));
        vpn.manager.load_resume_data();
        crate::workers::health_pass(&s.state.engines);

        let (st, body) = get(&s, "/api/health/anomalies").await;
        assert_eq!(st, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let found = v["anomalies"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["info_hash"] == hashes[2]);
        let found = found.unwrap_or_else(|| panic!("the skipped record is not reported: {v}"));
        assert!(
            found["detail"].as_str().unwrap().contains("no metainfo"),
            "{found}"
        );
        assert!(v["counts"]["startup_skipped"].as_i64().unwrap() >= 1, "{v}");
    }

    /// #92: tracker health covers every engine, and a tracker failing on two
    /// engines is one tracker in the badge.
    #[tokio::test]
    async fn announce_health_covers_extra_engines_and_counts_trackers_once() {
        let (s, _) = three_engines("obs-trackers");
        for id in ["race", "vpn7"] {
            s.state
                .engines
                .get(id)
                .unwrap()
                .announce_cache
                .count_failed_kind("tracker.example", "timeout");
        }
        let (st, body) = get(&s, "/api/announce/health").await;
        assert_eq!(st, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(
            v["vpn7"]["hosts"]["tracker.example"].is_object(),
            "the extra engine is in: {v}"
        );
        assert_eq!(
            v["badges"]["trackers_amber"], 1,
            "one tracker, not one per engine"
        );

        let (_, body) = get(&s, "/api/announce/errors?host=tracker.example").await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let engines: Vec<&str> = v["engines"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["engine"].as_str())
            .collect();
        assert!(engines.contains(&"vpn7"), "{v}");
    }

    /// #92: the Overview's per-engine cards and the Benchmark's live cards
    /// have every engine to draw.
    #[tokio::test]
    async fn engines_and_bench_current_list_every_engine() {
        let (s, _) = three_engines("obs-engines");
        let (_, body) = get(&s, "/api/engines").await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let vpn = v
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "vpn7")
            .expect("vpn7 listed")
            .clone();
        assert_eq!(vpn["stats"]["torrents"], 1);
        assert_eq!(vpn["stats"]["states"]["seeding"], 1);

        let (_, body) = get(&s, "/api/benchmark/current").await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let ids: Vec<&str> = v["engines"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["id"].as_str())
            .collect();
        assert_eq!(ids, ["race", "hoard", "vpn7"]);
    }

    /// The Hoard strip adds the parts of its figures over the engines it shows:
    /// each engine publishes numerators and denominators, not a percentage.
    #[tokio::test]
    async fn engines_publish_the_parts_of_the_strip_figures() {
        let (s, _) = three_engines("obs-figures");
        let (_, body) = get(&s, "/api/engines").await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        for e in v.as_array().unwrap() {
            let f = &e["figures"];
            for k in [
                "announced",
                "swarm_leechers",
                "unseeded_peers",
                "grabbed",
                "share_count",
            ] {
                assert!(f[k].is_u64() || f[k].is_i64(), "{} {k}: {f}", e["id"]);
            }
            assert!(f["share_sum"].is_number(), "{f}");
            // Absent before the 30 s pass has run, never a made-up zero.
            for k in ["ratio_uploaded", "ratio_base"] {
                assert!(f.get(k).is_some(), "{k} is always a key: {f}");
            }
        }
    }

    /// #85: the logs route filters on the server, and refuses a filter it
    /// cannot read rather than ignoring it.
    #[tokio::test]
    async fn the_logs_route_filters() {
        let (s, _) = three_engines("obs-logs");
        for (level, module, msg) in [
            ("INFO", "hydranos::store", "store open"),
            ("ERROR", "hydranos::announce::runner", "boom"),
        ] {
            s.state.logs.push(crate::logbuf::Entry {
                ts: String::new(),
                source: "rust".into(),
                level: level.into(),
                module: module.into(),
                msg: msg.into(),
                seq: 0,
                unix: 2_000_000_000,
            });
        }
        let (_, body) = get(&s, "/api/logs?level=ERROR").await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let msgs: Vec<&str> = v["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["msg"].as_str())
            .collect();
        assert_eq!(msgs, ["boom"]);
        assert!(v["modules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "hydranos::store"));
        assert_eq!(v["last_seq"], 2);

        let (_, body) = get(&s, "/api/logs?module=store&q=OPEN").await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["entries"].as_array().unwrap().len(), 1);

        let (st, _) = get(&s, "/api/logs?since=forever").await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn label_values_are_escaped() {
        assert_eq!(label(r#"a"b\c"#), r#"a\"b\\c"#);
        assert_eq!(label("x\ny"), "x\\ny");
    }

    #[test]
    fn a_family_has_help_type_and_samples() {
        let mut x = Exposition::new();
        x.family(
            "m",
            "gauge",
            "Help.",
            &[(vec![("engine", "race".into())], 3.0), (vec![], 0.5)],
        );
        x.family("empty", "gauge", "Never printed.", &[]);
        let out = x.finish();
        assert_eq!(
            out,
            "# HELP m Help.\n# TYPE m gauge\nm{engine=\"race\"} 3\nm 0.5\n"
        );
    }
}
