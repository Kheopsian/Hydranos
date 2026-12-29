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

fn torrent_bytes(name: &str) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend_from_slice(format!("d6:lengthi16384e4:name{}:{name}", name.len()).as_bytes());
    info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
    let mut piece = [0xCDu8; 20];
    piece[0] = name.as_bytes()[0];
    info.extend_from_slice(&piece);
    info.push(b'e');
    let mut out = Vec::new();
    out.extend_from_slice(b"d4:info");
    out.extend_from_slice(&info);
    out.push(b'e');
    out
}

fn is_held(s: &TestState, bytes: &[u8]) -> bool {
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(bytes).unwrap();
    find_torrent(
        &s.state,
        &typhon_engine::torrent::hex_encode(&meta.info_hash),
    )
    .is_some()
}

async fn call_bytes(
    s: &TestState,
    method: &str,
    uri: &str,
    ctype: &str,
    body: Vec<u8>,
) -> StatusCode {
    let req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("X-API-Key", KEY)
        .header("content-type", ctype)
        .body(axum::body::Body::from(body))
        .unwrap();
    super::router(s.state.clone())
        .oneshot(req)
        .await
        .unwrap()
        .status()
}

fn multipart(fields: &[(&str, &str)], file: &[u8]) -> (String, Vec<u8>) {
    let b = "dlrootsboundary";
    let mut out = Vec::new();
    for (k, v) in fields {
        out.extend_from_slice(
            format!("--{b}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .as_bytes(),
        );
    }
    if !file.is_empty() {
        out.extend_from_slice(
            format!(
                "--{b}\r\nContent-Disposition: form-data; name=\"torrents\"; filename=\"a.torrent\"\r\nContent-Type: application/x-bittorrent\r\n\r\n"
            )
            .as_bytes(),
        );
        out.extend_from_slice(file);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{b}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={b}"), out)
}

/// An add (native by path, native upload, shim file, shim magnet) cannot name
/// a save path outside the roots: nothing is added, so `skip_checking` never
/// vouches for data there. The same adds under a root work.
#[tokio::test]
async fn an_add_cannot_name_a_save_path_outside_the_download_roots() {
    let base = scratch("addroots");
    let (root, outside) = (base.join("downloads"), base.join("elsewhere"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let s = with_root("dlroots-add", &root);
    let out = outside.display().to_string();
    let inside = root.join("films").display().to_string();
    let json = "application/json";

    // Native add from a file (kept under the root: only the save path is judged).
    let (a, b) = (torrent_bytes("a.bin"), torrent_bytes("b.bin"));
    let file = root.join("a.torrent");
    std::fs::write(&file, &a).unwrap();
    let body = |sp: &str| {
        format!(
            r#"{{"torrent_path":"{}","save_path":"{sp}","stopped":true,"seed_mode":true,"category":""}}"#,
            file.display()
        )
    };
    let code = call(&s, "POST", "/api/torrents", json, &body(&out)).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "native add outside");
    assert!(!is_held(&s, &a), "nothing added outside the roots");

    // Native upload.
    let (ct, mp) = multipart(&[("save_path", &out), ("stopped", "true")], &b);
    let code = call_bytes(&s, "POST", "/api/torrents/upload", &ct, mp).await;
    assert!(
        !is_held(&s, &b),
        "upload outside the roots adds nothing ({code})"
    );

    // Shim: a file, and a magnet.
    let c = torrent_bytes("c.bin");
    let (ct, mp) = multipart(&[("savepath", &out), ("skip_checking", "true")], &c);
    let code = call_bytes(&s, "POST", "/api/v2/torrents/add", &ct, mp).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "shim add outside");
    assert!(!is_held(&s, &c), "shim file outside the roots adds nothing");
    let magnet = format!("magnet:?xt=urn:btih:{}", "ab".repeat(20));
    let (ct, mp) = multipart(&[("urls", &magnet), ("savepath", &out)], &[]);
    let code = call_bytes(&s, "POST", "/api/v2/torrents/add", &ct, mp).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "shim magnet outside");

    // Under a root (a folder not made yet too) the same adds are taken.
    let code = call(&s, "POST", "/api/torrents", json, &body(&inside)).await;
    assert_eq!(code, StatusCode::OK, "native add under a root");
    assert!(is_held(&s, &a));
    let (ct, mp) = multipart(&[("savepath", &inside), ("paused", "true")], &c);
    let code = call_bytes(&s, "POST", "/api/v2/torrents/add", &ct, mp).await;
    assert_eq!(code, StatusCode::OK, "shim add under a root");
    assert!(is_held(&s, &c));
    let _ = std::fs::remove_dir_all(&base);
}

/// With no `download_roots`, an add or a move lands in any folder (one no
/// torrent is saved in yet included) except the config folder, the data folder
/// and an engine's state folder, which answer 403 and add nothing, even through
/// a `..` or a link.
#[tokio::test]
async fn without_a_list_an_add_lands_anywhere_but_in_the_daemons_own_folders() {
    let base = scratch("nolist");
    let (conf, data, media) = (base.join("conf"), base.join("data"), base.join("media"));
    for d in [&conf, &data, &media] {
        std::fs::create_dir_all(d).unwrap();
    }
    let mut s = state_from(
        "dlroots-nolist",
        &format!(
            "[daemon]\napi_key = \"{KEY}\"\napi_port = 8199\ndata_dir = '{}'\n",
            data.display()
        ),
    );
    s.state.config_path = conf.join("default.toml");
    let mut roots = (*s.state.boot_roots).clone();
    roots.lenient_saves = false;
    s.state.boot_roots = std::sync::Arc::new(roots);
    let state_dir = s.state.engines.engines()[0].manager.state_dir();
    std::fs::create_dir_all(&state_dir).unwrap();
    let json = "application/json";
    let file = base.join("a.torrent");
    let a = torrent_bytes("a.bin");
    std::fs::write(&file, &a).unwrap();
    let body = |sp: &str| {
        format!(
            r#"{{"torrent_path":"{}","save_path":"{sp}","stopped":true,"seed_mode":true,"category":""}}"#,
            file.display()
        )
    };
    let mut refused = vec![conf.clone(), data.clone(), state_dir.clone()];
    refused.push(conf.join("new"));
    refused.push(media.join("..").join("conf"));
    #[cfg(unix)]
    {
        let link = base.join("to-conf");
        std::os::unix::fs::symlink(&conf, &link).unwrap();
        refused.push(link);
    }
    for d in &refused {
        let b = body(&d.display().to_string());
        let code = call(&s, "POST", "/api/torrents", json, &b).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "add into {}", d.display());
        assert!(!is_held(&s, &a), "nothing added into {}", d.display());
    }
    // A folder nothing is saved in, not made yet: the first add of a new install.
    let fresh = media.join("films").join("new");
    let b = body(&fresh.display().to_string());
    let code = call(&s, "POST", "/api/torrents", json, &b).await;
    assert_eq!(code, StatusCode::OK, "add into a free folder");
    assert!(is_held(&s, &a));
    // A move: to the config folder, then to a free folder.
    let hash = typhon_engine::torrent::hex_encode(
        &typhon_engine::torrent::metainfo::parse_torrent_bytes(&a)
            .unwrap()
            .info_hash,
    );
    let (engine, _) = find_torrent(&s.state, &hash).expect("held");
    let native = format!("/api/{engine}/torrents/{hash}/location");
    let to = |d: &std::path::Path| format!(r#"{{"location":"{}"}}"#, d.display());
    assert_eq!(
        call(&s, "POST", &native, json, &to(&conf)).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(move_jobs(&s), 0);
    assert_eq!(
        call(&s, "POST", &native, json, &to(&media.join("series"))).await,
        StatusCode::ACCEPTED
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// With no `download_roots`, a DESTINATION that holds one of the daemon's own
/// folders (the parent of the config folder, `/`) is refused for an add and for
/// a move: a torrent whose root is named like that folder would write inside it.
/// A sibling folder is allowed, and a listing of the parent still is.
#[tokio::test]
async fn without_a_list_a_destination_that_holds_the_daemons_folders_is_refused() {
    let base = scratch("holds");
    let (conf, media) = (base.join("conf"), base.join("media"));
    std::fs::create_dir_all(&conf).unwrap();
    std::fs::create_dir_all(&media).unwrap();
    let mut s = state_from(
        "dlroots-holds",
        &format!("[daemon]\napi_key = \"{KEY}\"\napi_port = 8199\n"),
    );
    s.state.config_path = conf.join("default.toml");
    let mut roots = (*s.state.boot_roots).clone();
    roots.lenient_saves = false;
    s.state.boot_roots = std::sync::Arc::new(roots);
    let json = "application/json";
    let file = base.join("a.torrent");
    let a = torrent_bytes("a.bin");
    std::fs::write(&file, &a).unwrap();
    let body = |sp: &std::path::Path| {
        format!(
            r#"{{"torrent_path":"{}","save_path":"{}","stopped":true,"seed_mode":true,"category":""}}"#,
            file.display(),
            sp.display()
        )
    };
    let mut holders = vec![base.clone(), std::path::PathBuf::from("/")];
    #[cfg(unix)]
    {
        let link = base
            .parent()
            .unwrap()
            .join(format!("holds-link-{}", std::process::id()));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&base, &link).unwrap();
        holders.push(link);
    }
    for d in &holders {
        let code = call(&s, "POST", "/api/torrents", json, &body(d)).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "add into {}", d.display());
        assert!(!is_held(&s, &a), "nothing added into {}", d.display());
    }
    let code = call(
        &s,
        "POST",
        "/api/torrents",
        json,
        &body(&media.join("films")),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "a sibling folder is allowed");
    let hash = typhon_engine::torrent::hex_encode(
        &typhon_engine::torrent::metainfo::parse_torrent_bytes(&a)
            .unwrap()
            .info_hash,
    );
    let (engine, _) = find_torrent(&s.state, &hash).expect("held");
    let native = format!("/api/{engine}/torrents/{hash}/location");
    let to = |d: &std::path::Path| format!(r#"{{"location":"{}"}}"#, d.display());
    assert_eq!(
        call(&s, "POST", &native, json, &to(&base)).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(move_jobs(&s), 0);
    let uri = format!("/api/fs/list?path={}", base.display());
    assert_eq!(
        call(&s, "GET", &uri, FORM, "").await,
        StatusCode::OK,
        "the listing of the parent is allowed"
    );
    #[cfg(unix)]
    let _ = std::fs::remove_file(holders.last().unwrap());
    let _ = std::fs::remove_dir_all(&base);
}

/// The `.torrent` an add names by path is read only from under a download root,
/// and every other case (outside, missing, not a file) gets the same answer, so
/// the route is no way to ask whether a path exists.
#[tokio::test]
async fn a_torrent_path_is_read_only_from_under_a_download_root() {
    let base = scratch("tpath");
    let (root, outside) = (base.join("downloads"), base.join("elsewhere"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let s = with_root("dlroots-tpath", &root);
    let json = "application/json";
    let bytes = torrent_bytes("t.bin");
    std::fs::write(outside.join("t.torrent"), &bytes).unwrap();
    std::fs::write(outside.join("junk"), b"not a torrent").unwrap();
    std::fs::write(root.join("t.torrent"), &bytes).unwrap();
    let save = root.join("films").display().to_string();
    let add =
        |p: String| format!(r#"{{"torrent_path":"{p}","save_path":"{save}","stopped":true}}"#);

    // A file that exists outside, a file that does not, a folder, a relative path.
    let mut answers = Vec::new();
    for p in [
        outside.join("t.torrent").display().to_string(),
        outside.join("junk").display().to_string(),
        outside.join("missing").display().to_string(),
        outside.display().to_string(),
        "relative/t.torrent".to_string(),
        "/proc/self/environ".to_string(),
    ] {
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/api/torrents")
            .header("X-API-Key", KEY)
            .header("content-type", json)
            .body(axum::body::Body::from(add(p.clone())))
            .unwrap();
        let resp = super::router(s.state.clone()).oneshot(req).await.unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = String::from_utf8_lossy(&body).replace(&p, "<p>");
        answers.push((status, body));
    }
    for (status, body) in &answers {
        assert_eq!(*status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body, &answers[0].1, "one answer for every refusal");
    }
    assert!(!is_held(&s, &bytes), "nothing added from outside the roots");

    // Under a root it is read and added.
    let code = call(
        &s,
        "POST",
        "/api/torrents",
        json,
        &add(root.join("t.torrent").display().to_string()),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert!(is_held(&s, &bytes));
    let _ = std::fs::remove_dir_all(&base);
}

/// `GET /api/fs/browse` (the save-path picker) lists folders only under a
/// download root, and answers every other path the same way.
#[tokio::test]
async fn the_folder_picker_lists_only_under_a_download_root() {
    let base = scratch("browse");
    let (root, outside) = (base.join("downloads"), base.join("elsewhere"));
    std::fs::create_dir_all(root.join("films")).unwrap();
    std::fs::create_dir_all(root.join("series")).unwrap();
    std::fs::create_dir_all(outside.join("private-name")).unwrap();
    let s = with_root("dlroots-browse", &root);

    let browse = |path: String| {
        let uri = format!("/api/fs/browse?path={path}");
        let s = &s;
        async move {
            let req = axum::http::Request::builder()
                .method("GET")
                .uri(uri)
                .header("X-API-Key", KEY)
                .body(axum::body::Body::empty())
                .unwrap();
            let resp = super::router(s.state.clone()).oneshot(req).await.unwrap();
            let status = resp.status();
            let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&body).into_owned())
        }
    };

    let (code, body) = browse(root.display().to_string()).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert!(body.contains("films") && body.contains("series"), "{body}");

    let (code, body) = browse(root.join("missing").display().to_string()).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{body}");

    let mut refused = Vec::new();
    for p in [
        outside.display().to_string(),
        outside.join("missing").display().to_string(),
        format!("{}/../elsewhere", root.display()),
        "/".to_string(),
    ] {
        let (code, body) = browse(p.clone()).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{p}: {body}");
        assert!(!body.contains("private-name"), "{body}");
        refused.push(body);
    }
    assert!(
        refused.windows(2).all(|w| w[0] == w[1]),
        "one answer: {refused:?}"
    );
    let _ = std::fs::remove_dir_all(&base);
}

fn move_jobs(s: &TestState) -> usize {
    s.state
        .store
        .lock()
        .unwrap()
        .list_jobs(100)
        .unwrap()
        .iter()
        .filter(|j| j.kind == "move_data")
        .count()
}

/// A move (native "location" and the shim's `setLocation`) cannot take a
/// torrent's data outside the download roots, with one 403 for every reason;
/// under a root the same move is queued.
#[tokio::test]
async fn a_location_move_cannot_leave_the_download_roots() {
    let base = scratch("setloc");
    let (root, outside) = (base.join("downloads"), base.join("elsewhere"));
    let from = root.join("films");
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let s = with_root("dlroots-setloc", &root);
    let bytes = torrent_bytes("m.bin");
    std::fs::write(from.join("m.bin"), vec![0u8; 16384]).unwrap();
    let hash = add_torrent_bytes(
        &s.state,
        &bytes,
        "",
        &from.display().to_string(),
        "",
        true,
        true,
        "hoard",
    )
    .expect("add under the root")
    .0;
    let json = "application/json";
    let native = format!("/api/hoard/torrents/{hash}/location");
    let body = |p: &std::path::Path| format!(r#"{{"location":"{}"}}"#, p.display());

    // Native: an existing folder outside, and one that does not exist.
    let mut answers = Vec::new();
    for p in [outside.clone(), outside.join("missing")] {
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(&native)
            .header("X-API-Key", KEY)
            .header("content-type", json)
            .body(axum::body::Body::from(body(&p)))
            .unwrap();
        let resp = super::router(s.state.clone()).oneshot(req).await.unwrap();
        let status = resp.status();
        let text = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        answers.push((p, status, String::from_utf8_lossy(&text).into_owned()));
    }
    for (p, status, text) in &answers {
        assert_eq!(
            *status,
            StatusCode::FORBIDDEN,
            "native move to {p:?}: {text}"
        );
    }
    assert_eq!(
        answers[0]
            .2
            .replace(&answers[0].0.display().to_string(), "<p>"),
        answers[1]
            .2
            .replace(&answers[1].0.display().to_string(), "<p>"),
        "one answer for every refusal"
    );
    assert_eq!(move_jobs(&s), 0, "no move queued outside the roots");

    // Shim.
    let form = format!("hashes={hash}&location={}", outside.display());
    let code = call(&s, "POST", "/api/v2/torrents/setLocation", FORM, &form).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "shim setLocation outside");
    assert_eq!(
        move_jobs(&s),
        0,
        "no move queued by the shim outside the roots"
    );

    // Under a root the same move is queued.
    let inside = root.join("series");
    let code = call(&s, "POST", &native, json, &body(&inside)).await;
    assert_eq!(code, StatusCode::ACCEPTED, "native move under a root");
    assert_eq!(move_jobs(&s), 1);
    let _ = std::fs::remove_dir_all(&base);
}

/// A category stored before the roots existed (so kept) can name a folder
/// outside them. Neither an add into it nor a move to it (what a graduation
/// does too: it moves to the target category's folder) may land a torrent
/// there.
#[tokio::test]
async fn a_stored_category_outside_the_roots_receives_no_torrent() {
    let base = scratch("legacycat");
    let (root, outside) = (base.join("downloads"), base.join("elsewhere"));
    let from = root.join("films");
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let s = with_root("dlroots-legacycat", &root);
    // Written the way an older version stored it, past the roots check.
    put_category(&s.state, "legacy", "hoard", &outside.display().to_string());
    let json = "application/json";

    // An add that names the category and no save path.
    let a = torrent_bytes("a.bin");
    let file = root.join("a.torrent");
    std::fs::write(&file, &a).unwrap();
    let add = format!(
        r#"{{"torrent_path":"{}","category":"legacy","stopped":true,"seed_mode":true}}"#,
        file.display()
    );
    let code = call(&s, "POST", "/api/torrents", json, &add).await;
    assert!(
        !is_held(&s, &a),
        "added into a category outside the roots ({code})"
    );
    assert_ne!(code, StatusCode::OK);

    // A move to the category of a torrent held under the root.
    let b = torrent_bytes("b.bin");
    std::fs::write(from.join("b.bin"), vec![0u8; 16384]).unwrap();
    let hash = add_torrent_bytes(
        &s.state,
        &b,
        "",
        &from.display().to_string(),
        "",
        true,
        true,
        "hoard",
    )
    .expect("add under the root")
    .0;
    let uri = format!("/api/hoard/torrents/{hash}/category");
    let body = r#"{"category":"legacy","move_files":true}"#;
    let code = call(&s, "POST", &uri, json, body).await;
    assert_eq!(
        code,
        StatusCode::FORBIDDEN,
        "category move outside the roots"
    );
    assert_eq!(move_jobs(&s), 0, "no move queued");
    let _ = std::fs::remove_dir_all(&base);
}

/// Every way a client's folder can get into the engines' save path table has
/// to refuse a folder outside the listed roots, so a torrent can never be put
/// somewhere a request chose. With a list there is nothing for a request to
/// widen: the folder asked stays refused after each attempt. Each path below
/// is tried with an arbitrary folder and the folder is shown to be as
/// unallowed as before.
#[tokio::test]
async fn no_client_path_widens_the_listed_download_roots() {
    let base = scratch("immut");
    let (root, outside) = (base.join("library"), base.join("arbitrary"));
    let from = root.join("films");
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let s = with_root("dlroots-immut", &root);
    let json = "application/json";
    let out = outside.display().to_string();

    // A torrent the daemon already holds, under the root.
    let held = torrent_bytes("held.bin");
    std::fs::write(from.join("held.bin"), vec![0u8; 16384]).unwrap();
    let hash = add_torrent_bytes(
        &s.state,
        &held,
        "",
        &from.display().to_string(),
        "",
        true,
        true,
        "hoard",
    )
    .expect("seed torrent")
    .0;
    // A category stored before the check existed.
    put_category(&s.state, "legacy", "hoard", &out);

    let unallowed = |s: &TestState| crate::pathroots::confine_save_path(&s.state, &out).is_err();
    assert!(unallowed(&s), "the folder starts outside the rule");

    // Adds: an explicit folder, and a stored category's folder.
    for (i, cat, sp) in [(0, "", out.as_str()), (1, "legacy", "")] {
        let bytes = torrent_bytes(&format!("add{i}.bin"));
        let file = root.join(format!("add{i}.torrent"));
        std::fs::write(&file, &bytes).unwrap();
        let body = format!(
            r#"{{"torrent_path":"{}","save_path":"{sp}","category":"{cat}","stopped":true,"seed_mode":true}}"#,
            file.display()
        );
        let code = call(&s, "POST", "/api/torrents", json, &body).await;
        assert!(!is_held(&s, &bytes), "add {i} outside the rule ({code})");
        assert!(unallowed(&s), "add {i} widened the rule");
    }
    // Moves: native location, shim setLocation, a move to a stored category.
    let loc = format!(r#"{{"location":"{out}"}}"#);
    let native = format!("/api/hoard/torrents/{hash}/location");
    assert_eq!(
        call(&s, "POST", &native, json, &loc).await,
        StatusCode::FORBIDDEN
    );
    let form = format!("hashes={hash}&location={out}");
    assert_eq!(
        call(&s, "POST", "/api/v2/torrents/setLocation", FORM, &form).await,
        StatusCode::FORBIDDEN
    );
    let cat = r#"{"category":"legacy","move_files":true}"#;
    let uri = format!("/api/hoard/torrents/{hash}/category");
    assert_eq!(
        call(&s, "POST", &uri, json, cat).await,
        StatusCode::FORBIDDEN
    );
    // The jobs themselves (the worker's graduation, a queued move).
    assert!(
        crate::jobsrun::queue_move(&s.state, &hash, "n", "hoard", "", &out, false, 1).is_none()
    );
    assert!(crate::jobsrun::queue_graduation_allowing(
        &s.state, &hash, "n", "hoard", "race", "legacy", &out, false, 1
    )
    .is_none());
    assert_eq!(move_jobs(&s), 0);
    assert!(unallowed(&s), "a request widened the rule");

    // The roots still serve what they cover: a new folder below them.
    let inside = from.join("series").display().to_string();
    let loc = format!(r#"{{"location":"{inside}"}}"#);
    assert_eq!(
        call(&s, "POST", &native, json, &loc).await,
        StatusCode::ACCEPTED
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// A torrent pulled from a node (`POST /api/nodes/:name/fetch`) is placed by
/// this node's own category, through the same add funnel: what the node says
/// (its answers can be forged, the control plane is plain HTTP) never names a
/// folder, even when it offers a `save_path` of its own.
#[tokio::test]
async fn a_torrent_pulled_from_a_node_lands_only_where_this_node_allows() {
    use axum::routing::get;
    let base = scratch("nodepull");
    let (root, outside) = (base.join("library"), base.join("arbitrary"));
    let from = root.join("films");
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let s = with_root("dlroots-nodepull", &root);
    // A torrent held under the root.
    add_torrent_bytes(
        &s.state,
        &torrent_bytes("held.bin"),
        "",
        &from.display().to_string(),
        "",
        true,
        true,
        "hoard",
    )
    .expect("seed torrent");
    put_category(&s.state, "legacy", "hoard", &outside.display().to_string());
    put_category(&s.state, "films", "hoard", &from.display().to_string());

    // The node: a metainfo, and an engine list that also offers a save path.
    let blob = torrent_bytes("pulled.bin");
    let offered = outside.display().to_string();
    let app = axum::Router::new()
        .route(
            "/api/torrents/:hash/torrent",
            get({
                let blob = blob.clone();
                move || {
                    let blob = blob.clone();
                    async move { blob }
                }
            }),
        )
        .route(
            "/api/engines",
            get(move || {
                let offered = offered.clone();
                async move {
                    axum::Json(serde_json::json!([
                        {"id": "hoard", "listen_port": 9, "save_path": offered}
                    ]))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    s.state
        .store
        .lock()
        .unwrap()
        .put_node(&crate::store::Node {
            name: "far".into(),
            url,
            api_key: "k".into(),
            enabled: true,
            added_at: 0,
            fingerprint: String::new(),
        })
        .unwrap();

    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&blob).unwrap();
    let hash = typhon_engine::torrent::hex_encode(&meta.info_hash);
    let pull = |cat: &str| {
        format!(
            r#"{{"info_hash":"{hash}","engine":"hoard","from_engine":"hoard","category":"{cat}"}}"#
        )
    };
    let code = call(
        &s,
        "POST",
        "/api/nodes/far/fetch",
        "application/json",
        &pull("legacy"),
    )
    .await;
    assert!(
        !is_held(&s, &blob),
        "pulled into a folder outside the rule ({code})"
    );
    assert!(crate::pathroots::confine_save_path(&s.state, &outside.display().to_string()).is_err());

    let code = call(
        &s,
        "POST",
        "/api/nodes/far/fetch",
        "application/json",
        &pull("films"),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "pulled into an allowed category");
    assert!(is_held(&s, &blob));
    let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&blob).unwrap();
    let (_, t) = find_torrent(
        &s.state,
        &typhon_engine::torrent::hex_encode(&meta.info_hash),
    )
    .unwrap();
    assert_eq!(
        *t.save_path.read(),
        from,
        "the node's offered save_path is never used"
    );
    let _ = std::fs::remove_dir_all(&base);
}
