//! Week 6, day 5: the Workers tab. An admin person signed in to the web UI
//! invites, rotates and disables workers through the registry routes; no
//! other person, and never a bearer token other than the admin's. A rotate
//! from the UI answers with a join code, not a token. `GET /workers` says
//! when each worker was last seen.

mod common;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::{AGENT, HUMAN, Tokens, new_worker, register, register_workers, repo};
use http_body_util::BodyExt;
use magent_core::WorkerKind;
use magent_server::{App, Config, FakeClock, JOIN_CODE_PREFIX, SESSION_COOKIE, router};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use tower::ServiceExt;

struct Board {
    router: Router,
    tokens: Tokens,
    admin: String,
    /// The admin person's copilot: acts as gautier, never reaches the registry.
    copilot: String,
    /// A person who is not an admin.
    other: String,
    _dir: TempDir,
}

/// Who sends a request.
enum As<'a> {
    Bearer(&'a str),
    Session { cookie: &'a str, csrf: &'a str },
}

async fn board() -> Board {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: vec![HUMAN.to_owned()],
        policies: repo("policies"),
        pools: None,
    };
    let app = App::open(&config, clock).await.unwrap();
    let admin = app.bootstrap_admin().await.unwrap().unwrap();
    let tokens = register_workers(&app).await;
    let copilot = register(
        &app,
        new_worker("gautier-copilot", WorkerKind::Copilot, &["chore"]),
    )
    .await;
    let mut ana = new_worker("ana", WorkerKind::Human, &[]);
    ana.owner = "ana".to_owned();
    let other = register(&app, ana).await;
    Board {
        router: router(app),
        tokens,
        admin,
        copilot,
        other,
        _dir: dir,
    }
}

impl Board {
    async fn call(
        &self,
        method: Method,
        uri: &str,
        who: As<'_>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        match who {
            As::Bearer(token) => {
                request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            As::Session { cookie, csrf } => {
                request = request
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
                    .header("X-CSRF-Token", csrf);
            }
        }
        let body = match body {
            Some(json) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        let response = self
            .router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, body)
    }

    /// Sign in with a human worker's token: the cookie's secret, the CSRF
    /// token and the session's body.
    async fn sign_in(&self, token: &str) -> (String, String, Value) {
        let request = Request::post("/session")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "token": token }).to_string()))
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .strip_prefix(&format!("{SESSION_COOKIE}="))
            .unwrap()
            .to_owned();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let csrf = body["csrf_token"].as_str().unwrap().to_owned();
        (cookie, csrf, body)
    }

    /// A release-notes draft created by the person and claimed by the
    /// agent; its id.
    async fn claimed_draft(&self) -> String {
        let (status, body) = self
            .call(
                Method::POST,
                "/tasks",
                As::Bearer(&self.tokens.human),
                Some(json!({
                    "task_type": "release-notes.draft",
                    "title": "Release notes for v1.3",
                    "inputs": {"range": "v1.2..v1.3"},
                    "source": {"system": "cli"},
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let id = body["task"]["id"].as_str().unwrap().to_owned();
        let (status, body) = self
            .call(
                Method::POST,
                &format!("/tasks/{id}/claim"),
                As::Bearer(&self.tokens.agent),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        id
    }
}

#[tokio::test]
async fn the_session_says_whether_the_person_is_an_admin() {
    let board = board().await;
    let (_, _, body) = board.sign_in(&board.tokens.human).await;
    assert_eq!(body["admin"], true);
    let (cookie, csrf, _) = board.sign_in(&board.other).await;
    let (status, body) = board
        .call(
            Method::GET,
            "/session",
            As::Session {
                cookie: &cookie,
                csrf: &csrf,
            },
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["admin"], false);
}

#[tokio::test]
async fn an_admin_person_disables_a_worker_from_the_ui_and_its_claim_goes_back() {
    let board = board().await;
    let task = board.claimed_draft().await;
    let (cookie, csrf, _) = board.sign_in(&board.tokens.human).await;
    let session = || As::Session {
        cookie: &cookie,
        csrf: &csrf,
    };

    let (status, body) = board
        .call(
            Method::POST,
            &format!("/workers/{AGENT}/disable"),
            session(),
            Some(json!({"reason": "lost laptop"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The event names the person, not the admin token.
    let (_, worker) = board
        .call(Method::GET, &format!("/workers/{AGENT}"), session(), None)
        .await;
    assert_eq!(worker["worker"]["status"], "disabled");
    let disabled = worker["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"]["type"] == "worker_disabled")
        .expect("a worker_disabled event");
    assert_eq!(disabled["actor"]["id"], HUMAN);
    assert_eq!(disabled["actor"]["worker"], HUMAN);

    // The claim is released: the task is back in the queue.
    let (_, body) = board
        .call(Method::GET, &format!("/tasks/{task}"), session(), None)
        .await;
    assert_eq!(body["state"], "queued");
    assert_eq!(body["holder"], Value::Null);
    let (_, history) = board
        .call(
            Method::GET,
            &format!("/workers/{AGENT}/tasks"),
            session(),
            None,
        )
        .await;
    assert_eq!(history["current"], json!([]));
    assert_eq!(history["past"][0]["outcome"], "released");

    // Enable works from the session too.
    let (status, body) = board
        .call(
            Method::POST,
            &format!("/workers/{AGENT}/enable"),
            session(),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn only_an_admin_persons_session_reaches_the_registry() {
    let board = board().await;
    let (cookie, csrf, _) = board.sign_in(&board.other).await;
    let uri = format!("/workers/{AGENT}/disable");
    // A person who is not an admin, in the UI.
    let (status, body) = board
        .call(
            Method::POST,
            &uri,
            As::Session {
                cookie: &cookie,
                csrf: &csrf,
            },
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // The admin person's own token at the CLI, and their copilot: only
    // the admin token or the person in the UI.
    for token in [&board.tokens.human, &board.copilot] {
        let (status, body) = board
            .call(Method::POST, &uri, As::Bearer(token), None)
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, _) = board
            .call(
                Method::POST,
                &format!("/workers/{AGENT}/invite"),
                As::Bearer(token),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    // The admin token still may.
    let (status, body) = board
        .call(Method::POST, &uri, As::Bearer(&board.admin), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn an_admin_persons_session_never_takes_another_persons_worker() {
    let board = board().await;
    let (cookie, csrf, _) = board.sign_in(&board.tokens.human).await;
    let session = || As::Session {
        cookie: &cookie,
        csrf: &csrf,
    };
    // Ana's human worker: a rotate or an invite would hand gautier a
    // join code for ana's token, and ana's approvals.
    for route in ["rotate-token", "invite"] {
        let (status, body) = board
            .call(
                Method::POST,
                &format!("/workers/ana/{route}"),
                session(),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {body}");
        assert_eq!(body["error"]["rule"], "registry.another_person", "{body}");
    }
    // Ana's token still works.
    let (status, _) = board
        .call(Method::GET, "/inbox", As::Bearer(&board.other), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    // Nor a new human or copilot worker that acts as someone else.
    for kind in ["human", "copilot"] {
        let (status, body) = board
            .call(
                Method::POST,
                &format!("/workers/ana-{kind}/invite"),
                session(),
                Some(json!({"kind": kind, "owner": "ana"})),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{kind}: {body}");
    }
    // The person's own copilot is theirs to rotate.
    let (status, body) = board
        .call(
            Method::POST,
            "/workers/gautier-copilot/rotate-token",
            session(),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The admin token still may.
    let (status, body) = board
        .call(
            Method::POST,
            "/workers/ana/invite",
            As::Bearer(&board.admin),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn a_refused_rotate_from_the_ui_revokes_nothing() {
    let board = board().await;
    let (cookie, csrf, _) = board.sign_in(&board.tokens.human).await;
    let session = || As::Session {
        cookie: &cookie,
        csrf: &csrf,
    };
    // A worker the registry does not know gets no code, and no rotate.
    let (status, body) = board
        .call(
            Method::POST,
            "/workers/nobody/rotate-token",
            session(),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    // The code is issued before the token is revoked: when the invite is
    // refused (here, a disabled worker), no rotate runs at all.
    let (status, body) = board
        .call(
            Method::POST,
            &format!("/workers/{AGENT}/disable"),
            session(),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = board
        .call(
            Method::POST,
            &format!("/workers/{AGENT}/rotate-token"),
            session(),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (_, worker) = board
        .call(
            Method::GET,
            &format!("/workers/{AGENT}"),
            As::Bearer(&board.admin),
            None,
        )
        .await;
    let last = worker["events"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["kind"]["type"], "worker_disabled", "{worker}");
}

#[tokio::test]
async fn a_rotate_from_the_ui_answers_with_a_join_code_not_a_token() {
    let board = board().await;
    let (cookie, csrf, _) = board.sign_in(&board.tokens.human).await;
    let (status, body) = board
        .call(
            Method::POST,
            &format!("/workers/{AGENT}/rotate-token"),
            As::Session {
                cookie: &cookie,
                csrf: &csrf,
            },
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.get("token").is_none(), "{body}");
    let code = body["code"].as_str().unwrap();
    assert!(code.starts_with(JOIN_CODE_PREFIX), "{code}");
    assert!(
        body["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"]["type"] == "worker_token_rotated")
    );

    // The old token stopped working at once.
    let (status, _) = board
        .call(Method::GET, "/inbox", As::Bearer(&board.tokens.agent), None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // The worker's machine trades the code for a token of its own.
    let request = Request::post("/join")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "code": code }).to_string()))
        .unwrap();
    let response = board.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let joined: Value = serde_json::from_slice(&bytes).unwrap();
    let token = joined["token"].as_str().unwrap();
    let (status, _) = board
        .call(Method::GET, "/inbox", As::Bearer(token), None)
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn an_admin_person_invites_a_new_worker_from_the_ui() {
    let board = board().await;
    let (cookie, csrf, _) = board.sign_in(&board.tokens.human).await;
    let (status, body) = board
        .call(
            Method::POST,
            "/workers/translate-agent/invite",
            As::Session {
                cookie: &cookie,
                csrf: &csrf,
            },
            Some(json!({"kind": "agent", "owner": HUMAN, "capabilities": ["translate"]})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["worker"]["id"], "translate-agent");
    assert!(body["code"].as_str().unwrap().starts_with(JOIN_CODE_PREFIX));
    assert_eq!(body["events"][0]["actor"]["id"], HUMAN);
}

#[tokio::test]
async fn workers_say_when_they_were_last_seen() {
    let board = board().await;
    let (status, workers) = board
        .call(Method::GET, "/workers", As::Bearer(&board.admin), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let agent = |list: &Value| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|w| w["id"] == AGENT)
            .cloned()
            .unwrap()
    };
    assert!(agent(&workers).get("seen").is_none(), "not seen yet");

    let (status, _) = board
        .call(Method::GET, "/inbox", As::Bearer(&board.tokens.agent), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, workers) = board
        .call(Method::GET, "/workers", As::Bearer(&board.admin), None)
        .await;
    let seen = &agent(&workers)["seen"];
    assert_eq!(seen["at"], "2026-12-08T03:20:00Z");
    // In-process: no address, so this machine.
    assert_eq!(seen["local"], true);
    assert_eq!(seen["tls"], false);
    // The registry's fields are all still there, flat.
    assert_eq!(agent(&workers)["kind"], "agent");
    assert_eq!(agent(&workers)["status"], "active");

    let (_, one) = board
        .call(
            Method::GET,
            &format!("/workers/{AGENT}"),
            As::Bearer(&board.admin),
            None,
        )
        .await;
    assert_eq!(one["seen"]["local"], true);
}
