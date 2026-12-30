use super::*;
use crate::api::testing::{body_json, keyed, state_from, TestState};
use futures::{Stream, StreamExt};
use serde_json::json;
use tower::ServiceExt;

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn st(tag: &str) -> TestState {
    state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"))
}

async fn patch(s: &TestState, body: &str) -> (StatusCode, Value) {
    let r = patch_route(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        Ok(body.to_string()),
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

/// Two devices saving at the same moment: neither undoes the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn changes_made_at_once_are_all_kept() {
    let s = st("ui-at-once");
    let changes = (0..200).map(|i| {
        let state = s.state.clone();
        let body = format!(r#"{{"k{i}":{i}}}"#);
        tokio::spawn(async move {
            patch_route(State(state), RawQuery(None), keyed(KEY), Ok(body)).await
        })
    });
    for r in futures::future::join_all(changes).await {
        assert_eq!(r.unwrap().status(), StatusCode::OK);
    }
    let all: Map<String, Value> = (0..200).map(|i| (format!("k{i}"), json!(i))).collect();
    assert_eq!(get(&s).await, Value::Object(all));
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
        Ok(r#"{"theme":"abyss"}"#.into()),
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

/// Through the real router: a body over the limit gets the answer of settings
/// over the limit, and is not read to its end.
#[tokio::test]
async fn a_body_over_the_limit_is_refused_like_settings_over_it() {
    const CHUNK: usize = 16 * 1024;
    let s = st("ui-body");
    for chunks in [MAX_BYTES / CHUNK + 1, 1024] {
        let taken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = taken.clone();
        let body = futures::stream::iter(0..chunks).map(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            Ok::<_, std::convert::Infallible>(vec![b' '; CHUNK])
        });
        let ask = axum::http::Request::patch("/api/ui/settings")
            .header("x-api-key", KEY)
            .body(axum::body::Body::from_stream(body))
            .unwrap();
        let r = crate::api::router(s.state.clone())
            .oneshot(ask)
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let wanted = format!("the settings would take more than {MAX_BYTES} bytes");
        assert_eq!(body_json(r).await, json!({"error": wanted}));
        assert_eq!(taken.load(Ordering::Relaxed), MAX_BYTES / CHUNK + 1);
    }
    assert_eq!(get(&s).await, json!({}));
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

/// The live stream of a page, through the real router.
async fn open_page(s: &TestState) -> impl Stream<Item = String> + Unpin + Send + 'static {
    let ask = axum::http::Request::get("/api/events?hydrate=0")
        .header("x-api-key", KEY)
        .body(axum::body::Body::empty())
        .unwrap();
    let r = crate::api::router(s.state.clone())
        .oneshot(ask)
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    r.into_body()
        .into_data_stream()
        .map(|chunk| String::from_utf8_lossy(&chunk.unwrap()).into_owned())
}

/// A change made while a page connects is not missed: the page listens before
/// it reads. The read is held here, and the page is listening all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_listens_before_it_reads() {
    let s = st("ui-listen");
    let mut page = open_page(&s).await;
    // The two frames sent before the settings.
    page.next().await.unwrap();
    page.next().await.unwrap();
    assert_eq!(s.state.ui_settings.receiver_count(), 0);

    let state = s.state.clone();
    let listening = tokio::task::spawn_blocking(move || {
        let _held = state.store.read().unwrap();
        let next = tokio::spawn(async move { page.next().await });
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while state.ui_settings.receiver_count() == 0 && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let listening = state.ui_settings.receiver_count();
        assert!(!next.is_finished(), "the read was not held");
        listening
    });
    assert_eq!(listening.await.unwrap(), 1);
}

/// Settings the store could not give, when a page connects or after a change,
/// are sent once it can, with no other change to wake the page.
#[tokio::test]
async fn an_unreadable_store_only_delays_the_settings() {
    async fn until(page: &mut (impl Stream<Item = String> + Unpin), wanted: &str, times: usize) {
        let mut seen = String::new();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while seen.matches(wanted).count() < times {
                seen += &page.next().await.unwrap();
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never got {wanted}"));
    }
    let s = st("ui-unreadable");
    let store = |sql: &str| {
        s.state.store.lock().unwrap().execute_batch_for_tests(sql);
    };
    let breaks = "INSERT OR REPLACE INTO app_settings (key, value) VALUES ('ui_settings', x'ff');";

    store(breaks);
    let mut page = open_page(&s).await;
    // Past the read made on connecting, and one of the live loop.
    until(&mut page, "status_snapshot", 3).await;
    store(r#"UPDATE app_settings SET value = '{"theme":"abyss"}' WHERE key = 'ui_settings';"#);
    let frame = r#"{"data":{"theme":"abyss"},"event":"ui_settings"}"#;
    until(&mut page, frame, 1).await;

    store(breaks);
    s.state.ui_settings.send_replace(());
    until(&mut page, "status_snapshot", 2).await;
    store(r#"UPDATE app_settings SET value = '{"theme":"daylight"}' WHERE key = 'ui_settings';"#);
    let frame = r#"{"data":{"theme":"daylight"},"event":"ui_settings"}"#;
    until(&mut page, frame, 1).await;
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
