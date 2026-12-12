//! Week 6, design decision 13: people sign in to the web UI with their
//! human worker's token, which the board swaps for a session cookie. Every
//! other token is refused, and a session's writes need its CSRF token.

mod common;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use common::{HUMAN, Tokens, new_worker, register, register_workers, repo};
use http_body_util::BodyExt;
use magent_core::{Command, WorkerId, WorkerKind};
use magent_server::{App, Config, FakeClock, Principal, SESSION_COOKIE, SESSION_PREFIX, router};
use serde_json::{Value, json};
use sqlx::{Connection, SqliteConnection};
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

struct Ui {
    router: Router,
    app: App,
    clock: Arc<FakeClock>,
    tokens: Tokens,
    admin: String,
    copilot: String,
    dir: TempDir,
}

/// One request's answer.
struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

async fn ui() -> Ui {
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
    let app = App::open(&config, clock.clone()).await.unwrap();
    let admin = app.bootstrap_admin().await.unwrap().unwrap();
    let tokens = register_workers(&app).await;
    let copilot = register(
        &app,
        new_worker("gautier-copilot", WorkerKind::Copilot, &["chore"]),
    )
    .await;
    Ui {
        router: router(app.clone()),
        app,
        clock,
        tokens,
        admin,
        copilot,
        dir,
    }
}

/// A request's credentials: a bearer token, or a session cookie with or
/// without its CSRF token.
enum As<'a> {
    Nobody,
    Session {
        cookie: &'a str,
        csrf: Option<&'a str>,
    },
}

impl Ui {
    async fn call(&self, method: Method, uri: &str, who: As<'_>, body: Option<Value>) -> Answer {
        let mut request = Request::builder().method(method).uri(uri);
        if let As::Session { cookie, csrf } = who {
            request = request.header(
                header::COOKIE,
                format!("theme=dark; {SESSION_COOKIE}={cookie}"),
            );
            if let Some(csrf) = csrf {
                request = request.header("X-CSRF-Token", csrf);
            }
        }
        let body = match body {
            Some(json) => Body::from(json.to_string()),
            None => Body::empty(),
        };
        let response = self
            .router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        Answer {
            status,
            headers,
            body,
        }
    }

    async fn sign_in_with(&self, token: &str, extra: &[(&str, &str)]) -> Answer {
        let mut request =
            Request::post("/session").header(header::CONTENT_TYPE, "application/json");
        for (name, value) in extra {
            request = request.header(*name, *value);
        }
        let request = request
            .body(Body::from(json!({ "token": token }).to_string()))
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Answer {
            status,
            headers,
            body: serde_json::from_slice(&bytes).unwrap(),
        }
    }

    /// Sign the person in; returns the cookie's secret and the CSRF token.
    async fn sign_in(&self) -> (String, String) {
        let answer = self.sign_in_with(&self.tokens.human, &[]).await;
        assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
        let cookie = set_cookie(&answer.headers);
        let secret = cookie
            .split(';')
            .next()
            .unwrap()
            .strip_prefix(&format!("{SESSION_COOKIE}="))
            .unwrap()
            .to_owned();
        (
            secret,
            answer.body["csrf_token"].as_str().unwrap().to_owned(),
        )
    }
}

fn set_cookie(headers: &HeaderMap) -> String {
    headers
        .get(header::SET_COOKIE)
        .expect("a Set-Cookie header")
        .to_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn only_a_persons_own_token_signs_in() {
    let ui = ui().await;
    // The four kinds of token that are not a person's own are refused,
    // each saying what it is, and no cookie is set.
    for (token, what) in [
        (&ui.tokens.agent, "agent worker"),
        (&ui.copilot, "copilot worker"),
        (&ui.tokens.connector, "connector worker"),
        (&ui.admin, "admin token"),
    ] {
        let answer = ui.sign_in_with(token, &[]).await;
        assert_eq!(
            answer.status,
            StatusCode::FORBIDDEN,
            "{what}: {}",
            answer.body
        );
        assert_eq!(answer.body["error"]["rule"], "session.people_only");
        let reason = answer.body["error"]["reason"].as_str().unwrap();
        assert!(reason.contains(what), "{reason}");
        assert!(answer.headers.get(header::SET_COOKIE).is_none(), "{what}");
    }
    let unknown = ui.sign_in_with("mgt_not-a-token", &[]).await;
    assert_eq!(unknown.status, StatusCode::UNAUTHORIZED);

    // A person's human worker token gets a session.
    let answer = ui.sign_in_with(&ui.tokens.human, &[]).await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    assert_eq!(answer.body["worker"]["id"], HUMAN);
    assert_eq!(answer.body["worker"]["kind"], "human");
    assert_eq!(answer.body["csrf_token"].as_str().unwrap().len(), 64);
    assert_eq!(
        answer.body["expires_at"], "2026-12-08T15:20:00Z",
        "12 hours from the sign-in"
    );
    let cookie = set_cookie(&answer.headers);
    assert!(
        cookie.starts_with(&format!("{SESSION_COOKIE}={SESSION_PREFIX}")),
        "{cookie}"
    );
    for attribute in ["HttpOnly", "SameSite=Strict", "Path=/", "Max-Age=43200"] {
        assert!(cookie.contains(attribute), "{attribute} missing: {cookie}");
    }
    assert!(
        !cookie.contains("Secure"),
        "plain HTTP on loopback: {cookie}"
    );
    // The secret is in the cookie only, never in the body the page reads.
    let secret = cookie.split(';').next().unwrap().split_once('=').unwrap().1;
    assert!(!answer.body.to_string().contains(secret));
    assert_eq!(answer.headers[header::CACHE_CONTROL], "no-store");

    // Behind TLS at a proxy, the cookie is Secure.
    let tls = ui
        .sign_in_with(&ui.tokens.human, &[("x-forwarded-proto", "https")])
        .await;
    assert!(set_cookie(&tls.headers).contains("; Secure"));
}

#[tokio::test]
async fn sign_in_needs_a_json_body() {
    let ui = ui().await;
    // A cross-site form can post text/plain or a form encoding, never JSON
    // without a preflight.
    for content_type in ["text/plain", "application/x-www-form-urlencoded"] {
        let request = Request::post("/session")
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(json!({ "token": ui.tokens.human }).to_string()))
            .unwrap();
        let response = ui.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert!(response.headers().get(header::SET_COOKIE).is_none());
    }
}

#[tokio::test]
async fn a_session_acts_as_its_person_and_writes_need_the_csrf_token() {
    let ui = ui().await;
    let (cookie, csrf) = ui.sign_in().await;

    let inbox = ui
        .call(
            Method::GET,
            "/inbox",
            As::Session {
                cookie: &cookie,
                csrf: None,
            },
            None,
        )
        .await;
    assert_eq!(inbox.status, StatusCode::OK, "{}", inbox.body);
    assert_eq!(inbox.body["worker"]["id"], HUMAN);
    let me = ui
        .call(
            Method::GET,
            "/session",
            As::Session {
                cookie: &cookie,
                csrf: None,
            },
            None,
        )
        .await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.body["csrf_token"], csrf);
    // No `board serve --trace-ui`: the task page shows no trace link.
    assert_eq!(me.body["trace_ui"], Value::Null);

    // A write without the CSRF token, or with another one, runs nothing.
    let chore = json!({
        "task_type": "chore",
        "title": "Tidy the changelog",
        "inputs": {},
        "source": {"system": "ui"},
    });
    let before = ui.app.store().log().await.unwrap().len();
    for csrf in [None, Some("0".repeat(64))] {
        let refused = ui
            .call(
                Method::POST,
                "/tasks",
                As::Session {
                    cookie: &cookie,
                    csrf: csrf.as_deref(),
                },
                Some(chore.clone()),
            )
            .await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
        assert_eq!(refused.body["error"]["rule"], "csrf");
    }
    assert_eq!(ui.app.store().log().await.unwrap().len(), before);

    // With it, the task is the person's, created through their worker.
    let created = ui
        .call(
            Method::POST,
            "/tasks",
            As::Session {
                cookie: &cookie,
                csrf: Some(&csrf),
            },
            Some(chore),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(
        created.body["task"]["created_by"],
        json!({ "kind": "human", "id": HUMAN, "worker": HUMAN })
    );

    // No cookie, or an unknown one, is a 401.
    for who in [
        As::Nobody,
        As::Session {
            cookie: "mgs_forged",
            csrf: None,
        },
    ] {
        let answer = ui.call(Method::GET, "/inbox", who, None).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn rotating_or_disabling_the_token_ends_its_sessions() {
    let ui = ui().await;
    let (cookie, _) = ui.sign_in().await;
    let session = || As::Session {
        cookie: &cookie,
        csrf: None,
    };
    assert_eq!(
        ui.call(Method::GET, "/session", session(), None)
            .await
            .status,
        StatusCode::OK
    );
    ui.app
        .handle_as(
            Principal::admin(),
            Command::RotateToken {
                worker: WorkerId::from(HUMAN),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        ui.call(Method::GET, "/session", session(), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        ui.call(Method::GET, "/inbox", session(), None).await.status,
        StatusCode::UNAUTHORIZED
    );

    // A disabled worker's tokens are revoked, and so its sessions end.
    let ui = self::ui().await;
    let (cookie, _) = ui.sign_in().await;
    ui.app
        .handle_as(
            Principal::admin(),
            Command::DisableWorker {
                worker: WorkerId::from(HUMAN),
                reason: None,
            },
        )
        .await
        .unwrap();
    let answer = ui
        .call(
            Method::GET,
            "/inbox",
            As::Session {
                cookie: &cookie,
                csrf: None,
            },
            None,
        )
        .await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_session_ends_after_12_hours_or_on_sign_out() {
    let ui = ui().await;
    let (cookie, csrf) = ui.sign_in().await;
    let session = || As::Session {
        cookie: &cookie,
        csrf: None,
    };
    ui.clock.advance(Duration::hours(12) - Duration::seconds(1));
    assert_eq!(
        ui.call(Method::GET, "/inbox", session(), None).await.status,
        StatusCode::OK
    );
    ui.clock.advance(Duration::seconds(1));
    assert_eq!(
        ui.call(Method::GET, "/inbox", session(), None).await.status,
        StatusCode::UNAUTHORIZED
    );

    let (cookie, csrf_2) = ui.sign_in().await;
    assert_ne!(csrf, csrf_2, "each session has its own CSRF token");
    // Signing out is a write: it needs the CSRF token too.
    let refused = ui
        .call(
            Method::DELETE,
            "/session",
            As::Session {
                cookie: &cookie,
                csrf: None,
            },
            None,
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    let out = ui
        .call(
            Method::DELETE,
            "/session",
            As::Session {
                cookie: &cookie,
                csrf: Some(&csrf_2),
            },
            None,
        )
        .await;
    assert_eq!(out.status, StatusCode::NO_CONTENT);
    assert!(set_cookie(&out.headers).contains("Max-Age=0"));
    assert_eq!(
        ui.call(
            Method::GET,
            "/session",
            As::Session {
                cookie: &cookie,
                csrf: None
            },
            None
        )
        .await
        .status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_board_keeps_only_a_hash_of_each_session() {
    let ui = ui().await;
    let (cookie, csrf) = ui.sign_in().await;
    let url = format!("sqlite://{}", ui.dir.path().join("board.sqlite").display());
    let mut conn = SqliteConnection::connect(&url).await.unwrap();
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT hash, worker_id FROM sessions")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, HUMAN);
    let dump: Vec<String> = sqlx::query_scalar("SELECT payload FROM events")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    for text in rows.iter().map(|r| r.0.clone()).chain(dump) {
        assert!(!text.contains(&cookie) && !text.contains(&csrf));
    }
    // Signing in writes no event: a session is not a command.
    assert!(
        ui.app
            .store()
            .log()
            .await
            .unwrap()
            .iter()
            .all(|e| !e.kind.name().contains("session"))
    );
}

#[tokio::test]
async fn the_session_names_the_trace_viewer_the_task_page_links_to() {
    let mut ui = ui().await;
    ui.router = router(
        ui.app
            .clone()
            .with_trace_ui(Some("http://127.0.0.1:16686/".to_owned())),
    );
    let answer = ui.sign_in_with(&ui.tokens.human, &[]).await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    // Without the trailing slash, so the page appends /trace/<id>.
    assert_eq!(answer.body["trace_ui"], "http://127.0.0.1:16686");
}
