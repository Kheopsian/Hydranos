//! Notices: what the web UI shows once at launch, "what changed, take care".
//!
//! `GET /api/notices` answers `[{"id","level","title","body"}]`, computed from
//! the STATE of the daemon each time (nothing is stored): a notice is there
//! while its condition holds and gone when it stops. The UI remembers which ids
//! the person acknowledged. The texts are English; the UI translates by id.

use crate::api::{authorised, guard, unauthorised, AppState};
use axum::{
    extract::{RawQuery, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    Json,
};

/// The id of the notice about an empty `[daemon] download_roots`.
pub(crate) const DOWNLOAD_ROOTS_UNSET: &str = "download-roots-unset";

/// The notices that apply to this daemon right now.
pub(crate) fn current(state: &AppState) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    if state.boot_roots.explicit().is_empty() {
        out.push(serde_json::json!({
            "id": DOWNLOAD_ROOTS_UNSET,
            "level": "warning",
            "title": "Download folders are not limited",
            "body": "The API may name any folder except the configuration folder, the \
                     data folder and an engine's state folder. Set [daemon] download_roots in the configuration file to limit \
                     the folders torrents can be added to, moved to and listed from \
                     (this protects your media library).",
        }));
    }
    out
}

/// `GET /api/notices`.
pub(crate) async fn get_notices(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    Json(current(&state)).into_response()
}

#[cfg(test)]
mod tests {
    use crate::api::testing::*;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    async fn get(s: &TestState, key: bool) -> (StatusCode, serde_json::Value) {
        let mut req = axum::http::Request::builder()
            .method("GET")
            .uri("/api/notices");
        if key {
            req = req.header("X-API-Key", KEY);
        }
        let resp = crate::api::router(s.state.clone())
            .oneshot(req.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )
    }

    /// No list: one warning, with the id the UI keys its acknowledgement on.
    /// A list: nothing. The route is behind the key like the others.
    #[tokio::test]
    async fn the_download_roots_notice_is_there_only_while_the_list_is_empty() {
        let s = state_from("notice-none", &format!("[daemon]\napi_key = \"{KEY}\"\n"));
        let (code, v) = get(&s, true).await;
        assert_eq!(code, StatusCode::OK);
        let list = v.as_array().expect("an array");
        assert_eq!(list.len(), 1, "{v}");
        assert_eq!(list[0]["id"], "download-roots-unset");
        assert_eq!(list[0]["level"], "warning");
        assert!(list[0]["title"].as_str().is_some_and(|t| !t.is_empty()));
        assert!(list[0]["body"]
            .as_str()
            .is_some_and(|t| t.contains("download_roots")));
        // The words say what the rule excludes: config, data and engine state.
        let body = list[0]["body"].as_str().unwrap();
        assert!(
            body.contains("configuration folder")
                && body.contains("data folder")
                && body.contains("state folder"),
            "{body}"
        );
        assert_eq!(get(&s, false).await.0, StatusCode::UNAUTHORIZED);

        let dir = std::env::temp_dir().join(format!("notice-roots-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let s = state_from(
            "notice-listed",
            &format!(
                "[daemon]\napi_key = \"{KEY}\"\ndownload_roots = ['{}']\n",
                dir.display()
            ),
        );
        let (code, v) = get(&s, true).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(v, serde_json::json!([]), "a list is set: no notice");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
