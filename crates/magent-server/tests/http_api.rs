//! T4.2: the task commands and reads over HTTP, driven through the router
//! in process (no socket), with the D4 acceptance tests.

mod common;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::{Tokens, register_workers, repo};
use http_body_util::BodyExt;
use magent_core::{Actor, ClaimTarget, Command, WorkerId};
use magent_server::{App, Config, FakeClock, Outcome, Principal, router};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use tower::ServiceExt;

struct Api {
    router: Router,
    app: App,
    /// The tokens registration issued to the three workers.
    tokens: Tokens,
    _dir: TempDir,
}

async fn api() -> Api {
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
    let tokens = register_workers(&app).await;
    Api {
        router: router(app.clone()),
        app,
        tokens,
        _dir: dir,
    }
}

fn new_task() -> Value {
    json!({
        "task_type": "release-notes.draft",
        "title": "Release notes for v1.3",
        "inputs": {"range": "v1.2..v1.3"},
        "source": {"system": "cli"},
    })
}

impl Api {
    /// Send one request; return the status and the JSON body (`Null` when
    /// the body is empty).
    async fn call(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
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
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, json)
    }

    async fn get(&self, uri: &str) -> (StatusCode, Value) {
        self.call(Method::GET, uri, Some(&self.tokens.human), None)
            .await
    }

    async fn post(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, uri, Some(&self.tokens.human), Some(body))
            .await
    }

    async fn patch(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::PATCH, uri, Some(&self.tokens.human), Some(body))
            .await
    }

    /// Create a task; return its id.
    async fn create(&self) -> String {
        let (status, body) = self.post("/tasks", new_task()).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["task"]["id"].as_str().unwrap().to_owned()
    }

    async fn event_count(&self) -> usize {
        self.app.store().events().await.unwrap().len()
    }

    async fn assert_projection_exact(&self) {
        let diff = self.app.store().check_projection().await.unwrap();
        assert!(diff.is_empty(), "projection differs from the log: {diff:?}");
    }
}

/// The error body of a refusal names its rule and its `command_rejected`
/// event, which is the last event in the log.
#[track_caller]
fn assert_refused(api_events: &[magent_core::Event], body: &Value, rule: &str) {
    assert_eq!(body["error"]["rule"], rule, "{body}");
    let last = api_events.last().expect("a command_rejected event");
    assert_eq!(body["error"]["event"], json!(last.id.to_string()));
    assert_eq!(last.kind.name(), "command_rejected");
}

// ---- D4 acceptance tests -------------------------------------------------------

/// D4: a stale `expected_version` returns 409 and writes only the refusal.
#[tokio::test]
async fn stale_expected_version_is_409() {
    let api = api().await;
    let id = api.create().await;
    // A comment bumps the version to 2, so an update read at 1 is stale.
    let (status, _) = api
        .post(&format!("/tasks/{id}/comments"), json!({"body": "hi"}))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let before = api.event_count().await;

    let (status, body) = api
        .patch(
            &format!("/tasks/{id}"),
            json!({"expected_version": 1, "title": "Renamed"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let events = api.app.store().events().await.unwrap();
    assert_eq!(events.len(), before + 1);
    assert_refused(&events, &body, "version_conflict");

    let (_, task) = api.get(&format!("/tasks/{id}")).await;
    assert_eq!(task["title"], "Release notes for v1.3");
    assert_eq!(task["version"], 2);

    // At the current version the same update goes through.
    let (status, body) = api
        .patch(
            &format!("/tasks/{id}"),
            json!({"expected_version": 2, "title": "Renamed"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["title"], "Renamed");
    assert_eq!(body["task"]["version"], 3);
    api.assert_projection_exact().await;
}

/// Week 4, T1.1 (D4): a cancel's optional `expected_version` works as an
/// update's: stale is 409 with only the refusal written, current cancels.
#[tokio::test]
async fn stale_cancel_version_is_409() {
    let api = api().await;
    let id = api.create().await;
    let (status, _) = api
        .post(&format!("/tasks/{id}/comments"), json!({"body": "hi"}))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let before = api.event_count().await;

    let uri = format!("/tasks/{id}/cancel");
    let (status, body) = api
        .post(&uri, json!({"reason": "dup", "expected_version": 1}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let events = api.app.store().events().await.unwrap();
    assert_eq!(events.len(), before + 1);
    assert_refused(&events, &body, "version_conflict");
    let (_, task) = api.get(&format!("/tasks/{id}")).await;
    assert_eq!(task["state"], "queued");

    let (status, body) = api
        .post(&uri, json!({"reason": "dup", "expected_version": 2}))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["state"], "cancelled");
    api.assert_projection_exact().await;
}

/// D4: a repeated `idempotency_key` returns the existing task with 200, and
/// writes nothing.
#[tokio::test]
async fn repeated_idempotency_key_returns_existing() {
    let api = api().await;
    let mut body = new_task();
    body["idempotency_key"] = json!("github:AsoSunag/MAgent#42");

    let (status, first) = api.post("/tasks", body.clone()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(first["events"].as_array().unwrap().len(), 1);
    let before = api.event_count().await;

    let (status, again) = api.post("/tasks", body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["task"], first["task"]);
    assert_eq!(again["events"], json!([]));
    assert_eq!(api.event_count().await, before);

    let (_, tasks) = api.get("/tasks").await;
    assert_eq!(tasks.as_array().unwrap().len(), 1);
}

/// D4: a claimed task cannot be updated: 409, and the task stays as it
/// was. (Since change C it can be cancelled: see leases.rs.)
#[tokio::test]
async fn claimed_task_cannot_be_updated() {
    let api = api().await;
    let id = api.create().await;
    // Lease routes arrive on Day 5; claim through the handler.
    let agent = Actor::Agent {
        worker: WorkerId::from("release-notes-agent"),
        version: "0.1.0".to_owned(),
    };
    let claim = Command::Claim {
        target: ClaimTarget::Task {
            id: id.parse().unwrap(),
        },
    };
    api.app.handle(agent, claim).await.unwrap();
    let (_, held) = api.get(&format!("/tasks/{id}")).await;
    assert_eq!(held["state"], "claimed");

    let (status, body) = api
        .patch(
            &format!("/tasks/{id}"),
            json!({"expected_version": 2, "priority": 9}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let events = api.app.store().events().await.unwrap();
    assert_refused(&events, &body, "invalid_state");

    let (_, after) = api.get(&format!("/tasks/{id}")).await;
    assert_eq!(after, held);
    api.assert_projection_exact().await;
}

/// D4: invalid inputs are refused with 400: inputs that fail the type's
/// schema, an unknown type, blank fields, and bodies that are not the
/// command's JSON. Refused commands write `command_rejected`; bodies that
/// never parse into a command write nothing.
#[tokio::test]
async fn invalid_inputs_are_refused() {
    let api = api().await;
    let id = api.create().await;

    let mut bad_range = new_task();
    bad_range["inputs"] = json!({"range": "main"});
    let mut no_range = new_task();
    no_range["inputs"] = json!({});
    let mut unknown_type = new_task();
    unknown_type["task_type"] = json!("no-such-type");
    let mut blank_title = new_task();
    blank_title["title"] = json!("  ");
    let task_uri = format!("/tasks/{id}");
    let comments_uri = format!("/tasks/{id}/comments");
    let cancel_uri = format!("/tasks/{id}/cancel");

    let refused = [
        ("/tasks", Method::POST, bad_range, "policy.input_schema"),
        ("/tasks", Method::POST, no_range, "policy.input_schema"),
        (
            "/tasks",
            Method::POST,
            unknown_type,
            "policy.unknown_task_type",
        ),
        ("/tasks", Method::POST, blank_title, "invalid_input"),
        (
            task_uri.as_str(),
            Method::PATCH,
            json!({"expected_version": 1, "inputs": {"range": 3}}),
            "policy.input_schema",
        ),
        (
            task_uri.as_str(),
            Method::PATCH,
            json!({"expected_version": 1}),
            "invalid_input",
        ),
        (
            comments_uri.as_str(),
            Method::POST,
            json!({"body": ""}),
            "invalid_input",
        ),
    ];
    for (uri, method, body, rule) in refused {
        let before = api.event_count().await;
        let (status, response) = api
            .call(method, uri, Some(&api.tokens.human), Some(body))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{rule}: {response}");
        let events = api.app.store().events().await.unwrap();
        assert_eq!(events.len(), before + 1, "{rule}");
        assert_refused(&events, &response, rule);
    }

    let malformed = [
        ("/tasks", Method::POST, "not json"),
        ("/tasks", Method::POST, r#"{"title": "no type"}"#),
        (task_uri.as_str(), Method::PATCH, r#"{"title": "x"}"#),
        (cancel_uri.as_str(), Method::POST, r#"{"why": 1}"#),
        ("/tasks/not-a-ulid", Method::GET, ""),
        ("/tasks?state=sleeping", Method::GET, ""),
    ];
    let before = api.event_count().await;
    for (uri, method, raw) in malformed {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(
                header::AUTHORIZATION,
                format!("Bearer {}", api.tokens.human),
            )
            .body(Body::from(raw))
            .unwrap();
        let response = api.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri} {raw}");
    }
    assert_eq!(
        api.event_count().await,
        before,
        "malformed requests write nothing"
    );

    let (_, tasks) = api.get("/tasks").await;
    assert_eq!(tasks.as_array().unwrap().len(), 1);
    api.assert_projection_exact().await;
}

// ---- the rest of the API ------------------------------------------------------

/// D4: create, update, cancel and comment over HTTP, with their status
/// codes, and the reads that show the result.
#[tokio::test]
async fn task_commands_work_over_http() {
    let api = api().await;

    let (status, created) = api.post("/tasks", new_task()).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = created["task"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["task"]["state"], "queued");
    assert_eq!(created["task"]["version"], 1);
    assert_eq!(
        created["task"]["created_by"],
        json!({"kind": "human", "id": "gautier", "worker": "gautier"}),
        "the dev human token acts through the gautier worker"
    );
    assert_eq!(created["events"][0]["kind"]["type"], "task_created");

    let (status, updated) = api
        .patch(
            &format!("/tasks/{id}"),
            json!({"expected_version": 1, "priority": 5, "inputs": {"range": "v1.3..v1.4"}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["task"]["priority"], 5);
    assert_eq!(updated["task"]["inputs"], json!({"range": "v1.3..v1.4"}));

    let (status, commented) = api
        .post(&format!("/tasks/{id}/comments"), json!({"body": "ship it"}))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(commented["events"][0]["kind"]["type"], "comment_added");

    // Cancel takes an optional reason; an empty body is fine too.
    let other = api.create().await;
    let (status, _) = api
        .call(
            Method::POST,
            &format!("/tasks/{other}/cancel"),
            Some(&api.tokens.human),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, cancelled) = api
        .post(
            &format!("/tasks/{id}/cancel"),
            json!({"reason": "superseded"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cancelled["task"]["state"], "cancelled");
    assert_eq!(cancelled["task"]["version"], 4);
    assert_eq!(
        cancelled["events"][0]["kind"],
        json!({"type": "task_cancelled", "reason": "superseded"})
    );

    // Cancelled is final.
    let (status, body) = api.post(&format!("/tasks/{id}/cancel"), json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["rule"], "invalid_state");

    let (status, task) = api.get(&format!("/tasks/{id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(task, cancelled["task"]);

    let (status, events) = api.get(&format!("/tasks/{id}/events")).await;
    assert_eq!(status, StatusCode::OK);
    let kinds: Vec<_> = events
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"]["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "task_created",
            "task_updated",
            "comment_added",
            "task_cancelled",
            "command_rejected"
        ]
    );
    api.assert_projection_exact().await;
}

#[tokio::test]
async fn list_filters_by_state_and_type() {
    let api = api().await;
    let first = api.create().await;
    let second = api.create().await;
    api.post(&format!("/tasks/{first}/cancel"), json!({})).await;

    let ids = |body: &Value| -> Vec<String> {
        body.as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let (status, all) = api.get("/tasks").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ids(&all), [first.clone(), second.clone()], "creation order");

    let (_, queued) = api.get("/tasks?state=queued").await;
    assert_eq!(ids(&queued), [second]);
    let (_, typed) = api
        .get("/tasks?type=release-notes.draft&state=cancelled")
        .await;
    assert_eq!(ids(&typed), [first]);
    let (_, none) = api.get("/tasks?type=other").await;
    assert_eq!(ids(&none), Vec::<String>::new());
}

/// Every route needs a known bearer token; without one the request is 401
/// and writes nothing.
#[tokio::test]
async fn requests_need_a_known_token() {
    let api = api().await;
    let id = api.create().await;
    let before = api.event_count().await;
    for token in [None, Some("nope"), Some("")] {
        for (method, uri) in [
            (Method::GET, "/tasks".to_owned()),
            (Method::POST, "/tasks".to_owned()),
            (Method::GET, format!("/tasks/{id}")),
            (Method::POST, format!("/tasks/{id}/cancel")),
        ] {
            let (status, body) = api.call(method, &uri, token, Some(new_task())).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri} {token:?}");
            assert_eq!(body["error"]["rule"], "unauthorized");
        }
    }
    assert_eq!(api.event_count().await, before);

    // A Basic header is not a bearer token.
    let request = Request::builder()
        .uri("/tasks")
        .header(header::AUTHORIZATION, format!("Basic {}", api.tokens.human))
        .body(Body::empty())
        .unwrap();
    let response = api.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
}

/// The token decides the actor, and the policy decides what it may do: the
/// agent's token may comment but not create, nor cancel a task it did not
/// create (change B).
#[tokio::test]
async fn the_token_actor_is_checked_by_the_policy() {
    let api = api().await;
    let id = api.create().await;

    let (status, body) = api
        .call(
            Method::POST,
            "/tasks",
            Some(&api.tokens.agent),
            Some(new_task()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["rule"], "policy.actor_kind");

    let (status, body) = api
        .call(
            Method::POST,
            &format!("/tasks/{id}/cancel"),
            Some(&api.tokens.agent),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["rule"], "policy.not_creator");

    let (status, body) = api
        .call(
            Method::POST,
            &format!("/tasks/{id}/comments"),
            Some(&api.tokens.agent),
            Some(json!({"body": "picking this up soon"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        body["events"][0]["actor"],
        json!({"kind": "agent", "worker": "release-notes-agent", "version": "0.1.0"})
    );
}

/// An unknown task is 404. A command on it is refused and recorded; a read
/// writes nothing.
#[tokio::test]
async fn an_unknown_task_is_404() {
    let api = api().await;
    let missing = "01KC0000000000000000000000";
    for uri in [
        format!("/tasks/{missing}"),
        format!("/tasks/{missing}/events"),
    ] {
        let (status, body) = api.get(&uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["rule"], "task_not_found");
        assert!(body["error"].get("event").is_none());
    }
    assert_eq!(api.event_count().await, 0);

    let (status, body) = api
        .post(&format!("/tasks/{missing}/comments"), json!({"body": "hi"}))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let events = api.app.store().events().await.unwrap();
    assert_refused(&events, &body, "task_not_found");
}

/// The error body's shape, frozen. The event id is random, so it is checked
/// and then replaced.
#[tokio::test]
async fn error_body_shape() {
    let api = api().await;
    let mut body = new_task();
    body["inputs"] = json!({"range": "main"});
    let (status, mut response) = api.post("/tasks", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(response["error"]["event"].is_string());
    response["error"]["event"] = json!("[event id]");
    insta::assert_json_snapshot!(response);
}

/// Week 2 T1.3: a token the board revoked is refused like one it never
/// issued, before any command runs.
#[tokio::test]
async fn a_revoked_token_is_401() {
    let api = api().await;
    let rotate = Command::RotateToken {
        worker: WorkerId::from("release-notes-agent"),
    };
    let fresh = match api.app.handle_as(Principal::admin(), rotate).await.unwrap() {
        Outcome::WorkerAccepted {
            token: Some(token), ..
        } => token,
        other => panic!("{other:?}"),
    };
    let before = api.event_count().await;

    let (status, body) = api
        .call(Method::GET, "/tasks", Some(&api.tokens.agent), None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["rule"], "unauthorized");
    let claim = json!({"task_type": "release-notes.draft"});
    let (status, _) = api
        .call(
            Method::POST,
            "/tasks/claim",
            Some(&api.tokens.agent),
            Some(claim.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(api.event_count().await, before, "a 401 writes nothing");

    // The new token works, as the same agent.
    let (status, _) = api
        .call(Method::POST, "/tasks/claim", Some(&fresh), Some(claim))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

/// Week 2 T1.3: a known token outside its scope gets 403 and the refusal
/// is in the log: a connector may create tasks but never claim one.
#[tokio::test]
async fn an_out_of_scope_call_is_403_and_recorded() {
    let api = api().await;
    let id = api.create().await;

    let (status, body) = api
        .call(
            Method::POST,
            &format!("/tasks/{id}/claim"),
            Some(&api.tokens.connector),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["rule"], "policy.scope");
    assert_eq!(body["error"]["reason"], "a connector token cannot claim");
    let event_id = body["error"]["event"].as_str().unwrap().to_owned();

    let (_, events) = api.get(&format!("/tasks/{id}/events")).await;
    let refused = events
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == event_id.as_str())
        .expect("the refusal is in the task's events");
    assert_eq!(refused["kind"]["type"], "command_rejected");
    assert_eq!(refused["kind"]["rule"], "policy.scope");
    assert_eq!(
        refused["actor"],
        json!({"kind": "connector", "name": "github"})
    );
    assert!(refused["version"].is_null());

    // Claiming the next task is refused the same way, empty queue or not,
    // and names no task.
    for _ in 0..2 {
        let (status, body) = api
            .call(
                Method::POST,
                "/tasks/claim",
                Some(&api.tokens.connector),
                Some(json!({"task_type": "release-notes.draft"})),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"]["rule"], "policy.scope");
    }

    // Inside its scope, the connector works as before.
    let (status, _) = api
        .call(
            Method::POST,
            "/tasks",
            Some(&api.tokens.connector),
            Some(new_task()),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
}

/// Week 3, T1.3 over HTTP: a bad plan is a 400 `invalid_plan`, and an
/// accepted run's response lists the children it created under `cascade`.
#[tokio::test]
async fn a_run_submits_its_plan_over_http() {
    let api = api().await;
    let planner = common::register(
        &api.app,
        common::new_worker(
            "planner",
            magent_core::WorkerKind::Agent,
            &["release-notes.run"],
        ),
    )
    .await;
    let (status, body) = api
        .post(
            "/tasks",
            json!({
                "task_type": "release-notes.run",
                "title": "Release notes for v0.2",
                "inputs": {"range": "v0.1..v0.2"},
                "source": {"system": "cli"},
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["task"]["id"].as_str().unwrap().to_owned();
    let (status, body) = api
        .call(
            Method::POST,
            &format!("/tasks/{id}/claim"),
            Some(&planner),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let lease = body["lease"]["id"].as_str().unwrap().to_owned();
    let submit = |children: Value| json!({"result": {"children": children}});

    let bad = submit(json!([
        {"step": "draft", "type": "release-notes.draft", "title": "Draft",
         "inputs": {"range": "v0.1..v0.2"}, "deps": ["pr-1"]}
    ]));
    let uri = format!("/leases/{lease}/submit");
    let (status, body) = api
        .call(Method::POST, &uri, Some(&planner), Some(bad))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["rule"], "invalid_plan");

    let good = submit(json!([
        {"step": "pr-1", "type": "summarise-pr", "title": "Summarise #1",
         "inputs": {"pr": 1, "range": "v0.1..v0.2"}},
        {"step": "draft", "type": "release-notes.draft", "title": "Draft",
         "inputs": {"range": "v0.1..v0.2"}, "deps": ["pr-1"]}
    ]));
    let (status, body) = api
        .call(Method::POST, &uri, Some(&planner), Some(good))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["state"], "done");
    let cascade = body["cascade"].as_array().unwrap();
    assert_eq!(cascade.len(), 2);
    assert_eq!(cascade[1]["kind"]["state"], "blocked");
    assert_eq!(cascade[1]["kind"]["task"]["parent"], json!(id));
    api.assert_projection_exact().await;
}

/// Week 3, T4.2: `GET /policies` tells a connector each type's intake and
/// input schema, for any valid token; nothing without one.
#[tokio::test]
async fn policies_route_lists_intake_and_inputs() {
    let api = api().await;
    let (status, _) = api.call(Method::GET, "/policies", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = api
        .call(Method::GET, "/policies", Some(&api.tokens.connector), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let types: Vec<&str> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["task_type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        [
            "chore",
            "classify-task",
            "plan",
            "plan.step",
            "release-notes.draft",
            "release-notes.run",
            "sign-off",
            "summarise-pr",
            "translate"
        ]
    );
    let run = &body[5];
    assert_eq!(run["autonomy"], "L4");
    assert_eq!(
        run["intake"],
        json!({"github": {"label": "task:release-notes"}})
    );
    assert_eq!(run["input_schema"]["required"], json!(["range"]));
    assert!(run["input_schema"]["properties"]["description"].is_object());
    // A type with no intake says so with an empty block.
    assert_eq!(body[1]["intake"], json!({}));
    // Who may create, claim or approve is not part of the answer.
    assert!(run.get("create").is_none() && run.get("claim").is_none());
}
