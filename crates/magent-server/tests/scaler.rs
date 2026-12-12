//! Week 7 day 4, design decision 19: the scaler's token and its routes.
//!
//! A `scaler` worker's capabilities name the pools it may scale. Its token
//! reads demand and pools, starts a pool's slot (the slot's worker brought
//! in line with the pool and enabled, and a one-time join code for its
//! instance), stops one (the worker disabled, its token revoked, its claims
//! released), and records each scale step as `pool_scaled`. It can do
//! nothing else: not claim, create, approve, change a pool or a policy, or
//! read tasks and workers.

mod common;

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::repo;
use http_body_util::BodyExt;
use magent_server::{App, Config, FakeClock, router};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

const CLASSIFY: &str = "classify-task";

const CLASSIFIERS: &str = "\
pool: classifiers
provider: fake
start:
  command: [release-notes-agent, --role, classifier]
worker:
  kind: agent
  owner: gautier
  capabilities: [classify-task]
  labels: { net: internal }
scale:
  max: 3
";

const GPU: &str = "\
pool: gpu
provider: fake
worker:
  kind: agent
  owner: gautier
  capabilities: [classify-task]
  labels: { net: internal, gpu: \"true\" }
scale:
  max: 1
";

struct Board {
    router: Router,
    app: App,
    clock: Arc<FakeClock>,
    admin: String,
    gautier: String,
    agent: String,
    scaler: String,
    _dir: TempDir,
}

fn config(dir: &Path) -> Config {
    Config {
        database: dir.join("board.sqlite"),
        data_dir: dir.join("board.data"),
        admins: vec!["gautier".to_owned()],
        policies: repo("policies"),
        pools: Some(dir.join("pools")),
    }
}

async fn board() -> Board {
    let dir = tempfile::tempdir().unwrap();
    let pools = dir.path().join("pools");
    std::fs::create_dir_all(&pools).unwrap();
    std::fs::write(pools.join("classifiers.yaml"), CLASSIFIERS).unwrap();
    std::fs::write(pools.join("gpu.yaml"), GPU).unwrap();
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let app = App::open(&config(dir.path()), clock.clone()).await.unwrap();
    let admin = app.bootstrap_admin().await.unwrap().unwrap();
    let mut board = Board {
        router: router(app.clone()),
        app,
        clock,
        admin,
        gautier: String::new(),
        agent: String::new(),
        scaler: String::new(),
        _dir: dir,
    };
    board.gautier = board.register("gautier", "human", &[]).await;
    board.agent = board.register("helper", "agent", &[CLASSIFY]).await;
    // A scaler of the classifiers pool only.
    board.scaler = board.register("scaler", "scaler", &["classifiers"]).await;
    board
}

impl Board {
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

    async fn get(&self, uri: &str, token: &str) -> (StatusCode, Value) {
        self.call(Method::GET, uri, Some(token), None).await
    }

    async fn post(&self, uri: &str, token: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, uri, Some(token), Some(body)).await
    }

    async fn register(&self, id: &str, kind: &str, can: &[&str]) -> String {
        let record = json!({
            "id": id, "kind": kind, "owner": "gautier", "capabilities": can,
            "version": "0.1.0",
        });
        let (status, body) = self.post("/workers", &self.admin, record).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["token"].as_str().unwrap().to_owned()
    }

    async fn start(&self, token: &str, pool: &str, slot: u32) -> (StatusCode, Value) {
        let uri = format!("/pools/{pool}/slots/{slot}/start");
        self.call(Method::POST, &uri, Some(token), None).await
    }

    async fn stop(&self, token: &str, pool: &str, slot: u32) -> (StatusCode, Value) {
        let uri = format!("/pools/{pool}/slots/{slot}/stop");
        self.post(&uri, token, json!({ "reason": "idle for 300s" }))
            .await
    }

    async fn join(&self, code: &str) -> String {
        let (status, body) = self
            .call(Method::POST, "/join", None, Some(json!({ "code": code })))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["token"].as_str().unwrap().to_owned()
    }

    async fn pool_events(&self, pool: &str) -> Vec<Value> {
        let (status, body) = self.get(&format!("/pools/{pool}"), &self.admin).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["events"].as_array().unwrap().clone()
    }

    async fn worker(&self, id: &str) -> Value {
        let (status, body) = self.get(&format!("/workers/{id}"), &self.admin).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn classify(&self) -> Value {
        let task = json!({
            "task_type": CLASSIFY,
            "title": "Which type is this step?",
            "inputs": {"title": "Draft notes", "candidates": [{"type": "chore"}]},
            "source": {"system": "cli"},
            "requires": ["net=internal"],
        });
        let (status, body) = self.post("/tasks", &self.gautier, task).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["task"].clone()
    }

    async fn assert_projection_exact(&self) {
        let diff = self.app.store().check_projection().await.unwrap();
        assert!(diff.is_empty(), "projection differs from the log: {diff:?}");
    }
}

fn kinds(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|e| e["kind"]["type"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_started_slot_is_the_pools_worker_and_its_instance_joins_with_the_code() {
    let board = board().await;
    let (status, started) = board.start(&board.scaler, "classifiers", 1).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    // The slot's worker is the pool's: an agent with its owner,
    // capabilities and labels, recorded as the scaler's doing.
    let worker = &started["worker"];
    assert_eq!(worker["id"], "classifiers-1");
    assert_eq!(worker["kind"], "agent");
    assert_eq!(worker["owner"], "gautier");
    assert_eq!(worker["capabilities"], json!([CLASSIFY]));
    assert_eq!(worker["labels"], json!({ "net": "internal" }));
    let events = started["events"].as_array().unwrap();
    assert_eq!(kinds(events), ["worker_registered", "worker_token_rotated"]);
    for event in events {
        assert_eq!(
            event["actor"],
            json!({ "kind": "scaler", "name": "scaler" })
        );
    }
    // A join code, never a token.
    let code = started["code"].as_str().unwrap();
    assert!(code.starts_with("mgj_"), "{code}");
    assert!(started.get("token").is_none());
    assert!(started["expires_at"].is_string());

    // The instance trades the code for its token, and works like any
    // worker: its labels match the task's requirements.
    let token = board.join(code).await;
    let task = board.classify().await;
    let id = task["id"].as_str().unwrap();
    let (status, claimed) = board
        .post(&format!("/tasks/{id}/claim"), &token, json!({}))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{claimed}");

    let (status, slots) = board.get("/pools/classifiers/slots", &board.scaler).await;
    assert_eq!(status, StatusCode::OK, "{slots}");
    let slots = slots.as_array().unwrap();
    assert_eq!(slots.len(), 3, "slots 1 to max");
    assert_eq!(slots[0]["worker"], "classifiers-1");
    assert_eq!(slots[0]["status"], "active");
    assert_eq!(slots[0]["held"], json!([id]));
    assert!(slots[0].get("idle_since").is_none(), "busy: {}", slots[0]);
    assert!(slots[1].get("status").is_none(), "never registered");

    // Stopping the slot revokes the token and sends the task back.
    let (status, stopped) = board.stop(&board.scaler, "classifiers", 1).await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    assert_eq!(
        kinds(stopped["events"].as_array().unwrap()),
        ["worker_disabled"]
    );
    assert!(stopped.get("code").is_none());
    let (status, _) = board.get("/inbox", &token).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "the token is revoked");
    let (_, task) = board.get(&format!("/tasks/{id}"), &board.admin).await;
    assert_eq!(task["state"], "queued");
    let (_, slots) = board.get("/pools/classifiers/slots", &board.scaler).await;
    assert_eq!(slots[0]["status"], "disabled");
    assert_eq!(slots[0]["held"], json!([]));
    assert!(slots[0]["idle_since"].is_string());

    // A second stop, and a stop of a slot never started, change nothing.
    let (status, again) = board.stop(&board.scaler, "classifiers", 1).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["events"], json!([]));
    let (status, never) = board.stop(&board.scaler, "classifiers", 3).await;
    assert_eq!(status, StatusCode::OK, "{never}");
    assert_eq!(never["worker"], Value::Null);

    // Starting it again enables the same worker and issues a new code; the
    // worker's record stays bounded.
    let (status, restarted) = board.start(&board.scaler, "classifiers", 1).await;
    assert_eq!(status, StatusCode::CREATED, "{restarted}");
    assert_eq!(
        kinds(restarted["events"].as_array().unwrap()),
        ["worker_enabled"]
    );
    let token = board.join(restarted["code"].as_str().unwrap()).await;
    let (status, _) = board.get("/inbox", &token).await;
    assert_eq!(status, StatusCode::OK);

    board.assert_projection_exact().await;
}

#[tokio::test]
async fn a_started_slot_follows_the_pool_and_never_takes_a_worker_that_is_not_its_own() {
    let board = board().await;
    let (status, _) = board.start(&board.scaler, "classifiers", 1).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = board.stop(&board.scaler, "classifiers", 1).await;
    assert_eq!(status, StatusCode::OK);

    // An admin person changes the pool's labels; the next start brings the
    // slot's worker in line, saying why.
    let change = json!({
        "changes": { "worker": { "labels": { "net": "internal", "model": "haiku" } } },
        "reason": "try haiku",
    });
    let (status, body) = board
        .call(
            Method::PATCH,
            "/pools/classifiers",
            Some(&board.gautier),
            Some(change),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, started) = board.start(&board.scaler, "classifiers", 1).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let events = started["events"].as_array().unwrap();
    assert_eq!(kinds(events), ["worker_labels_changed", "worker_enabled"]);
    assert!(
        events[0]["kind"]["reason"]
            .as_str()
            .unwrap()
            .contains("revision 2"),
        "{}",
        events[0]
    );
    assert_eq!(started["worker"]["labels"]["model"], "haiku");

    // A worker of a slot's id that someone registered by hand is not the
    // pool's: the scaler leaves it alone.
    let record = json!({
        "id": "classifiers-2", "kind": "human", "owner": "dana",
        "capabilities": [], "version": "1",
    });
    let (status, _) = board.post("/workers", &board.admin, record).await;
    assert_eq!(status, StatusCode::CREATED);
    for (status, body) in [
        board.start(&board.scaler, "classifiers", 2).await,
        board.stop(&board.scaler, "classifiers", 2).await,
    ] {
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["rule"], "pool.slot");
    }
    assert_eq!(
        board.worker("classifiers-2").await["worker"]["status"],
        "active"
    );

    // Nor one that looks like the pool's own: an agent of the pool's owner
    // with a slot's id, registered by hand, keeps its token, capabilities
    // and labels.
    let record = json!({
        "id": "classifiers-3", "kind": "agent", "owner": "gautier",
        "capabilities": [CLASSIFY], "version": "1",
    });
    let (status, _) = board.post("/workers", &board.admin, record).await;
    assert_eq!(status, StatusCode::CREATED);
    for (status, body) in [
        board.start(&board.scaler, "classifiers", 3).await,
        board.stop(&board.scaler, "classifiers", 3).await,
    ] {
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["rule"], "pool.slot");
    }
    let hand = board.worker("classifiers-3").await;
    assert_eq!(hand["worker"]["status"], "active");
    assert_eq!(hand["worker"]["labels"], json!({}));

    // A slot past the pool's max does not start.
    let (status, body) = board.start(&board.scaler, "classifiers", 4).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["rule"], "pool.slot");
    let events = board.pool_events("classifiers").await;
    let rejected: Vec<&Value> = events
        .iter()
        .filter(|e| e["kind"]["type"] == "command_rejected")
        .collect();
    assert_eq!(rejected.len(), 5, "each refusal is on the pool's stream");
    assert_eq!(rejected[4]["kind"]["command"]["type"], "start_slot");

    board.assert_projection_exact().await;
}

#[tokio::test]
async fn a_scale_step_is_recorded_with_the_demand_and_changes_no_pool() {
    let board = board().await;
    let step = json!({ "from": 0, "to": 2, "queued": 3, "wanted": 2 });
    let (status, body) = board
        .post("/pools/classifiers/scaled", &board.scaler, step)
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["pool"]["revision"], 1, "the pool is as it was");
    let event = &body["events"][0];
    assert_eq!(event["kind"]["type"], "pool_scaled");
    assert_eq!(event["kind"]["queued"], 3);
    assert_eq!(event["version"], Value::Null);
    assert_eq!(event["actor"]["kind"], "scaler");

    // A person's change based on revision 1 still applies.
    let change = json!({
        "changes": { "scale": { "max": 5 } },
        "reason": "release week",
        "expected_revision": 1,
    });
    let (status, body) = board
        .call(
            Method::PATCH,
            "/pools/classifiers",
            Some(&board.gautier),
            Some(change),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for step in [
        json!({ "from": 2, "to": 2, "queued": 3, "wanted": 2 }),
        json!({ "from": 0, "to": 6, "queued": 9, "wanted": 5 }),
    ] {
        let (status, body) = board
            .post("/pools/classifiers/scaled", &board.scaler, step)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["rule"], "pool.slot");
    }
    let events = board.pool_events("classifiers").await;
    assert_eq!(
        kinds(&events),
        [
            "pool_created",
            "pool_scaled",
            "pool_changed",
            "command_rejected",
            "command_rejected"
        ]
    );
    board.assert_projection_exact().await;
}

#[tokio::test]
async fn a_scaler_token_reads_demand_and_scales_its_pools_and_does_nothing_else() {
    let board = board().await;
    let scaler = &board.scaler;
    for uri in [
        "/demand",
        "/pools",
        "/pools/classifiers",
        "/pools/classifiers/slots",
    ] {
        let (status, body) = board.get(uri, scaler).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    }
    // The slots of a pool it does not scale are closed to it: that is
    // how it learns to leave the pool alone.
    let (status, body) = board.get("/pools/gpu/slots", scaler).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "pool.not_scaler");
    // Every other route is closed to it, reads included.
    let task = board.classify().await;
    let id = task["id"].as_str().unwrap();
    for (method, uri, body) in [
        (Method::GET, "/tasks".to_owned(), None),
        (Method::GET, format!("/tasks/{id}"), None),
        (Method::GET, "/workers".to_owned(), None),
        (Method::GET, "/inbox".to_owned(), None),
        (Method::GET, "/metrics/ladder".to_owned(), None),
        (Method::POST, format!("/tasks/{id}/claim"), Some(json!({}))),
        (
            Method::POST,
            "/tasks/claim".to_owned(),
            Some(json!({ "task_type": CLASSIFY })),
        ),
        (
            Method::POST,
            "/workers/scaler/capabilities".to_owned(),
            Some(json!({ "capabilities": ["classifiers", "gpu"] })),
        ),
        (
            Method::POST,
            format!("/policies/{CLASSIFY}/rung"),
            Some(json!({ "to": "L4", "reason": "faster" })),
        ),
    ] {
        let (status, body) = board.call(method, &uri, Some(scaler), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
        assert_eq!(body["error"]["rule"], "policy.scope", "{uri}");
    }
    // It never changes a pool, its own included: refused and recorded.
    let change = json!({ "changes": { "scale": { "max": 64 } }, "reason": "more" });
    let (status, body) = board
        .call(
            Method::PATCH,
            "/pools/classifiers",
            Some(scaler),
            Some(change),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "policy.scope");

    // Another pool's slots are not its to start.
    let (status, body) = board.start(scaler, "gpu", 1).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "pool.not_scaler");
    let events = board.pool_events("gpu").await;
    assert_eq!(kinds(&events), ["pool_created", "command_rejected"]);

    // No other token starts or stops a slot; the admin token may.
    for token in [&board.agent, &board.gautier] {
        let (status, body) = board.start(token, "classifiers", 1).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"]["rule"], "policy.scope");
    }
    let (status, body) = board.start(&board.admin, "gpu", 1).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // A disabled scaler's token is revoked like any other.
    let (status, _) = board
        .post("/workers/scaler/disable", &board.admin, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = board.get("/demand", scaler).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    board.assert_projection_exact().await;
}

#[tokio::test]
async fn a_slot_is_idle_since_its_last_claim_ended() {
    let board = board().await;
    let (_, started) = board.start(&board.scaler, "classifiers", 1).await;
    let token = board.join(started["code"].as_str().unwrap()).await;
    let joined_at = board.app.now();
    let (_, slots) = board.get("/pools/classifiers/slots", &board.scaler).await;
    let since = OffsetDateTime::parse(
        slots[0]["idle_since"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    assert_eq!(since, joined_at, "idle since it joined");

    board.clock.advance(Duration::minutes(10));
    let task = board.classify().await;
    let id = task["id"].as_str().unwrap();
    let (status, claimed) = board
        .post(&format!("/tasks/{id}/claim"), &token, json!({}))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{claimed}");
    let lease = claimed["lease"]["id"].as_str().unwrap().to_owned();
    board.clock.advance(Duration::minutes(1));
    let released_at = board.app.now();
    let (status, _) = board
        .post(&format!("/leases/{lease}/release"), &token, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK);
    board.clock.advance(Duration::minutes(1));
    let (_, slots) = board.get("/pools/classifiers/slots", &board.scaler).await;
    let since = OffsetDateTime::parse(
        slots[0]["idle_since"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    assert_eq!(since, released_at, "idle since its claim ended");
}
