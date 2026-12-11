//! The web UI's static files (week 6, design decision 13), served at `/ui`.
//!
//! The UI is a client of the task API like the CLI and the MCP server: it
//! signs in with `POST /session` and calls the same routes, so it adds no
//! rules of its own. Its files are built by Vite in `web/` and embedded in
//! the binary by `build.rs`, so the board stays one process with nothing to
//! build at run time.
//!
//! Every answer carries a strict Content Security Policy: scripts, styles,
//! fonts and images only from the board itself, no inline script or style,
//! no `eval`, no frames and no other origin to talk to. Untrusted text
//! (issue bodies, inputs, results) is set as text by the page, and the
//! policy is the second line if something slips past that.

use axum::Router;
use axum::extract::Path;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;

mod assets {
    include!(concat!(env!("OUT_DIR"), "/ui_assets.rs"));
}

/// Where the UI is served.
pub const UI_PATH: &str = "/ui";

/// The Content Security Policy of every `/ui` answer.
pub const UI_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
     img-src 'self'; font-src 'self'; connect-src 'self'; manifest-src 'self'; \
     base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// Whether this binary embeds a build of the web UI. Without one, `/ui`
/// answers with a page that says how to build it.
pub fn ui_built() -> bool {
    assets::ASSETS
        .iter()
        .any(|(path, _, _)| *path == "index.html")
}

/// The embedded file at `path` under `/ui/`: its content type and bytes.
pub fn ui_asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    assets::ASSETS
        .iter()
        .find(|(p, _, _)| *p == path)
        .map(|(_, content_type, bytes)| (*content_type, *bytes))
}

/// The routes under `/ui`, merged into the API's router.
pub(crate) fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route(UI_PATH, get(|| async { Redirect::permanent("/ui/") }))
        .route("/ui/", get(|| async { serve("index.html") }))
        .route(
            "/ui/{*path}",
            get(|Path(path): Path<String>| async move { serve(&path) }),
        )
}

fn serve(path: &str) -> Response {
    if !ui_built() {
        return with_headers(
            StatusCode::NOT_FOUND,
            "text/html; charset=utf-8",
            NOT_BUILT.as_bytes(),
            "no-store",
        );
    }
    match ui_asset(path) {
        Some((content_type, bytes)) => {
            // Vite names the files under assets/ by their content's hash, so
            // they never change; index.html names them, and is checked on
            // every load.
            let cache = if path.starts_with("assets/") {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            };
            with_headers(StatusCode::OK, content_type, bytes, cache)
        }
        None => with_headers(
            StatusCode::NOT_FOUND,
            "text/plain; charset=utf-8",
            b"not found",
            "no-store",
        ),
    }
}

fn with_headers(
    status: StatusCode,
    content_type: &'static str,
    body: &'static [u8],
    cache: &'static str,
) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::CACHE_CONTROL, HeaderValue::from_static(cache)),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(UI_CSP),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            ),
            (header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY")),
        ],
        body,
    )
        .into_response()
}

/// What `/ui` shows when the binary was built without the UI.
const NOT_BUILT: &str = "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<title>MAgent: web UI not built</title></head><body>\
<h1>The web UI was not built into this board</h1>\
<p>Build it, then build the board again: <code>cd web &amp;&amp; npm ci &amp;&amp; npm run build</code>, \
then <code>cargo build -p magent-cli</code>. The board images published from this repository include it.</p>\
</body></html>\n";
