//! A very big folder cannot stall the listing routes: the answer is bounded in
//! size and time, the folder picker is cut at its cap, and the API keeps
//! answering other requests while a listing runs.

use super::testing::*;
use super::*;
use tower::ServiceExt;

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn with_root(tag: &str) -> (TestState, std::path::PathBuf) {
    let base = std::env::temp_dir().join(format!("fslbounds-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("dl");
    std::fs::create_dir_all(&root).unwrap();
    let root = std::fs::canonicalize(&root).unwrap();
    let s = state_from(
        tag,
        &format!(
            "[daemon]\napi_key = \"{KEY}\"\napi_port = 8199\ndownload_roots = ['{}']\n",
            root.display()
        ),
    );
    (s, root)
}

fn fill(dir: &std::path::Path, n: usize, folders: bool) {
    std::fs::create_dir_all(dir).unwrap();
    for i in 0..n {
        let p = dir.join(format!("e{i:06}"));
        if folders {
            std::fs::create_dir(&p).unwrap();
        } else {
            std::fs::File::create(&p).unwrap();
        }
    }
}

async fn get(s: &TestState, uri: &str, key: bool) -> (StatusCode, serde_json::Value) {
    let mut req = axum::http::Request::builder().method("GET").uri(uri);
    if key {
        req = req.header("X-API-Key", KEY);
    }
    let resp = super::router(s.state.clone())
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

fn enc(v: &str) -> String {
    url::form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

/// A folder of 50 000 entries is listed within a bounded answer and time, and
/// the daemon keeps answering another request while it is read. 10 000 on
/// Windows, where making and removing the files takes half a millisecond each.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_very_big_folder_is_listed_bounded_and_the_api_stays_up() {
    let (s, root) = with_root("fsl-50k");
    let big = root.join("big");
    let size = if cfg!(windows) { 10_000 } else { 50_000 };
    fill(&big, size, false);
    let uri = format!("/api/fs/list?path={}", enc(big.to_str().unwrap()));

    let started = std::time::Instant::now();
    let s = std::sync::Arc::new(s);
    let (s2, uri2) = (s.clone(), uri.clone());
    let listing = tokio::spawn(async move { get(&s2, &uri2, true).await });
    // Another request while the listing runs.
    let (code, _) = get(&s, "/health", false).await;
    assert_eq!(code, StatusCode::OK);
    let (code, v) = listing.await.unwrap();
    assert_eq!(code, StatusCode::OK);
    let n = v["entries"].as_array().unwrap().len();
    assert!(n <= crate::fslist::MAX_ENTRIES, "{n} entries");
    assert!(
        n == size || v["truncated"] == true,
        "whole, or marked cut: {n}"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert!(v.to_string().len() < 16 << 20, "a bounded answer");
    let _ = std::fs::remove_dir_all(root.parent().unwrap());
}

/// The folder picker is bounded like the listing: past its cap it answers the
/// first folders and `"truncated": true`; under it, no mark.
#[tokio::test]
async fn the_folder_picker_is_cut_at_its_cap_and_says_so() {
    let (s, root) = with_root("fsl-browse-cap");
    let many = root.join("many");
    fill(&many, crate::fslist::BROWSE_MAX_DIRS + 1, true);
    let (code, v) = get(
        &s,
        &format!("/api/fs/browse?path={}", enc(many.to_str().unwrap())),
        true,
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let n = v["dirs"].as_array().unwrap().len();
    assert!(n <= 10_000, "{n} folders: the picker answer is unbounded");
    assert_eq!(v["truncated"], true);

    let few = root.join("few");
    fill(&few, 3, true);
    let (_, v) = get(
        &s,
        &format!("/api/fs/browse?path={}", enc(few.to_str().unwrap())),
        true,
    )
    .await;
    assert_eq!(v["dirs"].as_array().unwrap().len(), 3);
    assert!(v.get("truncated").is_none());
    let _ = std::fs::remove_dir_all(root.parent().unwrap());
}
