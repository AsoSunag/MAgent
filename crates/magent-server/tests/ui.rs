//! Week 6, design decision 13: the board serves the web UI at `/ui` from
//! files embedded in the binary, under a strict Content Security Policy.
//! The build has no inline script or style, so the policy needs no
//! `unsafe-inline`. A binary built without the UI says how to build it.

mod common;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::repo;
use http_body_util::BodyExt;
use magent_server::{App, Config, FakeClock, UI_CSP, router, ui_asset, ui_built};
use tempfile::TempDir;
use time::OffsetDateTime;
use tower::ServiceExt;

async fn board() -> (Router, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies: repo("policies"),
        pools: None,
    };
    let app = App::open(&config, clock).await.unwrap();
    (router(app), dir)
}

async fn get(router: &Router, path: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
    let response = router
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, body.to_vec())
}

fn header(headers: &HeaderMap, name: header::HeaderName) -> &str {
    headers
        .get(name)
        .map(|v| v.to_str().unwrap())
        .unwrap_or_default()
}

#[test]
fn the_policy_allows_nothing_inline_and_nothing_from_elsewhere() {
    for directive in [
        "default-src 'none'",
        "script-src 'self'",
        "style-src 'self'",
        "connect-src 'self'",
        "frame-ancestors 'none'",
        "base-uri 'none'",
    ] {
        assert!(UI_CSP.contains(directive), "{directive} missing: {UI_CSP}");
    }
    for loose in [
        "unsafe-inline",
        "unsafe-eval",
        "*",
        "http:",
        "https:",
        "data:",
    ] {
        assert!(!UI_CSP.contains(loose), "{loose} in {UI_CSP}");
    }
}

#[tokio::test]
async fn ui_redirects_to_its_trailing_slash() {
    let (router, _dir) = board().await;
    let (status, headers, _) = get(&router, "/ui").await;
    assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(header(&headers, header::LOCATION), "/ui/");
}

#[tokio::test]
async fn every_ui_answer_carries_the_policy_and_needs_no_token() {
    let (router, _dir) = board().await;
    for path in ["/ui/", "/ui/no-such-file.js"] {
        let (status, headers, _) = get(&router, path).await;
        assert_ne!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(
            header(&headers, header::CONTENT_SECURITY_POLICY),
            UI_CSP,
            "{path}"
        );
        assert_eq!(
            header(&headers, header::X_CONTENT_TYPE_OPTIONS),
            "nosniff",
            "{path}"
        );
        assert_eq!(header(&headers, header::X_FRAME_OPTIONS), "DENY", "{path}");
        assert_eq!(
            header(&headers, header::REFERRER_POLICY),
            "no-referrer",
            "{path}"
        );
    }
    let (status, _, _) = get(&router, "/ui/no-such-file.js").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The API is unchanged: its reads still need a token.
    let (status, _, _) = get(&router, "/tasks").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_index_is_served_with_its_assets_and_no_inline_code() {
    let (router, _dir) = board().await;
    let (status, headers, body) = get(&router, "/ui/").await;
    let html = String::from_utf8(body).unwrap();
    assert_eq!(
        header(&headers, header::CONTENT_TYPE),
        "text/html; charset=utf-8"
    );
    if !ui_built() {
        // `cargo test` without `npm run build` in web/ first: the page says
        // how to build the UI, and CI builds it before the Rust tests.
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(html.contains("npm run build"), "{html}");
        return;
    }
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header(&headers, header::CACHE_CONTROL), "no-cache");

    // Every script is a file on the board: none has a body, so the policy
    // needs no 'unsafe-inline'. No inline style attribute or handler either.
    let lower = html.to_ascii_lowercase();
    let mut scripts = 0;
    for (at, _) in lower.match_indices("<script") {
        scripts += 1;
        let tag_end = at + lower[at..].find('>').unwrap();
        assert!(
            lower[at..tag_end].contains(" src=\"/ui/"),
            "inline script in {html}"
        );
        assert!(
            lower[tag_end + 1..].starts_with("</script>"),
            "a script with a body in {html}"
        );
    }
    assert!(scripts >= 1, "no script in {html}");
    assert!(!lower.contains(" style="), "inline style in {html}");
    assert!(!lower.contains("<style"), "a style element in {html}");
    let handler = lower.match_indices(" on").any(|(at, _)| {
        let name: String = lower[at + 3..]
            .chars()
            .take_while(char::is_ascii_alphabetic)
            .collect();
        !name.is_empty() && lower[at + 3 + name.len()..].trim_start().starts_with('=')
    });
    assert!(!handler, "an inline handler in {html}");

    // Each file the index names is served from the binary, cached for good,
    // with its own type.
    let mut named = 0;
    for (at, _) in html.match_indices("/ui/assets/") {
        let rest = &html[at..];
        let path = &rest[..rest.find('"').unwrap()];
        named += 1;
        let (status, headers, body) = get(&router, path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(!body.is_empty(), "{path}");
        assert_eq!(
            header(&headers, header::CACHE_CONTROL),
            "public, max-age=31536000, immutable"
        );
        let expected = if path.ends_with(".js") {
            "text/javascript; charset=utf-8"
        } else if path.ends_with(".css") {
            "text/css; charset=utf-8"
        } else {
            header(&headers, header::CONTENT_TYPE)
        };
        assert_eq!(header(&headers, header::CONTENT_TYPE), expected, "{path}");
        assert_eq!(
            ui_asset(path.trim_start_matches("/ui/")).map(|(_, b)| b.len()),
            Some(body.len())
        );
    }
    assert!(named >= 2, "the index names its script and stylesheet");
}
