//! What the v5 interface remembers (theme, language, columns, dismissed
//! notices...), kept on the server so that every device shows the same one.
//!
//! The daemon does not know what the settings mean: it keeps one JSON object
//! and hands it back. The interface can then gain a setting without a change
//! here, and has to cope with a value it does not know.
//!
//! `GET /api/ui/settings` answers the object. `PATCH` changes the settings it
//! names and leaves the others, so two devices that change different ones do
//! not undo each other; `null` removes one. Each change goes to the open pages
//! as a `ui_settings` frame of `/api/events`.

use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::rejection::StringRejection;
use axum::extract::{DefaultBodyLimit, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{Map, Value};

use crate::api::{authorised, guard, unauthorised, AppState};
use crate::store::Store;

const SETTINGS_KEY: &str = "ui_settings";

/// The most the whole object may take, as JSON. Every page gets all of it each
/// time it connects.
const MAX_BYTES: usize = 64 * 1024;

/// Woken when the settings change.
pub type Changed = tokio::sync::watch::Sender<()>;

fn read(store: &Store) -> anyhow::Result<Map<String, Value>> {
    let Some(text) = store.setting(SETTINGS_KEY)? else {
        return Ok(Map::new());
    };
    // Only `patch_route` writes it. Were the JSON damaged all the same,
    // starting again from nothing beats refusing every change. A value that
    // SQLite cannot give as text is an error above, for a change too.
    Ok(serde_json::from_str(&text).unwrap_or_else(|e| {
        tracing::warn!("the saved interface settings are unreadable, using none: {e}");
        Map::new()
    }))
}

/// The settings as a frame of `/api/events`, or `None` when the store cannot
/// be read: the page keeps those it has, and the stream asks again.
pub fn frame(state: &AppState) -> Option<Value> {
    // Every open page asks each second until it gets them: said once.
    static UNREADABLE: AtomicBool = AtomicBool::new(false);
    let settings = match state.store.read() {
        Ok(store) => read(&store),
        Err(_) => Err(anyhow::anyhow!("store lock")),
    };
    match settings {
        Ok(settings) => {
            UNREADABLE.store(false, Ordering::Relaxed);
            Some(serde_json::json!({"event": "ui_settings", "data": settings}))
        }
        Err(e) => {
            if !UNREADABLE.swap(true, Ordering::Relaxed) {
                tracing::warn!("cannot read the interface settings for the open pages: {e}");
            }
            None
        }
    }
}

fn refuse(code: StatusCode, why: impl std::fmt::Display) -> Response {
    (code, Json(serde_json::json!({"error": why.to_string()}))).into_response()
}

fn too_large() -> Response {
    refuse(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!("the settings would take more than {MAX_BYTES} bytes"),
    )
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

async fn get_route(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    guard!(state, headers, query.unwrap_or_default());
    let settings = match state.store.read() {
        Ok(store) => read(&store),
        Err(_) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, "store lock"),
    };
    match settings {
        Ok(settings) => Json(settings).into_response(),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn patch_route(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Result<String, StringRejection>,
) -> Response {
    guard!(state, headers, query.unwrap_or_default());
    let body = match body {
        Ok(body) => body,
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => return too_large(),
        Err(e) => return refuse(e.status(), e.body_text()),
    };
    let changes: Map<String, Value> = match serde_json::from_str(&body) {
        Ok(changes) => changes,
        Err(e) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("the body must be a JSON object: {e}"),
            )
        }
    };
    if let Some(name) = changes.keys().find(|name| !valid_name(name)) {
        return refuse(
            StatusCode::BAD_REQUEST,
            format!("{name:?}: a name is 1 to 64 of a-z, 0-9, '.', '_' and '-'"),
        );
    }

    // One hold from the read to the write: two changes at once both count.
    let Ok(store) = state.store.lock() else {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, "store lock");
    };
    let before = match read(&store) {
        Ok(settings) => settings,
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let mut settings = before.clone();
    for (name, value) in changes {
        if value.is_null() {
            settings.remove(&name);
        } else {
            settings.insert(name, value);
        }
    }
    if settings != before {
        let text = Value::Object(settings.clone()).to_string();
        if text.len() > MAX_BYTES {
            return too_large();
        }
        if let Err(e) = store.put_setting(SETTINGS_KEY, &text) {
            return refuse(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
        drop(store);
        state.ui_settings.send_replace(());
    }
    Json(settings).into_response()
}

pub fn routes() -> axum::Router<AppState> {
    axum::Router::new().route(
        "/api/ui/settings",
        axum::routing::get(get_route)
            .patch(patch_route)
            .layer(DefaultBodyLimit::max(MAX_BYTES)),
    )
}

#[cfg(test)]
#[path = "uisettings_tests.rs"]
mod tests;
