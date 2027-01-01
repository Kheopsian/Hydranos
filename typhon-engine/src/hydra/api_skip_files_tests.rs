//! Files left out as a torrent is added: by a choice sent with it, or by the
//! rules of its category. Through the real router.

use super::testing::*;
use super::*;
use tower::ServiceExt;

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn st(tag: &str) -> TestState {
    state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"))
}

/// `name/{film.mkv,film.nfo,Sample/s.mkv}`, a piece each.
fn pack(name: &str) -> Vec<u8> {
    let mut v = b"d4:infod5:filesl".to_vec();
    for path in ["8:film.mkv", "8:film.nfo", "6:Sample5:s.mkv"] {
        v.extend_from_slice(format!("d6:lengthi16384e4:pathl{path}ee").as_bytes());
    }
    v.extend_from_slice(
        format!(
            "e4:name{}:{name}12:piece lengthi16384e6:pieces60:{}ee",
            name.len(),
            "x".repeat(60)
        )
        .as_bytes(),
    );
    v
}

async fn post(
    s: &TestState,
    uri: &str,
    fields: &[(&str, &str)],
    files: &[&[u8]],
) -> (StatusCode, String) {
    let b = "skipfilesboundary";
    let mut body: Vec<u8> = Vec::new();
    for (k, v) in fields {
        body.extend_from_slice(
            format!("--{b}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .as_bytes(),
        );
    }
    for f in files {
        body.extend_from_slice(
            format!("--{b}\r\nContent-Disposition: form-data; name=\"torrents\"; filename=\"a.torrent\"\r\n\r\n")
                .as_bytes(),
        );
        body.extend_from_slice(f);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{b}--\r\n").as_bytes());
    send(
        s,
        "POST",
        uri,
        &format!("multipart/form-data; boundary={b}"),
        body,
    )
    .await
}

async fn send(
    s: &TestState,
    method: &str,
    uri: &str,
    ct: &str,
    body: Vec<u8>,
) -> (StatusCode, String) {
    let req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", ct)
        .header("X-API-Key", KEY)
        .body(axum::body::Body::from(body))
        .unwrap();
    let resp = super::router(s.state.clone()).oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The priorities of the torrent, by engine.
fn prio(s: &TestState, engine: &str, torrent: &[u8]) -> Option<Vec<u8>> {
    let m = typhon_engine::torrent::metainfo::parse_torrent_bytes(torrent).unwrap();
    let t = s.engines.get(engine)?.manager.get(&m.info_hash)?;
    let o = t.download_order();
    Some((0..3).map(|i| o.file_priority(i)).collect())
}

const UPLOAD: &str = "/api/torrents/upload";

/// ⭐ The choice sent with an add is the torrent's from the start, on the
/// native route and on qBittorrent's; one that cannot be followed adds nothing.
#[tokio::test]
async fn files_are_chosen_as_a_torrent_is_added() {
    let s = st("skip-choice");
    let dir = s.dir.join("data").display().to_string();
    let base = [("save_path", dir.as_str()), ("paused", "true")];
    let with = |more: &[(&'static str, &'static str)]| {
        let mut v: Vec<(&str, &str)> = base.to_vec();
        v.extend_from_slice(more);
        v
    };

    let t = pack("native");
    for (wrong, why) in [
        ("1,0", "two for three files"),
        ("0,0,0", "nothing left"),
        ("1,2,1", "no such priority"),
    ] {
        let f = with(&[("engine", "hoard"), ("file_priorities", wrong)]);
        let (code, body) = post(&s, UPLOAD, &f, &[&t]).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{why}: {body}");
    }
    let f = with(&[("engine", "race"), ("file_priorities", "1,0,1")]);
    let (code, body) = post(&s, UPLOAD, &f, &[&t]).await;
    assert_eq!(
        code,
        StatusCode::BAD_REQUEST,
        "a race skips nothing: {body}"
    );
    let f = with(&[("engine", "hoard"), ("file_priorities", "1,0,7")]);
    let (code, body) = post(&s, UPLOAD, &f, &[&t, &pack("other")]).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "whose files? {body}");
    assert_eq!(prio(&s, "hoard", &t), None, "nothing was added");

    let (code, body) = post(&s, UPLOAD, &f, &[&t]).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(prio(&s, "hoard", &t), Some(vec![1, 0, 7]));

    let t = pack("shim");
    let f = [
        ("savepath", dir.as_str()),
        ("stopped", "true"),
        ("engine", "hoard"),
        ("filePriorities", "0,1,1"),
    ];
    let (code, body) = post(&s, "/api/v2/torrents/add", &f, &[&t]).await;
    assert_eq!((code, body.as_str()), (StatusCode::OK, "Ok."));
    assert_eq!(prio(&s, "hoard", &t), Some(vec![0, 1, 1]));
}

/// ⭐ The rules of a category hold for what is added to it, unless the add
/// says which files it wants, trusts the data, or goes to a race.
#[tokio::test]
async fn a_category_leaves_files_out() {
    let s = st("skip-rules");
    let dir = s.dir.join("lib").display().to_string();
    let json = "application/json";
    let cat = |rules: serde_json::Value| {
        serde_json::json!({"name": "films", "mode": "hoard", "save_path": dir, "skip_files": rules})
            .to_string()
            .into_bytes()
    };
    let (code, _) = send(&s, "POST", "/api/categories", json, cat("*.nfo".into())).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "a list, not a text");
    let rules = serde_json::json!([" *.nfo", "sample", ""]);
    let (code, body) = send(&s, "POST", "/api/categories", json, cat(rules)).await;
    assert!(code.is_success(), "{body}");
    // Kept by a save that says nothing of it.
    let (code, body) = send(
        &s,
        "PUT",
        "/api/categories/films",
        json,
        br#"{"transit":true}"#.to_vec(),
    )
    .await;
    assert!(code.is_success(), "{body}");
    let (_, body) = send(&s, "GET", "/api/categories", json, Vec::new()).await;
    assert!(
        body.contains(r#""skip_files":["*.nfo","sample"]"#),
        "{body}"
    );

    for (name, more, engine, want) in [
        ("ruled", None, "hoard", vec![1, 0, 0]),
        (
            "chosen",
            Some(("file_priorities", "1,1,1")),
            "hoard",
            vec![1; 3],
        ),
        ("trusted", Some(("seed_mode", "true")), "hoard", vec![1; 3]),
        ("raced", Some(("engine", "race")), "race", vec![1; 3]),
    ] {
        let t = pack(name);
        let mut f = vec![("category", "films"), ("paused", "true")];
        f.extend(more);
        let (code, body) = post(&s, UPLOAD, &f, &[&t]).await;
        assert_eq!(code, StatusCode::OK, "{name}: {body}");
        assert_eq!(prio(&s, engine, &t), Some(want), "{name}");
    }

    let (code, _) = send(
        &s,
        "PUT",
        "/api/categories/films",
        json,
        br#"{"skip_files":[]}"#.to_vec(),
    )
    .await;
    assert!(code.is_success());
    let (_, body) = send(&s, "GET", "/api/categories", json, Vec::new()).await;
    assert!(!body.contains("skip_files"), "{body}");
}
