//! T5.3: the lease routes over HTTP, driven through the router in process.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use magent_server::{App, Config, FakeClock, Tokens, router};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

const HUMAN: &str = "dev-human-gautier";
const AGENT: &str = "dev-agent-release-notes";
const TYPE: &str = "release-notes.draft";

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

fn start() -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap()
}

struct Api {
    router: Router,
    app: App,
    clock: Arc<FakeClock>,
    _dir: TempDir,
}

/// The repo's policy (autonomy L2), or a copy of it at another autonomy.
async fn api(autonomy: Option<&str>) -> Api {
    let dir = tempfile::tempdir().unwrap();
    let policies = match autonomy {
        None => repo("policies"),
        Some(level) => {
            let policies = dir.path().join("policies");
            std::fs::create_dir(&policies).unwrap();
            let file = format!("{TYPE}.yaml");
            let policy = std::fs::read_to_string(repo("policies").join(&file)).unwrap();
            let policy = policy.replacen("autonomy: L2", &format!("autonomy: {level}"), 1);
            assert!(policy.contains(&format!("autonomy: {level}")));
            std::fs::write(policies.join(file), policy).unwrap();
            policies
        }
    };
    let clock = Arc::new(FakeClock::new(start()));
    let config = Config {
        database: dir.path().join("board.sqlite"),
        policies,
        workers: Some(repo("fixtures/workers.dev.yaml")),
    };
    let app = App::open(&config, clock.clone()).await.unwrap();
    let tokens = Tokens::load(repo("fixtures/tokens.dev.yaml")).unwrap();
    Api {
        router: router(app.clone(), tokens),
        app,
        clock,
        _dir: dir,
    }
}

impl Api {
    async fn call(&self, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(Method::POST)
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

    async fn agent(&self, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call(uri, AGENT, body).await
    }

    async fn create(&self, priority: i32) -> String {
        let task = json!({
            "task_type": TYPE,
            "title": "Release notes for v1.3",
            "inputs": {"range": "v1.2..v1.3"},
            "source": {"system": "cli"},
            "priority": priority,
        });
        let (status, body) = self.call("/tasks", HUMAN, Some(task)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["task"]["id"].as_str().unwrap().to_owned()
    }

    /// Claim a task; return its lease id.
    async fn claim(&self, id: &str) -> String {
        let (status, body) = self.agent(&format!("/tasks/{id}/claim"), None).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["lease"]["id"].as_str().unwrap().to_owned()
    }

    async fn assert_projection_exact(&self) {
        let diff = self.app.store().check_projection().await.unwrap();
        assert!(diff.is_empty(), "projection differs from the log: {diff:?}");
    }
}

fn rfc3339(at: OffsetDateTime) -> Value {
    json!(
        at.format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    )
}

/// T5.3: claim, heartbeat and submit over HTTP; at L2 the result waits for
/// approval. A claim and a heartbeat report the lease and its new expiry.
#[tokio::test]
async fn claim_heartbeat_submit_at_l2_awaits_approval() {
    let api = api(None).await;
    let id = api.create(0).await;

    let (status, body) = api.agent(&format!("/tasks/{id}/claim"), None).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["task"]["state"], "claimed");
    assert_eq!(body["task"]["holder"], "release-notes-agent");
    assert_eq!(body["events"][0]["kind"]["type"], "task_claimed");
    let lease = body["lease"]["id"].as_str().unwrap().to_owned();
    assert_eq!(body["events"][0]["kind"]["lease"], json!(lease));
    assert_eq!(body["lease"]["task"], json!(id));
    assert_eq!(body["lease"]["worker"], "release-notes-agent");
    assert_eq!(
        body["lease"]["expires_at"],
        rfc3339(start() + Duration::seconds(300))
    );
    assert_eq!(body["lease"]["last_heartbeat"], Value::Null);

    api.clock.advance(Duration::seconds(60));
    let (status, body) = api.agent(&format!("/leases/{lease}/heartbeat"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["state"], "in_progress");
    assert_eq!(body["events"][0]["kind"]["type"], "task_started");
    assert_eq!(
        body["lease"]["expires_at"],
        rfc3339(start() + Duration::seconds(360))
    );
    assert_eq!(
        body["lease"]["last_heartbeat"],
        rfc3339(start() + Duration::seconds(60))
    );

    // Later heartbeats write nothing but still move the expiry; `{}` is a
    // valid empty body too.
    api.clock.advance(Duration::seconds(60));
    let (status, body) = api
        .agent(&format!("/leases/{lease}/heartbeat"), Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["events"], json!([]));
    assert_eq!(
        body["lease"]["expires_at"],
        rfc3339(start() + Duration::seconds(420))
    );

    let (status, body) = api
        .agent(
            &format!("/leases/{lease}/submit"),
            Some(json!({"result": {"markdown": "# v1.3"}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["state"], "awaiting_approval");
    assert_eq!(body["task"]["holder"], Value::Null);
    assert_eq!(body["events"][0]["kind"]["type"], "result_submitted");
    assert!(body.get("lease").is_none(), "{body}");

    // The lease ended with the submit.
    let (status, body) = api.agent(&format!("/leases/{lease}/heartbeat"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["rule"], "lease_mismatch");
    api.assert_projection_exact().await;
}

/// T5.3: at L4 a submitted result goes straight to done.
#[tokio::test]
async fn submit_at_l4_is_done() {
    let api = api(Some("L4")).await;
    let id = api.create(0).await;
    let lease = api.claim(&id).await;
    let (status, body) = api
        .agent(
            &format!("/leases/{lease}/submit"),
            Some(json!({"result": {"markdown": "# v1.3"}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["state"], "done");
    api.assert_projection_exact().await;
}

/// `POST /tasks/claim` takes the highest-priority queued task of a type, and
/// answers 204 with no body when none is queued.
#[tokio::test]
async fn claim_next_by_type() {
    let api = api(None).await;
    let next = json!({"task_type": TYPE});
    let (status, body) = api.agent("/tasks/claim", Some(next.clone())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(body, Value::Null);

    api.create(0).await;
    let urgent = api.create(5).await;
    let (status, body) = api.agent("/tasks/claim", Some(next.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["task"]["id"], json!(urgent));
    assert!(body["lease"]["id"].is_string());

    // A type with no policy is a mistake, not an empty queue.
    let (status, body) = api
        .agent("/tasks/claim", Some(json!({"task_type": "no.such-type"})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["rule"], "policy.unknown_task_type");
    api.assert_projection_exact().await;
}

/// A release hands the task back to the queue, where it can be claimed
/// again under a new lease.
#[tokio::test]
async fn release_returns_the_task_to_the_queue() {
    let api = api(None).await;
    let id = api.create(0).await;
    let lease = api.claim(&id).await;

    let (status, body) = api.agent(&format!("/leases/{lease}/release"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["state"], "queued");
    assert_eq!(body["task"]["holder"], Value::Null);
    assert_eq!(body["events"][0]["kind"]["type"], "lease_released");

    let again = api.claim(&id).await;
    assert_ne!(again, lease);
    api.assert_projection_exact().await;
}

/// An expired lease is refused before and after the sweeper runs; after
/// the sweep the task is queued again.
#[tokio::test]
async fn an_expired_lease_is_refused() {
    let api = api(None).await;
    let id = api.create(0).await;
    let lease = api.claim(&id).await;
    api.clock.advance(Duration::seconds(301));

    let (status, body) = api.agent(&format!("/leases/{lease}/heartbeat"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["rule"], "lease_expired");
    assert!(body["error"]["event"].is_string());

    api.app.sweep().await.unwrap();
    let (status, body) = api
        .agent(
            &format!("/leases/{lease}/submit"),
            Some(json!({"result": {"markdown": "late"}})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["rule"], "lease_mismatch");

    let (status, body) = api
        .agent("/tasks/claim", Some(json!({"task_type": TYPE})))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["task"]["id"], json!(id));
    api.assert_projection_exact().await;
}

/// Refusals and malformed requests on the lease routes.
#[tokio::test]
async fn lease_route_errors() {
    let api = api(None).await;
    let id = api.create(0).await;

    // Only agents claim.
    let (status, body) = api.call(&format!("/tasks/{id}/claim"), HUMAN, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "policy.actor_kind");

    let lease = api.claim(&id).await;

    // Claiming a claimed task.
    let (status, body) = api.agent(&format!("/tasks/{id}/claim"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["rule"], "invalid_state");

    // Only the holder, an agent, uses the lease.
    let (status, body) = api
        .call(&format!("/leases/{lease}/release"), HUMAN, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "policy.actor_kind");

    // A result that fails the type's output_schema.
    let (status, body) = api
        .agent(
            &format!("/leases/{lease}/submit"),
            Some(json!({"result": {"text": "no markdown"}})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["rule"], "policy.output_schema");

    // A lease that was never issued.
    let (status, body) = api
        .agent("/leases/01ARZ3NDEKTSV4RRFFQ69G5FAV/heartbeat", None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["rule"], "lease_mismatch");

    // Malformed ids and bodies are 400 and write nothing.
    let before = api.app.store().events().await.unwrap().len();
    for (uri, body) in [
        ("/leases/not-a-lease/heartbeat".to_owned(), None),
        ("/tasks/not-a-task/claim".to_owned(), None),
        (format!("/leases/{lease}/submit"), None),
        (format!("/leases/{lease}/submit"), Some(json!({"res": {}}))),
        (format!("/leases/{lease}/heartbeat"), Some(json!({"x": 1}))),
        (format!("/tasks/{id}/claim"), Some(json!({"x": 1}))),
        ("/tasks/claim".to_owned(), Some(json!({}))),
    ] {
        let (status, reply) = api.agent(&uri, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {reply}");
    }
    assert_eq!(api.app.store().events().await.unwrap().len(), before);

    // No token, no lease.
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/leases/{lease}/heartbeat"))
        .body(Body::empty())
        .unwrap();
    let response = api.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    api.assert_projection_exact().await;
}
