//! Week 2 T2.1 to T2.3: the worker registry over HTTP. The admin token
//! registers and changes workers; a worker's own token cannot. Disabling a
//! worker revokes its token and releases its claims; a worker that reports
//! a new version is recorded before its claim.

mod common;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::{AGENT, TYPE, repo};
use http_body_util::BodyExt;
use magent_core::WorkerId;
use magent_server::{App, Config, FakeClock, router};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use tower::ServiceExt;

struct Api {
    router: Router,
    app: App,
    admin: String,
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
    let admin = app.bootstrap_admin().await.unwrap().expect("first start");
    Api {
        router: router(app.clone()),
        app,
        admin,
        _dir: dir,
    }
}

fn agent_record() -> Value {
    json!({
        "id": AGENT,
        "kind": "agent",
        "owner": "gautier",
        "capabilities": [TYPE],
        "version": "0.1.0",
    })
}

impl Api {
    async fn call(
        &self,
        method: Method,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let body = body.map_or_else(Body::empty, |json| Body::from(json.to_string()));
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

    async fn post(&self, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call(Method::POST, uri, token, body).await
    }

    async fn get(&self, uri: &str, token: &str) -> (StatusCode, Value) {
        self.call(Method::GET, uri, token, None).await
    }

    /// Register a worker as the admin; return its token.
    async fn register(&self, record: Value) -> String {
        let (status, body) = self.post("/workers", &self.admin, Some(record)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["token"].as_str().unwrap().to_owned()
    }

    async fn create(&self, token: &str) -> String {
        let task = json!({
            "task_type": TYPE,
            "title": "Release notes for v1.3",
            "inputs": {"range": "v1.2..v1.3"},
            "source": {"system": "cli"},
        });
        let (status, body) = self.post("/tasks", token, Some(task)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["task"]["id"].as_str().unwrap().to_owned()
    }

    async fn worker_log(&self, id: &str) -> Vec<magent_core::Event> {
        self.app
            .store()
            .worker_events(&WorkerId::from(id))
            .await
            .unwrap()
    }

    async fn assert_projection_exact(&self) {
        let diff = self.app.store().check_projection().await.unwrap();
        assert!(diff.is_empty(), "projection differs from the log: {diff:?}");
    }
}

/// T2.1: the admin registers a worker; the answer carries its token once,
/// and the reads list it without one.
#[tokio::test]
async fn the_admin_registers_and_reads_workers() {
    let api = api().await;
    let (status, body) = api.post("/workers", &api.admin, Some(agent_record())).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let token = body["token"].as_str().unwrap();
    assert!(token.starts_with("mgt_"));
    assert_eq!(body["worker"]["id"], AGENT);
    assert_eq!(body["worker"]["status"], "active");
    let kinds: Vec<_> = body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"]["type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["worker_registered", "worker_token_rotated"]);
    assert!(!body.to_string().contains("hash"));

    // The token works, as the agent.
    let (status, list) = api.get("/workers", token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (status, shown) = api.get(&format!("/workers/{AGENT}"), &api.admin).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shown["worker"]["capabilities"], json!([TYPE]));
    assert_eq!(shown["events"].as_array().unwrap().len(), 2);
    assert!(
        !shown.to_string().contains(token),
        "a read never shows a token"
    );

    // Registering the same id again is a conflict, recorded.
    let (status, body) = api.post("/workers", &api.admin, Some(agent_record())).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["rule"], "already_exists");
    assert!(body["error"]["event"].is_string());

    // An unknown worker is 404; an unknown capability is 400.
    let (status, body) = api.get("/workers/nobody", &api.admin).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["rule"], "worker_not_found");
    let (status, body) = api.post("/workers/nobody/disable", &api.admin, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["rule"], "worker_not_found");
    let mut unknown = agent_record();
    unknown["id"] = json!("typo-agent");
    unknown["capabilities"] = json!(["release-notes.drfat"]);
    let (status, body) = api.post("/workers", &api.admin, Some(unknown)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["rule"], "policy.unknown_task_type");

    // A malformed record is 400 and writes nothing.
    let before = api.app.store().log().await.unwrap().len();
    let (status, _) = api
        .post(
            "/workers",
            &api.admin,
            Some(json!({"id": "x", "role": "admin"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(api.app.store().log().await.unwrap().len(), before);
    api.assert_projection_exact().await;
}

/// T2.1: an agent's token cannot register a worker, widen its own
/// capabilities, set its own labels or enable a worker. Each is 403 under `policy.scope`, and
/// each refusal is a `command_rejected` on the worker's stream.
#[tokio::test]
async fn agent_token_cannot_register_or_widen() {
    let api = api().await;
    let token = api.register(agent_record()).await;
    let before = api.worker_log(AGENT).await.len();

    let mut other = agent_record();
    other["id"] = json!("helper-agent");
    let calls = [
        ("/workers".to_owned(), Some(other), "helper-agent"),
        (
            format!("/workers/{AGENT}/capabilities"),
            Some(json!({"capabilities": [TYPE, "anything"]})),
            AGENT,
        ),
        (
            format!("/workers/{AGENT}/labels"),
            Some(json!({"labels": {"data": "confidential"}, "reason": "mine"})),
            AGENT,
        ),
        (format!("/workers/{AGENT}/enable"), None, AGENT),
        (format!("/workers/{AGENT}/rotate-token"), None, AGENT),
        (format!("/workers/{AGENT}/disable"), None, AGENT),
    ];
    for (uri, body, stream) in calls {
        let (status, response) = api.post(&uri, &token, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {response}");
        assert_eq!(response["error"]["rule"], "policy.scope", "{uri}");
        let event_id = response["error"]["event"].as_str().unwrap();
        let log = api.worker_log(stream).await;
        let refused = log.last().unwrap();
        assert_eq!(refused.id.to_string(), event_id);
        assert_eq!(refused.kind.name(), "command_rejected");
        assert_eq!(refused.version, None);
    }

    // Nothing about the agent changed, and no helper exists.
    let worker = api
        .app
        .store()
        .worker(&WorkerId::from(AGENT))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(worker.capabilities, [TYPE]);
    assert!(worker.labels.is_empty());
    assert_eq!(worker.revision, 2);
    assert_eq!(api.worker_log(AGENT).await.len(), before + 5);
    assert!(
        api.app
            .store()
            .worker(&WorkerId::from("helper-agent"))
            .await
            .unwrap()
            .is_none()
    );
    // The agent's token still works.
    let (status, _) = api.get("/workers", &token).await;
    assert_eq!(status, StatusCode::OK);
    api.assert_projection_exact().await;
}

/// T2.2: disabling a worker revokes its token and, in the same
/// transaction, releases every task it held back to the queue under
/// `lease_released` by the system, reason `worker_disabled`.
#[tokio::test]
async fn disabling_worker_revokes_token_and_releases_claims() {
    let api = api().await;
    let agent = api.register(agent_record()).await;
    let person = api
        .register(json!({
            "id": "gautier",
            "kind": "human",
            "owner": "gautier",
            "capabilities": [],
            "version": "0.1.0",
        }))
        .await;
    let first = api.create(&person).await;
    let second = api.create(&person).await;
    for id in [&first, &second] {
        let (status, body) = api.post(&format!("/tasks/{id}/claim"), &agent, None).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }

    let (status, body) = api
        .post(
            &format!("/workers/{AGENT}/disable"),
            &api.admin,
            Some(json!({"reason": "misbehaving"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["worker"]["status"], "disabled");
    assert_eq!(body["events"][0]["kind"]["type"], "worker_disabled");
    assert_eq!(body["events"][0]["kind"]["reason"], "misbehaving");
    let released = body["released"].as_array().unwrap();
    assert_eq!(released.len(), 2);
    for event in released {
        assert_eq!(event["kind"]["type"], "lease_released");
        assert_eq!(event["kind"]["reason"], "worker_disabled");
        assert_eq!(event["actor"], json!({"kind": "system"}));
    }

    // The token is revoked: 401 before any command runs.
    let (status, _) = api.get("/workers", &agent).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // Both tasks are back in the queue, with no lease.
    for id in [&first, &second] {
        let (_, task) = api.get(&format!("/tasks/{id}"), &person).await;
        assert_eq!(task["state"], "queued");
        assert!(task["holder"].is_null());
        let (_, events) = api.get(&format!("/tasks/{id}/events"), &person).await;
        let last = events.as_array().unwrap().last().unwrap().clone();
        assert_eq!(last["kind"]["type"], "lease_released");
    }

    // Disabling twice is a state conflict; enabling brings no token back.
    let (status, body) = api
        .post(&format!("/workers/{AGENT}/disable"), &api.admin, None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["rule"], "invalid_state");
    let (status, _) = api
        .post(&format!("/workers/{AGENT}/enable"), &api.admin, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = api.get("/workers", &agent).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "enable restores no token");

    // A rotation issues a new one, which works.
    let (status, body) = api
        .post(&format!("/workers/{AGENT}/rotate-token"), &api.admin, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let fresh = body["token"].as_str().unwrap();
    let (status, _) = api
        .post(&format!("/tasks/{first}/claim"), fresh, None)
        .await;
    assert_eq!(status, StatusCode::CREATED);
    api.assert_projection_exact().await;
}

/// T2.3: a worker reports its version with a claim and a heartbeat. A new
/// version writes `worker_version_changed` before the claim, and the claim
/// and the result record the version.
#[tokio::test]
async fn version_change_writes_worker_version_changed() {
    let api = api().await;
    let agent = api.register(agent_record()).await;
    let person = api
        .register(json!({
            "id": "gautier",
            "kind": "human",
            "owner": "gautier",
            "capabilities": [],
            "version": "0.1.0",
        }))
        .await;
    api.create(&person).await;

    let (status, claimed) = api
        .post(
            "/tasks/claim",
            &agent,
            Some(json!({"task_type": TYPE, "version": "0.2.0"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{claimed}");
    let event = &claimed["events"][0];
    assert_eq!(event["kind"]["type"], "task_claimed");
    assert_eq!(event["kind"]["worker_version"], "0.2.0");
    assert_eq!(event["actor"]["version"], "0.2.0");

    let log = api.worker_log(AGENT).await;
    let changed = log.last().unwrap();
    assert_eq!(changed.kind.name(), "worker_version_changed");
    let value = serde_json::to_value(changed).unwrap();
    assert_eq!(value["kind"]["from"], "0.1.0");
    assert_eq!(value["kind"]["to"], "0.2.0");
    // Written before the claim.
    let claim_seq = claimed["events"][0]["seq"].as_i64().unwrap();
    assert!(changed.seq < claim_seq);

    // The same version again writes nothing; a heartbeat may report a new one.
    let lease = claimed["lease"]["id"].as_str().unwrap().to_owned();
    let (status, _) = api
        .post(
            &format!("/leases/{lease}/heartbeat"),
            &agent,
            Some(json!({"version": "0.2.0"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(api.worker_log(AGENT).await.len(), log.len());
    let (status, _) = api
        .post(
            &format!("/leases/{lease}/heartbeat"),
            &agent,
            Some(json!({"version": "0.2.1"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(api.worker_log(AGENT).await.len(), log.len() + 1);

    // The result records the version the worker last reported.
    let (status, submitted) = api
        .post(
            &format!("/leases/{lease}/submit"),
            &agent,
            Some(json!({"result": {"markdown": "# v1.3"}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    assert_eq!(submitted["events"][0]["kind"]["worker_version"], "0.2.1");
    let (_, shown) = api.get(&format!("/workers/{AGENT}"), &api.admin).await;
    assert_eq!(shown["worker"]["version"], "0.2.1");

    // An empty version is a malformed request, and writes nothing.
    let other = api.create(&person).await;
    let before = api.app.store().log().await.unwrap().len();
    let (status, _) = api
        .post(
            &format!("/tasks/{other}/claim"),
            &agent,
            Some(json!({"version": " "})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(api.app.store().log().await.unwrap().len(), before);
    api.assert_projection_exact().await;
}

/// Week 7, design decision 18: the admin registers a worker with labels
/// and replaces them with a reason; each change is a
/// `worker_labels_changed` event, the reads show them, and a bad label or
/// a missing reason is refused.
#[tokio::test]
async fn the_admin_sets_labels_with_a_reason() {
    let api = api().await;
    let mut record = agent_record();
    record["labels"] = json!({"net": "internal", "gpu": "true"});
    api.register(record).await;
    let (_, shown) = api.get(&format!("/workers/{AGENT}"), &api.admin).await;
    assert_eq!(
        shown["worker"]["labels"],
        json!({"gpu": "true", "net": "internal"})
    );

    let uri = format!("/workers/{AGENT}/labels");
    let change = json!({
        "labels": {"net": "internal", "model": "opus"},
        "reason": "moved to the opus drafter",
    });
    let (status, body) = api.post(&uri, &api.admin, Some(change.clone())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["worker"]["labels"],
        json!({"model": "opus", "net": "internal"})
    );
    let event = api.worker_log(AGENT).await.pop().unwrap();
    assert_eq!(event.kind.name(), "worker_labels_changed");
    assert_eq!(event.actor, magent_core::Actor::human("admin"));
    let (_, list) = api.get("/workers", &api.admin).await;
    assert_eq!(
        list[0]["labels"],
        json!({"model": "opus", "net": "internal"})
    );

    // The same labels again, a bad label, an empty reason: each refused
    // and recorded; a body without a reason is malformed.
    let refusals = [
        change.clone(),
        json!({"labels": {"gpu": "yes please"}, "reason": "x"}),
        json!({"labels": {"gpu": "true"}, "reason": " "}),
    ];
    for body in refusals {
        let (status, answer) = api.post(&uri, &api.admin, Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
        assert_eq!(answer["error"]["rule"], "invalid_input", "{body}");
        assert!(answer["error"]["event"].is_string());
    }
    let (status, _) = api
        .post(&uri, &api.admin, Some(json!({"labels": {}})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // An empty set clears them.
    let (status, body) = api
        .post(
            &uri,
            &api.admin,
            Some(json!({"labels": {}, "reason": "repurposed"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["worker"]["labels"], json!({}));
    api.assert_projection_exact().await;
}
