//! What a magnet holds, before it is added.
//!
//! A preview is the resolution of `magnets` without its request: nothing goes
//! in the store, so nothing is added once the metadata is in. It stays in the
//! engine's `MagnetJobs`, which is what lets an add of the same magnet take it
//! over: the add finds the job running, or done, and does not ask the swarm a
//! second time.
//!
//! Trackers and peers see a preview as they see a magnet being added: a
//! downloader that comes, then leaves. It only runs when somebody asks.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, RawQuery, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use sha1::{Digest, Sha1};
use typhon_engine::magnet::JobState;
use typhon_engine::torrent::metainfo::parse_torrent_bytes;

use crate::api::AppState;

/// Each may hold an info dict of several MiB.
const MAX: usize = 8;
/// Long enough to read a list of files and press Add.
const KEPT: Duration = Duration::from_secs(600);

pub struct Preview {
    engine: String,
    trackers: Vec<String>,
    started: Instant,
    /// Why it did not work. Its job is then gone from the engine, so that an
    /// add of the same magnet starts afresh.
    failed: Option<String>,
}

/// By info hash.
pub type Previews = Arc<Mutex<HashMap<[u8; 20], Preview>>>;

enum Now {
    Resolving,
    Ready {
        torrent: Vec<u8>,
        name: String,
        size: u64,
    },
    Failed(String),
}

fn lock(state: &AppState) -> std::sync::MutexGuard<'_, HashMap<[u8; 20], Preview>> {
    state
        .magnet_previews
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// What the engine has found, as a `.torrent` checked against the magnet.
fn settle(ih: &[u8; 20], trackers: &[String], job: Option<JobState>) -> Now {
    let dict = match job {
        Some(JobState::Resolving) => return Now::Resolving,
        Some(JobState::Failed(why)) => return Now::Failed(why),
        None => return Now::Failed("the preview was stopped".into()),
        Some(JobState::Done(dict)) => dict,
    };
    let got: [u8; 20] = Sha1::digest(&dict).into();
    if got != *ih {
        return Now::Failed("a peer sent metadata that does not match the info hash".into());
    }
    let torrent = crate::magnets::torrent_from_dict(&dict, trackers);
    match parse_torrent_bytes(&torrent) {
        Ok(meta) if meta.info_hash == *ih => Now::Ready {
            name: meta.name.clone(),
            size: meta.total_size,
            torrent,
        },
        // Known by its SHA-256: added, it would be another torrent.
        Ok(_) => Now::Failed(
            "the metadata is a v2-only torrent, which a btih magnet cannot name; add the .torrent file instead".into(),
        ),
        Err(e) => Now::Failed(format!("the metadata cannot be read: {e}")),
    }
}

/// The engine an add of this magnet waits on.
fn adding_on(state: &AppState, ih: &[u8; 20]) -> Option<String> {
    state
        .store
        .lock()
        .ok()
        .and_then(|s| s.magnet(&crate::magnets::hex(ih)).ok().flatten())
        .filter(|row| row.state == "resolving")
        .map(|row| row.engine)
}

/// End the engine's part of a preview. An add of the same magnet on that
/// engine lives on the same job, and keeps it.
fn release(state: &AppState, ih: &[u8; 20], preview: &Preview) {
    if adding_on(state, ih).as_ref() == Some(&preview.engine) {
        return;
    }
    if let Some(engine) = state.engines.get(&preview.engine) {
        engine.manager.magnet().discard(ih);
    }
}

fn look(state: &AppState, ih: &[u8; 20]) -> Option<(String, Now)> {
    let mut all = lock(state);
    let preview = all.get_mut(ih)?;
    let now = match &preview.failed {
        Some(why) => Now::Failed(why.clone()),
        None => {
            let job = state
                .engines
                .get(&preview.engine)
                .and_then(|e| e.manager.magnet().state_of(ih));
            settle(ih, &preview.trackers, job)
        }
    };
    if let (Now::Failed(why), None) = (&now, &preview.failed) {
        preview.failed = Some(why.clone());
        release(state, ih, preview);
    }
    Some((preview.engine.clone(), now))
}

/// Whether one is asking the swarm of a public engine right now, which an add
/// on I2P must not cross.
pub(crate) fn resolving(state: &AppState, ih: &[u8; 20]) -> bool {
    matches!(look(state, ih), Some((_, Now::Resolving)))
}

/// Drop those that are old, those whose torrent is here, and those an add on
/// another engine has made useless.
pub fn sweep(state: &AppState) {
    lock(state).retain(|ih, preview| {
        let here = crate::spread::holder(state, ih).is_some();
        let elsewhere = adding_on(state, ih).is_some_and(|on| on != preview.engine);
        let keep = !here && !elsewhere && preview.started.elapsed() < KEPT;
        if !keep {
            release(state, ih, preview);
        }
        keep
    });
}

type Refusal = (StatusCode, String);

/// Start one, or find the one there is. Returns its hash.
fn start(
    state: &AppState,
    uri: &str,
    category: &str,
    engine_override: &str,
) -> Result<[u8; 20], Refusal> {
    let bad = |why: String| (StatusCode::BAD_REQUEST, why);
    let busy = |why: &str| (StatusCode::CONFLICT, why.to_string());
    let m = crate::magnets::parse(uri).map_err(bad)?;
    let ih = m.info_hash;
    let admission = crate::engines::swarm_admission(&state.engines, &ih);
    let _network_admission = admission
        .as_ref()
        .map(|gate| gate.lock().unwrap_or_else(|e| e.into_inner()));
    if crate::spread::holder(state, &ih).is_some() {
        return Err(busy("already added"));
    }
    if adding_on(state, &ih).is_some() {
        return Err(busy("this magnet is already being added"));
    }
    // The engine an add would use, or an add could not take the preview over.
    let spread = if engine_override.is_empty() && !category.is_empty() {
        crate::spread::resolve_local(state, category, 0, Some(&ih)).map_err(bad)?
    } else {
        None
    };
    let engine_override = spread.as_deref().unwrap_or(engine_override);
    let (id, _) = crate::api::placement(state, category, engine_override);
    let engine = state
        .engines
        .get(&id)
        .ok_or_else(|| bad(format!("no engine {id}")))?;
    crate::magnets::validate_magnet_network(state, engine, &ih, &m.trackers).map_err(bad)?;

    match look(state, &ih) {
        // What it holds is the same whichever engine looked.
        Some((_, Now::Ready { .. })) => return Ok(ih),
        Some((on, Now::Resolving)) if on == id => return Ok(ih),
        _ => {}
    }
    let mut all = lock(state);
    if let Some(old) = all.remove(&ih) {
        release(state, &ih, &old);
    }
    if all.len() >= MAX {
        // One that is over makes room; those still asking do not.
        let over = all
            .iter()
            .filter(|(ih, p)| {
                p.failed.is_some()
                    || state.engines.get(&p.engine).is_none_or(|e| {
                        !matches!(e.manager.magnet().state_of(ih), Some(JobState::Resolving))
                    })
            })
            .min_by_key(|(_, p)| p.started)
            .map(|(ih, _)| *ih);
        let Some(gone) = over.and_then(|ih| all.remove(&ih).map(|p| (ih, p))) else {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                format!("{MAX} magnets are being looked into already"),
            ));
        };
        release(state, &gone.0, &gone.1);
    }
    let trackers = m.trackers.clone();
    crate::magnets::resolve_on(state, engine, m)
        .map_err(|why| (StatusCode::SERVICE_UNAVAILABLE, why))?;
    all.insert(
        ih,
        Preview {
            engine: id,
            trackers,
            started: Instant::now(),
            failed: None,
        },
    );
    Ok(ih)
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

fn refuse(status: StatusCode, why: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({"error": why.into()}))).into_response()
}

fn told(ih: &[u8; 20], engine: &str, now: &Now) -> serde_json::Value {
    let mut out = serde_json::json!({
        "info_hash": crate::magnets::hex(ih),
        "engine": engine,
    });
    match now {
        Now::Resolving => out["state"] = "resolving".into(),
        Now::Failed(why) => {
            out["state"] = "failed".into();
            out["error"] = why.as_str().into();
        }
        Now::Ready { name, size, .. } => {
            out["state"] = "ready".into();
            out["name"] = name.as_str().into();
            out["total_size"] = (*size).into();
        }
    }
    out
}

/// The caller may ask, and names a preview there is; else what to answer.
fn asked(
    state: &AppState,
    headers: &HeaderMap,
    q: Option<String>,
    hash: &str,
) -> Result<[u8; 20], Refusal> {
    if !crate::api::authorised(state, headers, &q.unwrap_or_default()) {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Invalid or missing API key".into(),
        ));
    }
    crate::store::hex20(&hash.to_ascii_lowercase())
        .filter(|ih| lock(state).contains_key(ih))
        .ok_or_else(|| (StatusCode::NOT_FOUND, "no such preview".into()))
}

async fn post_preview(
    State(state): State<AppState>,
    RawQuery(q): RawQuery,
    headers: HeaderMap,
    body: String,
) -> Response {
    if !crate::api::authorised(&state, &headers, &q.unwrap_or_default()) {
        return refuse(StatusCode::UNAUTHORIZED, "Invalid or missing API key");
    }
    let Ok(body) = serde_json::from_str::<serde_json::Value>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let word = |k: &str| body[k].as_str().unwrap_or_default().trim().to_string();
    match start(
        &state,
        &word("magnet_uri"),
        &word("category"),
        &word("engine"),
    ) {
        Ok(ih) => match look(&state, &ih) {
            Some((engine, now)) => {
                (StatusCode::ACCEPTED, Json(told(&ih, &engine, &now))).into_response()
            }
            None => refuse(StatusCode::NOT_FOUND, "no such preview"),
        },
        Err((status, why)) => refuse(status, why),
    }
}

async fn get_preview(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    RawQuery(q): RawQuery,
    headers: HeaderMap,
) -> Response {
    let ih = match asked(&state, &headers, q, &hash) {
        Ok(ih) => ih,
        Err((status, why)) => return refuse(status, why),
    };
    match look(&state, &ih) {
        Some((engine, now)) => Json(told(&ih, &engine, &now)).into_response(),
        None => refuse(StatusCode::NOT_FOUND, "no such preview"),
    }
}

async fn get_torrent(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    RawQuery(q): RawQuery,
    headers: HeaderMap,
) -> Response {
    let ih = match asked(&state, &headers, q, &hash) {
        Ok(ih) => ih,
        Err((status, why)) => return refuse(status, why),
    };
    match look(&state, &ih) {
        Some((_, Now::Ready { torrent, .. })) => (
            [(header::CONTENT_TYPE, "application/x-bittorrent")],
            torrent,
        )
            .into_response(),
        Some((_, Now::Failed(why))) => refuse(StatusCode::CONFLICT, why),
        Some((_, Now::Resolving)) => refuse(StatusCode::CONFLICT, "its metadata is not in yet"),
        None => refuse(StatusCode::NOT_FOUND, "no such preview"),
    }
}

async fn delete_preview(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    RawQuery(q): RawQuery,
    headers: HeaderMap,
) -> Response {
    let ih = match asked(&state, &headers, q, &hash) {
        Ok(ih) => ih,
        Err((status, why)) => return refuse(status, why),
    };
    if let Some(preview) = lock(&state).remove(&ih) {
        release(&state, &ih, &preview);
    }
    Json(serde_json::json!({"status": "ok"})).into_response()
}

pub fn routes() -> axum::Router<AppState> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/api/magnets/preview", post(post_preview))
        .route(
            "/api/magnets/preview/:hash",
            get(get_preview).delete(delete_preview),
        )
        .route("/api/magnets/preview/:hash/torrent", get(get_torrent))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::testing::{body_json, keyed, state_from, TestState};

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn st(tag: &str) -> TestState {
        state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"))
    }

    /// The engine is on the network, where nobody answers.
    fn online(s: &TestState) {
        let engine = s.state.engines.get("hoard").unwrap();
        let config = toml::from_str("").expect("every field has a default");
        let _ = engine.engine_config.set(config);
        assert!(engine.engine_config.get().is_some());
    }

    fn uri(n: usize) -> String {
        format!("magnet:?xt=urn:btih:{n:040x}&dn=book")
    }

    fn dict() -> Vec<u8> {
        b"d6:lengthi16384e4:name4:book12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAAe"
            .to_vec()
    }

    fn job(s: &TestState, ih: &[u8; 20]) -> Option<JobState> {
        let engine = s.state.engines.get("hoard").unwrap();
        engine.manager.magnet().state_of(ih)
    }

    #[test]
    fn what_was_found_is_the_torrent_of_the_magnet() {
        let ih: [u8; 20] = Sha1::digest(dict()).into();
        let trackers = ["udp://t.example:1337/announce".to_string()];
        let Now::Ready {
            torrent,
            name,
            size,
        } = settle(&ih, &trackers, Some(JobState::Done(dict())))
        else {
            panic!("ready");
        };
        assert_eq!((name.as_str(), size), ("book", 16384));
        assert_eq!(parse_torrent_bytes(&torrent).unwrap().info_hash, ih);

        let other = settle(&[7; 20], &[], Some(JobState::Done(dict())));
        assert!(matches!(other, Now::Failed(why) if why.contains("does not match")));
        assert!(matches!(settle(&ih, &[], None), Now::Failed(_)));
        assert!(matches!(
            settle(&ih, &[], Some(JobState::Resolving)),
            Now::Resolving
        ));
    }

    #[test]
    fn a_v2_only_torrent_is_not_offered() {
        let mut dict = b"d9:file treed4:bookd0:d6:lengthi16384e11:pieces root32:".to_vec();
        dict.extend_from_slice(&[b'R'; 32]);
        dict.extend_from_slice(b"eee12:meta versioni2e4:name4:book12:piece lengthi16384ee");
        let ih: [u8; 20] = Sha1::digest(&dict).into();
        let now = settle(&ih, &[], Some(JobState::Done(dict)));
        assert!(matches!(now, Now::Failed(why) if why.contains("v2-only")));
    }

    /// Looking adds nothing: no request, no torrent. Leaving stops the engine.
    #[tokio::test]
    async fn a_preview_is_not_an_add_and_ends_when_it_is_dropped() {
        let s = st("prev-look");
        online(&s);
        let post = |uri: String| {
            let body = serde_json::json!({"magnet_uri": uri, "engine": "hoard"}).to_string();
            post_preview(State(s.state.clone()), RawQuery(None), keyed(KEY), body)
        };
        let r = post(uri(1)).await;
        assert_eq!(r.status(), StatusCode::ACCEPTED);
        let v = body_json(r).await;
        assert_eq!(
            (&v["state"], &v["engine"]),
            (&"resolving".into(), &"hoard".into())
        );
        let hash = v["info_hash"].as_str().unwrap().to_string();
        let ih = crate::store::hex20(&hash).unwrap();
        assert!(s.state.store.lock().unwrap().magnets().unwrap().is_empty());
        assert!(matches!(job(&s, &ih), Some(JobState::Resolving)));
        // Asked twice, it is the same one.
        assert_eq!(post(uri(1)).await.status(), StatusCode::ACCEPTED);
        assert_eq!(lock(&s.state).len(), 1);

        let on = || (State(s.state.clone()), Path(hash.clone()), RawQuery(None));
        let (a, b, c) = on();
        let early = get_torrent(a, b, c, keyed(KEY)).await;
        assert_eq!(early.status(), StatusCode::CONFLICT);
        let (a, b, c) = on();
        let stranger = get_preview(a, b, c, HeaderMap::new()).await;
        assert_eq!(stranger.status(), StatusCode::UNAUTHORIZED);
        let (a, b, c) = on();
        assert!(delete_preview(a, b, c, keyed(KEY))
            .await
            .status()
            .is_success());
        assert!(job(&s, &ih).is_none(), "the engine stopped asking");
        let (a, b, c) = on();
        let gone = get_preview(a, b, c, keyed(KEY)).await;
        assert_eq!(gone.status(), StatusCode::NOT_FOUND);
    }

    /// The add lives on the job of the preview: dropping the preview, by hand
    /// or with age, must not stop it.
    #[tokio::test]
    async fn an_add_keeps_what_its_preview_started() {
        let s = st("prev-add");
        online(&s);
        for (n, old) in [(1, false), (2, true)] {
            let ih = start(&s.state, &uri(n), "", "hoard").unwrap();
            crate::magnets::request(&s.state, &uri(n), "", "/tmp", "", true, "hoard").unwrap();
            if old {
                lock(&s.state).get_mut(&ih).unwrap().started -= KEPT;
                sweep(&s.state);
            } else {
                let preview = lock(&s.state).remove(&ih).unwrap();
                release(&s.state, &ih, &preview);
            }
            assert!(lock(&s.state).is_empty());
            assert!(matches!(job(&s, &ih), Some(JobState::Resolving)));
            let (status, _) = start(&s.state, &uri(n), "", "hoard").unwrap_err();
            assert_eq!(status, StatusCode::CONFLICT, "it is being added");
        }
    }

    /// An add that lands on another engine asks for itself: two of ours would
    /// then be in the swarm.
    #[tokio::test]
    async fn an_add_on_another_engine_ends_the_preview() {
        let s = st("prev-move");
        online(&s);
        let race = s.state.engines.get("race").unwrap();
        let _ = race.engine_config.set(toml::from_str("").unwrap());
        let ih = start(&s.state, &uri(1), "", "race").unwrap();
        sweep(&s.state);
        assert!(race.manager.magnet().state_of(&ih).is_some());
        crate::magnets::request(&s.state, &uri(1), "", "/tmp", "", true, "hoard").unwrap();
        sweep(&s.state);
        assert!(lock(&s.state).is_empty());
        assert!(race.manager.magnet().state_of(&ih).is_none());
        assert!(matches!(job(&s, &ih), Some(JobState::Resolving)));
    }

    #[tokio::test]
    async fn only_so_many_at_once_and_one_that_is_over_makes_room() {
        let s = st("prev-max");
        online(&s);
        let first = start(&s.state, &uri(1), "", "hoard").unwrap();
        for n in 2..=MAX {
            start(&s.state, &uri(n), "", "hoard").unwrap();
        }
        let (status, _) = start(&s.state, &uri(99), "", "hoard").unwrap_err();
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        lock(&s.state).get_mut(&first).unwrap().failed = Some("no peers found".into());
        start(&s.state, &uri(99), "", "hoard").unwrap();
        assert_eq!(lock(&s.state).len(), MAX);
        assert!(!lock(&s.state).contains_key(&first));
    }

    #[test]
    fn what_cannot_be_looked_into_is_refused_at_once() {
        let s = st("prev-refuse");
        let refused = |uri: &str, engine: &str| start(&s.state, uri, "", engine).unwrap_err().0;
        assert_eq!(
            refused("https://example.org/a", "hoard"),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(refused(&uri(1), "hoard"), StatusCode::SERVICE_UNAVAILABLE);
        assert!(lock(&s.state).is_empty());
    }
}
