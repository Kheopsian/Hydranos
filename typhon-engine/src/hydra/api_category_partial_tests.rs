//! A category write never resets what it does not name, and a wrong-typed
//! field is refused with the category untouched (it used to be feared that
//! such a write stored defaults and answered success). Native and shim.

use super::testing::*;
use super::*;
use tower::ServiceExt;

const KEY: &str = "0123456789abcdef0123456789abcdef";

async fn send(
    s: &TestState,
    method: &str,
    uri: &str,
    ctype: &str,
    body: String,
) -> (StatusCode, String) {
    let req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("X-API-Key", KEY)
        .header("content-type", ctype)
        .body(axum::body::Body::from(body))
        .unwrap();
    let resp = super::router(s.state.clone()).oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn json(s: &TestState, method: &str, uri: &str, v: serde_json::Value) -> StatusCode {
    send(s, method, uri, "application/json", v.to_string())
        .await
        .0
}

async fn form(s: &TestState, uri: &str, fields: &[(&str, &str)]) -> StatusCode {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish();
    send(s, "POST", uri, "application/x-www-form-urlencoded", body)
        .await
        .0
}

/// The category as stored, minus its path (which the tests move).
fn kept(s: &TestState, name: &str) -> serde_json::Value {
    let mut v = stored_category(&s.state, name).expect("the category is stored");
    v.as_object_mut().unwrap().remove("save_path");
    v
}

fn folder(s: &TestState, name: &str) -> String {
    let d = s.dir.join(name);
    std::fs::create_dir_all(&d).unwrap();
    d.to_string_lossy().into_owned()
}

/// A category with a mode, a spread, a reserve and a seed-only flag, written by
/// the native API.
async fn made(s: &TestState, name: &str) -> serde_json::Value {
    let code = json(
        s,
        "POST",
        "/api/categories",
        serde_json::json!({
            "name": name, "save_path": folder(s, "lib"), "mode": "hoard",
            "spread": "bytes", "reserve_bytes": 123456, "seed_only": true,
        }),
    )
    .await;
    assert_eq!(code, StatusCode::CREATED);
    let v = kept(s, name);
    assert_eq!(v["mode"], "hoard");
    assert_eq!(v["spread"], "bytes");
    assert_eq!(v["reserve_bytes"], 123456);
    assert_eq!(v["seed_only"], true);
    v
}

/// A native PUT that names one field changes that field and nothing else.
#[tokio::test]
async fn a_partial_native_update_keeps_every_other_field() {
    let s = state_from(
        "cat-partial-native",
        &format!("[daemon]\napi_key = \"{KEY}\"\n"),
    );
    let before = made(&s, "films").await;

    let moved = folder(&s, "lib2");
    let code = json(
        &s,
        "PUT",
        "/api/categories/films",
        serde_json::json!({"save_path": moved}),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(kept(&s, "films"), before, "only the path moved");
    assert_eq!(
        stored_category(&s.state, "films").unwrap()["save_path"],
        moved
    );

    // One other field alone, each: the rest stays.
    for patch in [
        serde_json::json!({"mode": "race"}),
        serde_json::json!({"reserve_bytes": 7}),
        serde_json::json!({"seed_only": false}),
    ] {
        let mut want = kept(&s, "films");
        for (k, v) in patch.as_object().unwrap() {
            want[k] = v.clone();
        }
        if want["seed_only"] == false {
            want.as_object_mut().unwrap().remove("seed_only");
        }
        assert_eq!(
            json(&s, "PUT", "/api/categories/films", patch.clone()).await,
            StatusCode::OK
        );
        assert_eq!(kept(&s, "films"), want, "after {patch}");
    }
}

/// A wrong-typed field is a 400 and the category is as it was: nothing is
/// reset to defaults behind a success.
#[tokio::test]
async fn a_wrong_typed_field_is_refused_and_resets_nothing() {
    let s = state_from(
        "cat-wrong-type",
        &format!("[daemon]\napi_key = \"{KEY}\"\n"),
    );
    let before = made(&s, "films").await;
    for bad in [
        serde_json::json!({"targets": "vpn1"}),
        serde_json::json!({"spread": 3}),
        serde_json::json!({"reserve_bytes": "lots"}),
        serde_json::json!({"seed_only": "yes"}),
        serde_json::json!({"mode": "keep"}),
    ] {
        let code = json(&s, "PUT", "/api/categories/films", bad.clone()).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(kept(&s, "films"), before, "{bad} changed the category");
    }
    // Creating again over an existing name is a refusal, not an overwrite.
    let code = json(
        &s,
        "POST",
        "/api/categories",
        serde_json::json!({"name": "films", "save_path": folder(&s, "lib")}),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert_eq!(kept(&s, "films"), before);
}

/// The shim's editCategory moves the path and keeps what else the category
/// carries; createCategory over an existing name is 409 and changes nothing.
#[tokio::test]
async fn the_shim_edit_and_create_keep_what_they_do_not_name() {
    let s = state_from(
        "cat-partial-shim",
        &format!("[daemon]\napi_key = \"{KEY}\"\n"),
    );
    let before = made(&s, "films").await;

    let moved = folder(&s, "lib3");
    let code = form(
        &s,
        "/api/v2/torrents/editCategory",
        &[("category", "films"), ("savePath", &moved)],
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        kept(&s, "films"),
        before,
        "the shim edit moved only the path"
    );
    assert_eq!(
        stored_category(&s.state, "films").unwrap()["save_path"],
        moved
    );

    let code = form(
        &s,
        "/api/v2/torrents/createCategory",
        &[("category", "films"), ("savePath", &folder(&s, "lib4"))],
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert_eq!(kept(&s, "films"), before);
    assert_eq!(
        stored_category(&s.state, "films").unwrap()["save_path"],
        moved
    );
}
