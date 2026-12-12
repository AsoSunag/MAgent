//! Week 7 day 2, design decision 18: task requirements over HTTP. A type's
//! `claim.requires` is the floor and a creator can only add to it; a claim
//! of a named task whose worker's labels miss one is refused 403
//! `claim.requirements`; a claim of the next task skips what the worker
//! cannot take, over one type or several; and a task that no worker can
//! take says so.

mod common;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::{AGENT, TYPE, repo};
use http_body_util::BodyExt;
use magent_server::{App, Config, FakeClock, router};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use tower::ServiceExt;

const CLASSIFY: &str = "classify-task";

struct Api {
    router: Router,
    app: App,
    admin: String,
    _dir: TempDir,
}

/// A board on the repo's policies, with `classify-task` requiring
/// `net=internal` of every worker that claims it.
async fn api() -> Api {
    let dir = tempfile::tempdir().unwrap();
    let policies = dir.path().join("policies");
    std::fs::create_dir(&policies).unwrap();
    for entry in std::fs::read_dir(repo("policies")).unwrap() {
        let path = entry.unwrap().path();
        let mut text = std::fs::read_to_string(&path).unwrap();
        if path.file_name().unwrap() == "classify-task.yaml" {
            text = text.replace(
                "claim:\n  kinds: [agent]\n",
                "claim:\n  kinds: [agent]\n  requires: [net=internal]\n",
            );
            assert!(text.contains("requires"), "the fixture edit applies");
        }
        std::fs::write(policies.join(path.file_name().unwrap()), text).unwrap();
    }
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies,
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
    async fn register(&self, id: &str, kind: &str, can: &[&str], labels: Value) -> String {
        let record = json!({
            "id": id, "kind": kind, "owner": "gautier", "capabilities": can,
            "version": "0.1.0", "labels": labels,
        });
        let (status, body) = self.post("/workers", &self.admin, Some(record)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["token"].as_str().unwrap().to_owned()
    }

    /// A person creates a classify-task with these requirements and this
    /// priority; returns the task as the answer shows it.
    async fn classify(&self, person: &str, requires: &[&str], priority: i32) -> Value {
        let task = json!({
            "task_type": CLASSIFY,
            "title": "Which type is this step?",
            "inputs": {"title": "Draft notes", "candidates": [{"type": "chore"}]},
            "source": {"system": "cli"},
            "priority": priority,
            "requires": requires,
        });
        let (status, body) = self.post("/tasks", person, Some(task)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["task"].clone()
    }

    async fn assert_projection_exact(&self) {
        let diff = self.app.store().check_projection().await.unwrap();
        assert!(diff.is_empty(), "projection differs from the log: {diff:?}");
    }
}

#[tokio::test]
async fn a_creator_adds_to_the_floor_and_a_mismatched_claim_is_refused() {
    let api = api().await;
    let person = api.register("gautier", "human", &[], json!({})).await;
    let plain = api
        .register("plain", "agent", &[CLASSIFY], json!({"net": "internal"}))
        .await;
    let task = api
        .classify(&person, &["gpu=true", "net=internal"], 0)
        .await;
    // The policy's floor first, the creator's after, each once.
    assert_eq!(task["requires"], json!(["net=internal", "gpu=true"]));
    let id = task["id"].as_str().unwrap();
    let created = api
        .app
        .store()
        .task_events(id.parse().unwrap())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&created[0].kind).unwrap()["task"]["requires"],
        json!(["net=internal", "gpu=true"])
    );

    // No worker can take it, so the task view says so.
    let (_, shown) = api.get(&format!("/tasks/{id}"), &person).await;
    assert_eq!(shown["unmatched"], true, "{shown}");
    let (_, list) = api.get("/tasks", &person).await;
    assert_eq!(list[0]["unmatched"], true);

    // A worker missing gpu=true is refused, naming it, and the refusal is
    // on the task's history.
    let (status, body) = api.post(&format!("/tasks/{id}/claim"), &plain, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "claim.requirements");
    assert!(
        body["error"]["reason"]
            .as_str()
            .unwrap()
            .ends_with(": gpu=true"),
        "{body}"
    );
    let (_, events) = api.get(&format!("/tasks/{id}/events"), &person).await;
    let last = events.as_array().unwrap().last().unwrap();
    assert_eq!(last["kind"]["type"], "command_rejected");
    assert_eq!(last["kind"]["rule"], "claim.requirements");
    assert_eq!(last["id"], body["error"]["event"]);
    // Nor does its inbox offer it.
    let (_, inbox) = api.get("/inbox", &plain).await;
    assert_eq!(inbox["claim"], json!([]));

    // A worker that matches is offered it and takes it; once one exists,
    // the task is no longer unmatched.
    let gpu = api
        .register(
            "gpu",
            "agent",
            &[CLASSIFY],
            json!({"net": "internal", "gpu": "true"}),
        )
        .await;
    let (_, shown) = api.get(&format!("/tasks/{id}"), &person).await;
    assert!(shown.get("unmatched").is_none(), "{shown}");
    let (_, inbox) = api.get("/inbox", &gpu).await;
    assert_eq!(inbox["claim"][0]["id"], id);
    let (status, body) = api.post(&format!("/tasks/{id}/claim"), &gpu, None).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    // A claimed task waits for nobody.
    let (_, shown) = api.get(&format!("/tasks/{id}"), &person).await;
    assert!(shown.get("unmatched").is_none(), "{shown}");
    api.assert_projection_exact().await;
}

#[tokio::test]
async fn a_floor_applies_to_a_creator_who_adds_nothing_and_cannot_be_dropped() {
    let api = api().await;
    let person = api.register("gautier", "human", &[], json!({})).await;
    let outside = api
        .register("outside", "agent", &[CLASSIFY], json!({}))
        .await;
    let task = api.classify(&person, &[], 0).await;
    assert_eq!(task["requires"], json!(["net=internal"]));
    let id = task["id"].as_str().unwrap();
    let (status, body) = api
        .post(&format!("/tasks/{id}/claim"), &outside, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "claim.requirements");

    // A bad requirement is malformed; the task is not made.
    let bad = json!({
        "task_type": CLASSIFY, "title": "t",
        "inputs": {"title": "x", "candidates": [{"type": "chore"}]},
        "source": {"system": "cli"}, "requires": ["gpu=="],
    });
    let (status, body) = api.post("/tasks", &person, Some(bad)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn claim_next_skips_tasks_the_worker_cannot_take() {
    let api = api().await;
    let person = api.register("gautier", "human", &[], json!({})).await;
    let plain = api
        .register("plain", "agent", &[CLASSIFY], json!({"net": "internal"}))
        .await;
    let gpu = api
        .register(
            "gpu",
            "agent",
            &[CLASSIFY],
            json!({"net": "internal", "gpu": "true"}),
        )
        .await;
    // The GPU task is first in the queue's order.
    let wants_gpu = api.classify(&person, &["gpu"], 5).await;
    let any = api.classify(&person, &[], 0).await;

    let next = json!({"task_type": CLASSIFY});
    let (status, body) = api.post("/tasks/claim", &plain, Some(next.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["lease"]["task"], any["id"]);
    // Nothing else it can take: an empty queue, not a refusal.
    let (status, _) = api.post("/tasks/claim", &plain, Some(next.clone())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = api.post("/tasks/claim", &gpu, Some(next)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["lease"]["task"], wants_gpu["id"]);
    // Skipping writes nothing on the skipped task.
    let (_, events) = api
        .get(
            &format!("/tasks/{}/events", wants_gpu["id"].as_str().unwrap()),
            &person,
        )
        .await;
    assert!(
        events
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["kind"]["type"] != "command_rejected")
    );
    api.assert_projection_exact().await;
}

#[tokio::test]
async fn one_claim_asks_for_several_types() {
    let api = api().await;
    let person = api.register("gautier", "human", &[], json!({})).await;
    // The repo policy lets only release-notes-agent claim drafts.
    let agent = api
        .register(AGENT, "agent", &[TYPE, CLASSIFY], json!({}))
        .await;
    // A classify-task it cannot take (no net=internal), then a draft.
    api.classify(&person, &[], 9).await;
    let draft = json!({
        "task_type": TYPE, "title": "Release notes for v1.3",
        "inputs": {"range": "v1.2..v1.3"}, "source": {"system": "cli"},
    });
    let (status, body) = api.post("/tasks", &person, Some(draft)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let draft_id = body["task"]["id"].clone();

    let both = json!({"task_types": [CLASSIFY, TYPE], "version": "0.1.0"});
    let (status, body) = api.post("/tasks/claim", &agent, Some(both.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["lease"]["task"], draft_id);
    let (status, _) = api.post("/tasks/claim", &agent, Some(both)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // One of task_type or a non-empty task_types, not both.
    for body in [
        json!({}),
        json!({"task_types": []}),
        json!({"task_type": TYPE, "task_types": [TYPE]}),
    ] {
        let (status, answer) = api.post("/tasks/claim", &agent, Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
    }
    // A type the board does not know is a mistake, not an empty queue.
    let (status, answer) = api
        .post(
            "/tasks/claim",
            &agent,
            Some(json!({"task_types": [TYPE, "no-such-type"]})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["error"]["rule"], "policy.unknown_task_type");
    api.assert_projection_exact().await;
}

#[tokio::test]
async fn a_type_the_worker_may_not_claim_does_not_hide_the_others() {
    let api = api().await;
    let person = api.register("gautier", "human", &[], json!({})).await;
    // The repo policy lets only release-notes-agent claim drafts, so this
    // worker may claim classify-task but not drafts.
    let other = api
        .register(
            "other",
            "agent",
            &[TYPE, CLASSIFY],
            json!({"net": "internal"}),
        )
        .await;
    // Neither type: no worker capability at all.
    let neither = api
        .register("neither", "agent", &[], json!({"net": "internal"}))
        .await;
    // The draft is first in the queue's order.
    let draft = json!({
        "task_type": TYPE, "title": "Release notes for v1.3",
        "inputs": {"range": "v1.2..v1.3"}, "source": {"system": "cli"},
        "priority": 9,
    });
    let (status, body) = api.post("/tasks", &person, Some(draft)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let classify = api.classify(&person, &[], 0).await;

    // A worker that may claim neither type is refused, as before.
    let both = json!({"task_types": [TYPE, CLASSIFY]});
    let (status, body) = api.post("/tasks/claim", &neither, Some(both.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // The draft it may not claim is passed over for the classify-task.
    let (status, body) = api.post("/tasks/claim", &other, Some(both.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["lease"]["task"], classify["id"]);
    // Only drafts are left, which it may not claim: nothing to claim.
    let (status, body) = api.post("/tasks/claim", &other, Some(both)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    api.assert_projection_exact().await;
}
