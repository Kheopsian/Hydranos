//! The download roots (`[daemon] download_roots`): the one list a path named
//! through the API is judged against, and that no route can change.

use super::testing::*;
use super::*;
use tower::ServiceExt;

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn scratch(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("dlroots-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::canonicalize(&d).unwrap()
}

/// A daemon whose only download root is `root`.
fn with_root(tag: &str, root: &std::path::Path) -> TestState {
    state_from(
        tag,
        &format!(
            "[daemon]\napi_key = \"{KEY}\"\napi_port = 8199\ndownload_roots = ['{}']\n",
            root.display()
        ),
    )
}

async fn call(s: &TestState, method: &str, uri: &str, ctype: &str, body: &str) -> StatusCode {
    let req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("X-API-Key", KEY)
        .header("content-type", ctype)
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    super::router(s.state.clone())
        .oneshot(req)
        .await
        .unwrap()
        .status()
}

const FORM: &str = "application/x-www-form-urlencoded";

/// A category (shim or native) and `setPreferences` cannot name a folder outside
/// the roots, so they cannot make one listable; inside the roots they work.
#[tokio::test]
async fn a_category_or_a_preference_cannot_widen_the_download_roots() {
    let base = scratch("widen");
    let (root, outside) = (base.join("downloads"), base.join("elsewhere"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(outside.join("secret-name")).unwrap();
    let s = with_root("dlroots-widen", &root);
    let out = outside.display().to_string();

    let shim = call(
        &s,
        "POST",
        "/api/v2/torrents/createCategory",
        FORM,
        &format!("category=x&savePath={out}"),
    )
    .await;
    assert_eq!(shim, StatusCode::FORBIDDEN, "shim createCategory");
    let edit = call(
        &s,
        "POST",
        "/api/v2/torrents/editCategory",
        FORM,
        &format!("category=x&savePath={out}"),
    )
    .await;
    assert_eq!(edit, StatusCode::FORBIDDEN, "shim editCategory");
    let native = call(
        &s,
        "POST",
        "/api/categories",
        "application/json",
        &format!(r#"{{"name":"y","save_path":"{out}","mode":"hoard"}}"#),
    )
    .await;
    assert_eq!(native, StatusCode::FORBIDDEN, "native category");
    let prefs = call(
        &s,
        "POST",
        "/api/v2/app/setPreferences",
        FORM,
        &format!("json=%7B%22save_path%22%3A%22{out}%22%7D"),
    )
    .await;
    assert_eq!(prefs, StatusCode::FORBIDDEN, "setPreferences");

    // None of it made the folder listable, and no category was left behind.
    let listing = call(
        &s,
        "GET",
        &format!("/api/v2/app/getDirectoryContent?dirPath={out}"),
        FORM,
        "",
    )
    .await;
    assert_eq!(listing, StatusCode::FORBIDDEN, "listing outside the roots");
    assert!(category_names(&s.state).is_empty(), "no category written");

    // Under a root a category is made, a folder that does not exist yet too.
    let inside = call(
        &s,
        "POST",
        "/api/v2/torrents/createCategory",
        FORM,
        &format!("category=films&savePath={}/films", root.display()),
    )
    .await;
    assert_eq!(inside, StatusCode::OK, "category under a root");
    assert_eq!(category_names(&s.state), ["films"]);
    let _ = std::fs::remove_dir_all(&base);
}

/// No route writes `[daemon] download_roots`, and a settings reset keeps it.
#[tokio::test]
async fn no_route_writes_the_download_roots() {
    let base = scratch("cfgroots");
    let s = with_root("dlroots-cfg", &base);
    let before = std::fs::read_to_string(&s.config_path).unwrap();
    let body = r#"{"changes":[{"section":"daemon","key":"download_roots","value":["/"]}]}"#;
    let resp = post_settings(
        State(s.state.clone()),
        RawQuery(None),
        keyed(KEY),
        body.to_string(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(std::fs::read_to_string(&s.config_path).unwrap(), before);

    let resp = post_settings_reset(State(s.state.clone()), RawQuery(None), keyed(KEY)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let doc: toml::Value =
        toml::from_str(&std::fs::read_to_string(&s.config_path).unwrap()).unwrap();
    let roots: Vec<&str> = doc["daemon"]["download_roots"]
        .as_array()
        .expect("kept by the reset")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(roots, [base.display().to_string()]);
    let _ = std::fs::remove_dir_all(&base);
}
