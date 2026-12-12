//! Week 6, day 2 (design decision 16): task types and rungs change over
//! HTTP, through events, and only admin people change them. A running
//! board works with a new type or rung at once.

mod common;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::{HUMAN, Tokens, new_worker, register, register_workers, repo};
use http_body_util::BodyExt;
use magent_core::{Autonomy, EventKind, NewWorker, WorkerId, WorkerKind};
use magent_server::{App, Config, FakeClock, SESSION_COOKIE, router};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use tower::ServiceExt;

struct Board {
    router: Router,
    app: App,
    tokens: Tokens,
    admin: String,
    /// gautier's copilot: gautier is an admin person.
    copilot: String,
    /// dana's copilot: dana is a person, not an admin.
    other_copilot: String,
    _dir: TempDir,
}

/// Who a request speaks for.
enum As<'a> {
    Token(&'a str),
    Session {
        cookie: &'a str,
        csrf: Option<&'a str>,
    },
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
    let other_copilot = register(
        &app,
        NewWorker {
            labels: Default::default(),
            id: WorkerId::from("dana-copilot"),
            kind: WorkerKind::Copilot,
            owner: "dana".to_owned(),
            capabilities: vec!["chore".to_owned()],
            version: "0.1.0".to_owned(),
        },
    )
    .await;
    Board {
        router: router(app.clone()),
        app,
        tokens,
        admin,
        copilot,
        other_copilot,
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
            As::Token(token) => {
                request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            As::Session { cookie, csrf } => {
                request = request.header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"));
                if let Some(csrf) = csrf {
                    request = request.header("X-CSRF-Token", csrf);
                }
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
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, body)
    }

    async fn create_type(&self, token: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, "/policies", As::Token(token), Some(body))
            .await
    }

    async fn set_rung(&self, token: &str, task_type: &str, body: Value) -> (StatusCode, Value) {
        let uri = format!("/policies/{task_type}/rung");
        self.call(Method::POST, &uri, As::Token(token), Some(body))
            .await
    }

    async fn policy_events(&self, task_type: &str) -> Vec<Value> {
        let uri = format!("/policies/{task_type}");
        let (status, body) = self
            .call(Method::GET, &uri, As::Token(&self.admin), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["events"].as_array().unwrap().clone()
    }

    async fn listed(&self, token: &str, task_type: &str) -> Option<Value> {
        let (status, body) = self
            .call(Method::GET, "/policies", As::Token(token), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body.as_array()
            .unwrap()
            .iter()
            .find(|p| p["task_type"] == task_type)
            .cloned()
    }
}

fn triage(autonomy: &str) -> Value {
    json!({
        "type": "triage",
        "description": "Sort a new bug into a component",
        "autonomy": autonomy,
        "input_schema": {
            "type": "object",
            "required": ["issue"],
            "properties": { "issue": { "type": "string" } },
        },
        "reason": "we triage every Monday",
        "channel": "mcp",
    })
}

#[tokio::test]
async fn only_admin_people_change_policies() {
    let board = board().await;
    // An agent, a connector, and the copilot of a person who is not an
    // admin: 403, and the board keeps its policies.
    for (token, rule) in [
        (board.tokens.agent.as_str(), "policy.admin_only"),
        (board.tokens.connector.as_str(), "policy.scope"),
        (board.other_copilot.as_str(), "policy.admin_only"),
    ] {
        let (status, body) = board.create_type(token, triage("L0")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"]["rule"], rule);
        let (status, body) = board
            .set_rung(
                token,
                "chore",
                json!({ "to": "L1", "reason": "looks fine" }),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"]["rule"], rule);
    }
    assert!(board.listed(&board.admin, "triage").await.is_none());
    assert_eq!(
        board.app.policies().get("chore").unwrap().autonomy(),
        Autonomy::L0
    );
    // Each refusal is on the type's history, with who tried.
    let events = board.policy_events("chore").await;
    let refused: Vec<_> = events
        .iter()
        .filter(|e| e["kind"]["type"] == "command_rejected")
        .collect();
    assert_eq!(refused.len(), 3, "{events:?}");
    assert_eq!(refused[0]["actor"]["kind"], "agent");
    assert_eq!(refused[2]["actor"]["id"], "dana");
}

#[tokio::test]
async fn an_admin_persons_copilot_creates_a_type_the_running_board_uses_at_once() {
    let board = board().await;
    let (status, body) = board.create_type(&board.copilot, triage("L0")).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["policy"]["autonomy"], "L0");
    assert_eq!(body["policy"]["revision"], 1);
    // The chore template: people create, claim and approve it.
    let doc = &body["policy"]["policy"];
    assert_eq!(doc["create"]["kinds"], json!(["human"]));
    assert_eq!(doc["claim"]["kinds"], json!(["human"]));
    assert_eq!(doc["approve"]["kinds"], json!(["human"]));
    assert_eq!(doc["lease_seconds"], 600);
    assert_eq!(doc["description"], "Sort a new bug into a component");
    let event = &body["events"][0];
    assert_eq!(event["kind"]["type"], "policy_created");
    assert_eq!(event["kind"]["reason"], "we triage every Monday");
    assert_eq!(event["kind"]["channel"], "mcp");
    assert_eq!(event["actor"]["id"], HUMAN);
    assert_eq!(event["actor"]["worker"], "gautier-copilot");

    // Listed, and a person may create one now, without a restart; the
    // agent may not.
    let listed = board.listed(&board.tokens.human, "triage").await.unwrap();
    assert_eq!(listed["can_create"], true);
    assert_eq!(listed["revision"], 1);
    assert_eq!(listed["description"], "Sort a new bug into a component");
    let as_agent = board.listed(&board.tokens.agent, "triage").await.unwrap();
    assert_eq!(as_agent["can_create"], false);
    let (status, body) = board
        .call(
            Method::POST,
            "/tasks",
            As::Token(&board.tokens.human),
            Some(json!({
                "task_type": "triage",
                "title": "Login page 500s",
                "inputs": { "issue": "https://example.test/issues/1" },
                "source": { "system": "cli" },
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    // Its input schema is checked like any other.
    let (status, body) = board
        .call(
            Method::POST,
            "/tasks",
            As::Token(&board.tokens.human),
            Some(json!({
                "task_type": "triage",
                "title": "No issue",
                "inputs": {},
                "source": { "system": "cli" },
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["rule"], "policy.input_schema");

    // A second creation of the same type is refused.
    let (status, body) = board.create_type(&board.copilot, triage("L0")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["rule"], "already_exists");

    // Replay folds the same policies the board holds.
    let mut held = board.app.store().policies().await.unwrap();
    let mut replayed = board.app.store().replay_policies().await.unwrap();
    held.sort_by(|a, b| a.task_type.cmp(&b.task_type));
    replayed.sort_by(|a, b| a.task_type.cmp(&b.task_type));
    assert_eq!(held, replayed);
}

#[tokio::test]
async fn a_type_above_l2_needs_an_output_schema() {
    let board = board().await;
    for rung in ["L3", "L4"] {
        let (status, body) = board.create_type(&board.admin, triage(rung)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["rule"], "policy.invalid_policy");
        assert!(
            body["error"]["reason"]
                .as_str()
                .unwrap()
                .contains("output_schema"),
            "{body}"
        );
    }
    // L2 needs none; moving it to L3 then does.
    let (status, body) = board.create_type(&board.admin, triage("L2")).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = board
        .set_rung(
            &board.admin,
            "triage",
            json!({ "to": "L3", "reason": "it has been right for weeks" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["rule"], "policy.invalid_policy");

    // With an output schema, L4 is accepted.
    let mut with_schema = triage("L4");
    with_schema["type"] = json!("triage-auto");
    with_schema["output_schema"] = json!({
        "type": "object",
        "required": ["component"],
        "properties": { "component": { "type": "string" } },
    });
    let (status, body) = board.create_type(&board.admin, with_schema).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["policy"]["autonomy"], "L4");

    // Malformed names and schemas are 400 too.
    let mut bad_name = triage("L0");
    bad_name["type"] = json!("../etc");
    let (status, _) = board.create_type(&board.admin, bad_name).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let mut bad_schema = triage("L0");
    bad_schema["type"] = json!("bad-schema");
    bad_schema["input_schema"] = json!({ "type": "no-such-type" });
    let (status, body) = board.create_type(&board.admin, bad_schema).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["rule"], "policy.invalid_policy");
    // A change needs a reason.
    let mut no_reason = triage("L0");
    no_reason["type"] = json!("no-reason");
    no_reason["reason"] = json!("  ");
    let (status, body) = board.create_type(&board.admin, no_reason).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn a_rung_change_records_the_reason_the_channel_and_the_evidence() {
    let board = board().await;
    let before = board.listed(&board.admin, "chore").await.unwrap();
    let revision = before["revision"].as_u64().unwrap();

    // A stale revision is refused and changes nothing.
    let (status, body) = board
        .set_rung(
            &board.tokens.human,
            "chore",
            json!({ "to": "L1", "reason": "fine", "expected_revision": revision + 5 }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["rule"], "version_conflict");

    let (status, body) = board
        .set_rung(
            &board.tokens.human,
            "chore",
            json!({
                "to": "L1",
                "reason": "every chore approved since week 5",
                "expected_revision": revision,
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["policy"]["autonomy"], "L1");
    let event = &body["events"][0];
    assert_eq!(event["kind"]["type"], "autonomy_changed");
    assert_eq!(event["kind"]["from"], "L0");
    assert_eq!(event["kind"]["to"], "L1");
    assert_eq!(event["kind"]["channel"], "cli");
    assert_eq!(event["kind"]["reason"], "every chore approved since week 5");
    assert_eq!(event["kind"]["evidence"]["submitted"], 0);
    assert_eq!(event["actor"]["id"], HUMAN);

    // The running board works with the new rung.
    assert_eq!(
        board.app.policies().get("chore").unwrap().autonomy(),
        Autonomy::L1
    );
    let listed = board.listed(&board.admin, "chore").await.unwrap();
    assert_eq!(listed["autonomy"], "L1");
    assert_eq!(listed["revision"], revision + 1);

    // The same rung again is refused; an unknown type is 404.
    let (status, _) = board
        .set_rung(
            &board.admin,
            "chore",
            json!({ "to": "L1", "reason": "again" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = board
        .set_rung(&board.admin, "nope", json!({ "to": "L1", "reason": "x" }))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The admin token may too; the history shows both moves.
    let (status, body) = board
        .set_rung(
            &board.admin,
            "chore",
            json!({ "to": "L0", "reason": "back down" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let moves: Vec<_> = board
        .app
        .store()
        .policy_events("chore")
        .await
        .unwrap()
        .into_iter()
        .filter(|e| matches!(e.kind, EventKind::AutonomyChanged { .. }))
        .collect();
    assert_eq!(moves.len(), 2);
}

#[tokio::test]
async fn a_signed_in_admin_changes_a_rung_from_the_ui_with_the_csrf_token() {
    let board = board().await;
    let request = Request::post("/session")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "token": board.tokens.human }).to_string(),
        ))
        .unwrap();
    let response = board.router.clone().oneshot(request).await.unwrap();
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
    let session: Value = serde_json::from_slice(&bytes).unwrap();
    let csrf = session["csrf_token"].as_str().unwrap();
    let body = json!({ "to": "L1", "reason": "from the ladder", "channel": "mcp" });

    // Without the CSRF token: refused before anything runs.
    let (status, answer) = board
        .call(
            Method::POST,
            "/policies/chore/rung",
            As::Session {
                cookie: &cookie,
                csrf: None,
            },
            Some(body.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["error"]["rule"], "csrf");

    // With it: accepted, and the channel is the UI's whatever the body says.
    let (status, answer) = board
        .call(
            Method::POST,
            "/policies/chore/rung",
            As::Session {
                cookie: &cookie,
                csrf: Some(csrf),
            },
            Some(body),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["events"][0]["kind"]["channel"], "ui");
}

#[tokio::test]
async fn an_agent_an_admin_owns_still_never_changes_a_rung() {
    // A person is an admin by the id their human or copilot worker acts
    // as. An agent acts as itself, whoever owns it.
    let board = board().await;
    let token = register(
        &board.app,
        new_worker("gautier-bot", WorkerKind::Agent, &["chore"]),
    )
    .await;
    let (status, body) = board
        .set_rung(&token, "chore", json!({ "to": "L4", "reason": "trust me" }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "policy.admin_only");
    let (status, body) = board.create_type(&token, triage("L0")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        board.app.policies().get("chore").unwrap().autonomy(),
        Autonomy::L0
    );
}
