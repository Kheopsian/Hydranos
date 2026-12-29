use super::*;
use crate::api::testing::{body_json, keyed, state_from, TestState};
use serde_json::json;

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn st(tag: &str) -> TestState {
    state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"))
}

async fn patch(s: &TestState, body: &str) -> (StatusCode, Value) {
    let r = patch_route(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        body.to_string(),
    )
    .await;
    (r.status(), body_json(r).await)
}

async fn get(s: &TestState) -> Value {
    let r = get_route(State(s.state.clone()), RawQuery(None), keyed(KEY)).await;
    assert_eq!(r.status(), StatusCode::OK);
    body_json(r).await
}

#[tokio::test]
async fn a_change_touches_only_the_settings_it_names() {
    let s = st("ui-merge");
    assert_eq!(get(&s).await, json!({}));

    patch(&s, r#"{"theme":"abyss","columns.hoard":["name","size"]}"#).await;
    let (code, answer) = patch(&s, r#"{"theme":"daylight"}"#).await;
    assert_eq!(code, StatusCode::OK);
    let both = json!({"theme": "daylight", "columns.hoard": ["name", "size"]});
    assert_eq!(answer, both);
    assert_eq!(get(&s).await, both);

    patch(&s, r#"{"columns.hoard":null}"#).await;
    assert_eq!(get(&s).await, json!({"theme": "daylight"}));
}

#[tokio::test]
async fn both_routes_want_the_key() {
    let s = st("ui-key");
    let none = HeaderMap::new();
    let r = get_route(State(s.state.clone()), RawQuery(None), none.clone()).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = patch_route(
        State(s.state.clone()),
        RawQuery(None),
        none,
        r#"{"theme":"abyss"}"#.into(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(get(&s).await, json!({}));
}

#[tokio::test]
async fn a_refused_change_leaves_everything_as_it_was() {
    let s = st("ui-refused");
    patch(&s, r#"{"theme":"abyss"}"#).await;

    let long = "a".repeat(65);
    for body in [
        "",
        "[]",
        "\"theme\"",
        r#"{"":1}"#,
        r#"{"Theme":1}"#,
        r#"{"theme":"daylight","a b":1}"#,
        &format!(r#"{{"{long}":1}}"#),
    ] {
        assert_eq!(patch(&s, body).await.0, StatusCode::BAD_REQUEST, "{body}");
    }

    // Each fits by itself; together they do not.
    let half = "x".repeat(MAX_BYTES / 2);
    let (code, _) = patch(&s, &json!({"a": half}).to_string()).await;
    assert_eq!(code, StatusCode::OK);
    let (code, _) = patch(&s, &json!({"b": half}).to_string()).await;
    assert_eq!(code, StatusCode::PAYLOAD_TOO_LARGE);

    assert_eq!(get(&s).await, json!({"theme": "abyss", "a": half}));
}

#[tokio::test]
async fn a_write_the_store_refuses_is_an_error() {
    let s = st("ui-store");
    s.state.store.lock().unwrap().execute_batch_for_tests(
        "CREATE TRIGGER refuse BEFORE INSERT ON app_settings \
         BEGIN SELECT RAISE(ABORT, 'database disk image is malformed'); END;",
    );
    let pages = s.state.ui_settings.subscribe();
    let (code, _) = patch(&s, r#"{"theme":"abyss"}"#).await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!pages.has_changed().unwrap(), "told of a change not saved");
}

#[tokio::test]
async fn damaged_settings_can_be_replaced() {
    let s = st("ui-damaged");
    s.state
        .store
        .lock()
        .unwrap()
        .put_setting(SETTINGS_KEY, "{not json")
        .unwrap();
    assert_eq!(get(&s).await, json!({}));
    patch(&s, r#"{"theme":"abyss"}"#).await;
    assert_eq!(get(&s).await, json!({"theme": "abyss"}));
}

#[tokio::test]
async fn saving_the_same_value_tells_nobody() {
    let s = st("ui-same");
    let mut pages = s.state.ui_settings.subscribe();
    patch(&s, r#"{"theme":"abyss"}"#).await;
    assert!(pages.has_changed().unwrap());
    pages.mark_unchanged();
    patch(&s, r#"{"theme":"abyss"}"#).await;
    assert!(!pages.has_changed().unwrap());
}

/// Through the real router: the stream gives the settings when a page
/// connects, then each change made by another device.
#[tokio::test]
async fn an_open_page_gets_the_settings_and_each_change() {
    let s = st("ui-stream");
    patch(&s, r#"{"theme":"abyss"}"#).await;
    let app = crate::api::router(s.state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    let client = reqwest::Client::new();
    let mut page = client
        .get(format!("{url}/api/events?hydrate=0"))
        .header("x-api-key", KEY)
        .send()
        .await
        .unwrap();
    let mut seen = String::new();
    let mut wait_for = async |wanted: &str| {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !seen.contains(wanted) {
                seen += &String::from_utf8_lossy(&page.chunk().await.unwrap().unwrap());
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never got {wanted}"));
    };
    wait_for(r#"{"data":{"theme":"abyss"},"event":"ui_settings"}"#).await;

    let r = client
        .patch(format!("{url}/api/ui/settings"))
        .header("x-api-key", KEY)
        .body(r#"{"theme":"daylight"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    wait_for(r#"{"data":{"theme":"daylight"},"event":"ui_settings"}"#).await;
    server.abort();
}
