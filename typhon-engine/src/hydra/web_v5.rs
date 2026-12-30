//! Serving the v5 interface at `/v5/`, beside v4's at `/`.
//!
//! The files come from `web-v5/dist`, baked in like v4's. `build.rs` lists
//! them, since Vite names each one after its content.

use axum::extract::Path;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};

/// (path below `/v5/`, content). Empty when the interface was not built.
static FILES: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/web_v5_files.rs"));

/// Tighter than v4's: the page loads nothing from elsewhere, and writes no
/// `style=""` attribute, so everything is limited to this origin. An export
/// goes through a frame, so that the browser writes it to disk as it comes.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
     font-src 'self'; connect-src 'self'; frame-src 'self'; form-action 'self'; base-uri 'self'; \
     object-src 'none'; frame-ancestors 'none'";

const NOT_BUILT: &str = "The v5 interface is not in this build. Run `bun install` then \
     `bun run build` in web-v5/, and build Hydranos again.\n";

/// `/v5` has relative links that would resolve against `/`.
pub async fn to_index() -> Redirect {
    Redirect::permanent("/v5/")
}

pub async fn index() -> Response {
    serve(FILES, "index.html")
}

pub async fn file(Path(path): Path<String>) -> Response {
    serve(FILES, &path)
}

fn serve(files: &[(&str, &'static [u8])], path: &str) -> Response {
    if files.is_empty() {
        return (StatusCode::NOT_FOUND, NOT_BUILT).into_response();
    }
    let Some((_, bytes)) = files.iter().find(|(name, _)| *name == path) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let mut headers = HeaderMap::new();
    let mut set = |name, value| headers.insert(name, HeaderValue::from_static(value));
    set(header::CONTENT_TYPE, mime(path));
    set(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if path.ends_with(".html") {
        set(header::CONTENT_SECURITY_POLICY, POLICY);
        set(header::X_FRAME_OPTIONS, "DENY");
    }
    // The name of a file in assets/ changes with its content, so a copy never
    // goes stale. The page, which names them, is asked for each time.
    set(
        header::CACHE_CONTROL,
        if path.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        },
    );
    (headers, *bytes).into_response()
}

fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILT: &[(&str, &[u8])] = &[
        ("assets/index-abc.js", b"1"),
        ("index.html", b"<!doctype html>"),
    ];

    fn header_of(r: &Response, name: header::HeaderName) -> &str {
        r.headers().get(name).map_or("", |v| v.to_str().unwrap())
    }

    #[test]
    fn the_page_is_locked_down_and_never_cached() {
        let r = serve(BUILT, "index.html");
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(header_of(&r, header::X_FRAME_OPTIONS), "DENY");
        assert_eq!(header_of(&r, header::CACHE_CONTROL), "no-cache");
        let policy = header_of(&r, header::CONTENT_SECURITY_POLICY);
        for wanted in [
            "default-src 'none'",
            "script-src 'self';",
            "connect-src 'self';",
            "frame-src 'self';",
            "form-action 'self';",
            "frame-ancestors 'none'",
        ] {
            assert!(policy.contains(wanted), "lacks {wanted}: {policy}");
        }
        assert!(!policy.contains("unsafe"), "{policy}");
    }

    #[test]
    fn a_hashed_file_is_kept_and_an_unknown_one_is_a_404() {
        let r = serve(BUILT, "assets/index-abc.js");
        assert_eq!(
            header_of(&r, header::CONTENT_TYPE),
            "application/javascript; charset=utf-8"
        );
        assert!(header_of(&r, header::CACHE_CONTROL).contains("immutable"));
        for path in ["assets/index-old.js", "../index.html", ""] {
            assert_eq!(serve(BUILT, path).status(), StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[tokio::test]
    async fn a_build_without_the_interface_says_how_to_make_it() {
        let r = serve(&[], "index.html");
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("bun run build"));
    }

    /// Holds whether or not the interface was built before this test.
    #[test]
    fn every_file_the_page_names_is_baked_in() {
        let Some((_, page)) = FILES.iter().find(|(n, _)| *n == "index.html") else {
            assert!(FILES.is_empty(), "files without a page");
            return;
        };
        let page = std::str::from_utf8(page).unwrap();
        assert!(
            !page.contains("<style") && !page.contains(" style="),
            "{page}"
        );
        let named: Vec<&str> = page
            .split('"')
            .filter_map(|s| s.strip_prefix("./"))
            .collect();
        assert!(named.iter().any(|n| n.ends_with(".js")), "{page}");
        for name in named {
            assert!(FILES.iter().any(|(n, _)| *n == name), "{name} is missing");
        }
    }
}
