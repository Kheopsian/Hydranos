//! The qBittorrent add as Sonarr and Radarr send it: a magnet in `urls`, as a
//! urlencoded form or as multipart; and the 400s of that route, which said
//! nothing in the log.

use super::testing::*;
use super::*;
use tower::ServiceExt;

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn st(tag: &str) -> TestState {
    state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n"))
}

/// A made-up magnet: no tracker, nothing a swarm knows.
fn fake_magnet(byte: &str) -> String {
    format!("magnet:?xt=urn:btih:{}&dn=x", byte.repeat(20))
}

async fn add_raw(s: &TestState, ctype: &str, body: Vec<u8>) -> (StatusCode, String) {
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/v2/torrents/add")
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

fn form_body(fields: &[(&str, &str)]) -> Vec<u8> {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish()
        .into_bytes()
}

fn multipart_body(fields: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (k, v) in fields {
        out.extend_from_slice(
            format!(
                "--qaddboundary\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"
            )
            .as_bytes(),
        );
    }
    out.extend_from_slice(b"--qaddboundary--\r\n");
    out
}

const MULTIPART: &str = "multipart/form-data; boundary=qaddboundary";
const FORM: &str = "application/x-www-form-urlencoded";

fn held_magnet(s: &TestState, hash: &str) -> bool {
    s.state
        .store
        .lock()
        .unwrap()
        .magnet(hash)
        .unwrap()
        .is_some()
}

fn save_dir(s: &TestState) -> String {
    let d = s.dir.join("data");
    std::fs::create_dir_all(&d).unwrap();
    d.to_string_lossy().into_owned()
}

/// Sonarr v4 adds a magnet with form parameters: with no file in the request
/// its HTTP client sends `application/x-www-form-urlencoded`, not multipart.
/// That was a 400 before the handler ran, and the log said nothing.
#[tokio::test]
async fn a_magnet_sent_as_a_urlencoded_form_is_added_like_a_multipart_one() {
    let s = st("qadd-form");
    let sp = save_dir(&s);
    let (a, b, c) = (fake_magnet("ab"), fake_magnet("cd"), fake_magnet("ef"));

    let (code, text) = add_raw(
        &s,
        FORM,
        form_body(&[
            ("urls", &a),
            ("category", ""),
            ("savepath", &sp),
            ("paused", "false"),
            ("sequentialDownload", "false"),
        ]),
    )
    .await;
    assert_eq!((code, text.as_str()), (StatusCode::OK, "Ok."), "form add");
    assert!(held_magnet(&s, &"ab".repeat(20)), "the form magnet is held");

    let (code, text) = add_raw(
        &s,
        MULTIPART,
        multipart_body(&[
            ("urls", &b),
            ("category", ""),
            ("savepath", &sp),
            ("paused", "false"),
        ]),
    )
    .await;
    assert_eq!(
        (code, text.as_str()),
        (StatusCode::OK, "Ok."),
        "multipart add"
    );
    assert!(held_magnet(&s, &"cd".repeat(20)));

    // The charset a client may append to the content type.
    let (code, _) = add_raw(
        &s,
        "application/x-www-form-urlencoded; charset=UTF-8",
        form_body(&[("urls", &c), ("savepath", &sp)]),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "form with a charset");
    assert!(held_magnet(&s, &"ef".repeat(20)));

    // A form with no link and no file is still the qBittorrent 400.
    let (code, text) = add_raw(&s, FORM, form_body(&[("category", "x")])).await;
    assert_eq!(
        (code, text.as_str()),
        (StatusCode::BAD_REQUEST, "Bad request")
    );
}

#[derive(Clone, Default)]
struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for Captured {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Captured {
        self.clone()
    }
}

/// Every 400 of the add route is logged with its reason and the names of the
/// fields received, never their values (a link can carry a passkey). Run alone
/// in a child process: `tracing` caches per call site whether anyone listens.
#[test]
fn a_refused_qbit_add_says_why_in_the_log_with_field_names_only() {
    const NAME: &str =
        "api::api_qbit_add_tests::a_refused_qbit_add_says_why_in_the_log_with_field_names_only";
    if std::env::var_os("TYPHON_LOG_CHILD").is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env("TYPHON_LOG_CHILD", "1")
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        return;
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let s = st("qadd-log");
        let out = Captured::default();
        let sub = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(out.clone())
            .finish();
        let _g = tracing::subscriber::set_default(sub);

        // No link, no file: the branch that said nothing.
        let (code, _) = add_raw(
            &s,
            FORM,
            form_body(&[("category", "SECRETCAT"), ("savepath", "SECRETPATH")]),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        // A multipart body cut short: the other branch that said nothing
        // (a log line was already there, with no field names).
        let mut cut = multipart_body(&[("category", "SECRETCAT")]);
        cut.truncate(cut.len() - 22);
        let (code, _) = add_raw(&s, MULTIPART, cut).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        // A body that is neither form nor multipart.
        let (code, _) = add_raw(&s, "application/json", b"{\"urls\":\"SECRETURL\"}".to_vec()).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);

        let text = String::from_utf8_lossy(&out.0.lock().unwrap()).into_owned();
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("qbit add refused"))
            .collect();
        assert_eq!(lines.len(), 3, "one warn per refusal: {text}");
        assert!(lines.iter().all(|l| l.contains("WARN")), "{text}");
        assert!(
            lines[0].contains("category") && lines[0].contains("savepath"),
            "{}",
            lines[0]
        );
        assert!(lines[2].contains("application/json"), "{}", lines[2]);
        assert!(
            !text.contains("SECRET"),
            "values never reach the log: {text}"
        );
    });
}
