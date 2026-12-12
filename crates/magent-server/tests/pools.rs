//! Week 7 day 3, design decision 19: pools are board state, seeded from
//! `pools/*.yaml` as `pool_created`, changed only by admin people as
//! `pool_changed` (CLI, UI, MCP), and `GET /demand` groups the waiting work
//! with the workers and pools that could take it. A pool that could serve a
//! task keeps it from being flagged `unmatched`.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::repo;
use http_body_util::BodyExt;
use magent_server::{App, Config, FakeClock, SESSION_COOKIE, StartError, router};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

const CLASSIFY: &str = "classify-task";

const CLASSIFIERS: &str = "\
pool: classifiers
provider: process
start:
  command: [release-notes-agent, --role, classifier]
worker:
  kind: agent
  owner: gautier
  capabilities: [classify-task]
  labels: { net: internal }
scale:
  max: 3
  tasks_per_worker: 2
";

const GPU: &str = "\
pool: gpu
provider: process
worker:
  kind: agent
  owner: gautier
  capabilities: [classify-task]
  labels: { net: internal, gpu: \"true\" }
resources: { gpu: 1 }
scale:
  max: 1
  idle_seconds: 1800
";

struct Board {
    router: Router,
    app: App,
    clock: Arc<FakeClock>,
    admin: String,
    /// gautier, an admin person, at the CLI.
    gautier: String,
    /// dana, a person who is not an admin.
    dana: String,
    /// An agent gautier owns: an admin's agent is still not a person.
    agent: String,
    connector: String,
    dir: TempDir,
}

fn write_pools(dir: &Path, files: &[(&str, &str)]) -> PathBuf {
    let pools = dir.join("pools");
    std::fs::create_dir_all(&pools).unwrap();
    for (name, text) in files {
        std::fs::write(pools.join(format!("{name}.yaml")), text).unwrap();
    }
    pools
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

async fn open(dir: &Path, clock: Arc<FakeClock>) -> Result<App, StartError> {
    App::open(&config(dir), clock).await
}

async fn board() -> Board {
    let dir = tempfile::tempdir().unwrap();
    write_pools(dir.path(), &[("classifiers", CLASSIFIERS), ("gpu", GPU)]);
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let app = open(dir.path(), clock.clone()).await.unwrap();
    let admin = app.bootstrap_admin().await.unwrap().unwrap();
    let mut board = Board {
        router: router(app.clone()),
        app,
        clock,
        admin,
        gautier: String::new(),
        dana: String::new(),
        agent: String::new(),
        connector: String::new(),
        dir,
    };
    board.gautier = board
        .register("gautier", "human", "gautier", &[], json!({}))
        .await;
    board.dana = board
        .register("dana", "human", "dana", &[], json!({}))
        .await;
    board.agent = board
        .register("helper", "agent", "gautier", &[CLASSIFY], json!({}))
        .await;
    board.connector = board
        .register("github", "connector", "gautier", &[], json!({}))
        .await;
    board
}

/// Who a request speaks for.
enum As<'a> {
    Token(&'a str),
    Session { cookie: &'a str, csrf: &'a str },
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
                request = request
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
                    .header("X-CSRF-Token", csrf);
            }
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
        self.call(Method::GET, uri, As::Token(token), None).await
    }

    async fn post(&self, uri: &str, token: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, uri, As::Token(token), Some(body))
            .await
    }

    async fn change(&self, token: &str, pool: &str, body: Value) -> (StatusCode, Value) {
        let uri = format!("/pools/{pool}");
        self.call(Method::PATCH, &uri, As::Token(token), Some(body))
            .await
    }

    async fn register(
        &self,
        id: &str,
        kind: &str,
        owner: &str,
        can: &[&str],
        labels: Value,
    ) -> String {
        let record = json!({
            "id": id, "kind": kind, "owner": owner, "capabilities": can,
            "version": "0.1.0", "labels": labels,
        });
        let (status, body) = self.post("/workers", &self.admin, record).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["token"].as_str().unwrap().to_owned()
    }

    async fn pool_events(&self, pool: &str) -> Vec<Value> {
        let (status, body) = self.get(&format!("/pools/{pool}"), &self.admin).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["events"].as_array().unwrap().clone()
    }

    /// A person creates a classify-task with these requirements.
    async fn classify(&self, requires: &[&str]) -> Value {
        let task = json!({
            "task_type": CLASSIFY,
            "title": "Which type is this step?",
            "inputs": {"title": "Draft notes", "candidates": [{"type": "chore"}]},
            "source": {"system": "cli"},
            "requires": requires,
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

#[tokio::test]
async fn the_pool_files_seed_a_new_board_once_and_the_log_wins() {
    let board = board().await;
    let (status, pools) = board.get("/pools", &board.dana).await;
    assert_eq!(status, StatusCode::OK, "{pools}");
    let names: Vec<&str> = pools
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["classifiers", "gpu"]);
    // Every default is filled in, as the log holds it.
    let classifiers = &pools[0]["pool"];
    assert_eq!(classifiers["scale"]["min"], 0);
    assert_eq!(classifiers["scale"]["idle_seconds"], 300);
    assert_eq!(classifiers["scale"]["cooldown_seconds"], 30);
    assert_eq!(pools[0]["revision"], 1);

    let events = board.pool_events("gpu").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["kind"]["type"], "pool_created");
    assert_eq!(events[0]["actor"]["kind"], "system");
    assert!(
        events[0]["kind"]["source"]
            .as_str()
            .unwrap()
            .ends_with("gpu.yaml")
    );

    // A changed file changes nothing on the next start, and says so; a new
    // file joins.
    let dir = board.dir.path().to_owned();
    let changed = CLASSIFIERS.replace("max: 3", "max: 9");
    let extra = CLASSIFIERS.replace("pool: classifiers", "pool: spare");
    write_pools(&dir, &[("classifiers", &changed), ("spare", &extra)]);
    let again = open(&dir, board.clock.clone()).await.unwrap();
    let notes = again.startup_notes().join("\n");
    assert!(
        notes.contains("differs from the board's pool classifiers"),
        "{notes}"
    );
    assert!(notes.contains("seeded 1 pool(s)"), "{notes}");
    let record = again.store().pool("classifiers").await.unwrap().unwrap();
    assert_eq!(record.pool["scale"]["max"], 3);
    assert_eq!(record.revision, 1);
    assert!(again.store().pool("spare").await.unwrap().is_some());
    board.assert_projection_exact().await;
}

#[tokio::test]
async fn a_pool_file_that_does_not_load_stops_the_board() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    for (text, says) in [
        (
            CLASSIFIERS.replace("kind: agent", "kind: human"),
            "only starts agent workers",
        ),
        (
            CLASSIFIERS.replace("[classify-task]", "[no-such-type]"),
            "unknown task type no-such-type",
        ),
        (
            CLASSIFIERS.replace("pool: classifiers", "pool: other"),
            "does not match the file name",
        ),
        (
            CLASSIFIERS.replace("max: 3", "min: 4\n  max: 3"),
            "scale.min",
        ),
    ] {
        write_pools(dir.path(), &[("classifiers", &text)]);
        let err = open(dir.path(), clock.clone()).await.unwrap_err();
        assert!(matches!(err, StartError::Pools(_)), "{err}");
        assert!(err.to_string().contains(says), "{err}");
    }
}

#[tokio::test]
async fn only_admin_people_change_pools() {
    let board = board().await;
    let change = json!({ "changes": { "scale": { "max": 5 } }, "reason": "more drafts" });

    for (token, rule) in [
        (&board.agent, "policy.admin_only"),
        (&board.dana, "policy.admin_only"),
        (&board.connector, "policy.scope"),
    ] {
        let (status, body) = board.change(token, "classifiers", change.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"]["rule"], rule, "{body}");
    }
    // Each refusal is on the pool's stream; the pool is as it was.
    let events = board.pool_events("classifiers").await;
    assert_eq!(events.len(), 4);
    assert!(
        events[1..]
            .iter()
            .all(|e| e["kind"]["type"] == "command_rejected")
    );
    let record = board
        .app
        .store()
        .pool("classifiers")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.revision, 1);

    // An admin person: one pool_changed with who, why and the channel.
    let (status, body) = board.change(&board.gautier, "classifiers", change).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pool"]["pool"]["scale"]["max"], 5);
    assert_eq!(body["pool"]["revision"], 2);
    let event = &body["events"][0];
    assert_eq!(event["kind"]["type"], "pool_changed");
    assert_eq!(event["kind"]["reason"], "more drafts");
    assert_eq!(event["kind"]["channel"], "cli");
    assert_eq!(event["actor"]["id"], "gautier");
    // The whole pool after the change, not a difference.
    assert_eq!(event["kind"]["pool"]["worker"]["labels"]["net"], "internal");
    board.assert_projection_exact().await;
}

#[tokio::test]
async fn a_change_is_checked_like_a_file_and_against_the_revision() {
    let board = board().await;
    let refused = [
        (
            json!({ "worker": { "kind": "human" } }),
            "only starts agent workers",
        ),
        (json!({ "pool": "renamed" }), "cannot change"),
        (json!({ "scale": { "min": 4 } }), "scale.min"),
        (
            json!({ "worker": { "capabilities": ["no-such-type"] } }),
            "unknown task type",
        ),
        (
            json!({ "worker": { "labels": { "gpu": true } } }),
            "expected a string",
        ),
        (
            json!({ "scale": { "max": 3 } }),
            "leaves classifiers as it is",
        ),
        (json!("max=4"), "changes:"),
    ];
    for (changes, says) in refused {
        let body = json!({ "changes": changes, "reason": "try" });
        let (status, answer) = board.change(&board.admin, "classifiers", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{changes}: {answer}");
        assert_eq!(answer["error"]["rule"], "pool.invalid", "{answer}");
        assert!(
            answer["error"]["reason"].as_str().unwrap().contains(says),
            "{changes}: {answer}"
        );
    }
    let blank = json!({ "changes": { "scale": { "max": 4 } }, "reason": "  " });
    let (status, answer) = board.change(&board.admin, "classifiers", blank).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");

    let (status, answer) = board
        .change(
            &board.admin,
            "nowhere",
            json!({ "changes": { "scale": { "max": 4 } }, "reason": "x" }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(answer["error"]["rule"], "pool.unknown");

    // A change based on a stale read is refused.
    let first =
        json!({ "changes": { "scale": { "max": 4 } }, "reason": "a", "expected_revision": 1 });
    let (status, answer) = board.change(&board.admin, "classifiers", first).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let stale =
        json!({ "changes": { "scale": { "max": 2 } }, "reason": "b", "expected_revision": 1 });
    let (status, answer) = board.change(&board.admin, "classifiers", stale).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");

    // A label removed with null: a merge patch.
    let drop =
        json!({ "changes": { "worker": { "labels": { "gpu": null } } }, "reason": "no gpu" });
    let (status, answer) = board.change(&board.admin, "gpu", drop).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer["pool"]["pool"]["worker"]["labels"],
        json!({ "net": "internal" })
    );
    board.assert_projection_exact().await;
}

#[tokio::test]
async fn a_signed_in_admin_changes_a_pool_from_the_ui() {
    let board = board().await;
    let request = Request::post("/session")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "token": board.gautier }).to_string()))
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
    let body = json!({ "changes": { "scale": { "min": 1 } }, "reason": "keep one warm", "channel": "mcp" });
    let (status, answer) = board
        .call(
            Method::PATCH,
            "/pools/classifiers",
            As::Session {
                cookie: &cookie,
                csrf,
            },
            Some(body),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["events"][0]["kind"]["channel"], "ui");
    assert_eq!(answer["events"][0]["actor"]["id"], "gautier");
}

#[tokio::test]
async fn demand_groups_the_queue_and_names_who_can_take_it() {
    let board = board().await;
    let internal = board
        .register(
            "w-internal",
            "agent",
            "gautier",
            &[CLASSIFY],
            json!({ "net": "internal" }),
        )
        .await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(board.classify(&["net=internal"]).await["id"].clone());
    }
    board.clock.advance(Duration::seconds(30));
    let gpu = board.classify(&["gpu=true"]).await;
    let mars = board.classify(&["region=mars"]).await;
    board.clock.advance(Duration::seconds(30));
    // The internal worker claims one: it counts as claimed.
    let (status, body) = board
        .post("/tasks/claim", &internal, json!({ "task_type": CLASSIFY }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, demand) = board.get("/demand", &board.dana).await;
    assert_eq!(status, StatusCode::OK, "{demand}");
    let groups = demand["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 3, "{demand}");

    // The oldest wait first.
    let internal_group = &groups[0];
    assert_eq!(internal_group["requires"], json!(["net=internal"]));
    assert_eq!(internal_group["queued"], 2);
    assert_eq!(internal_group["claimed"], 1);
    assert_eq!(internal_group["oldest_wait_seconds"], 60);
    assert_eq!(internal_group["workers"], json!(["w-internal"]));
    // Both pools could take it; the one with fewer labels first.
    assert_eq!(internal_group["pools"], json!(["classifiers", "gpu"]));
    assert!(internal_group.get("unmatched").is_none());

    let by_requires = |r: &str| {
        groups
            .iter()
            .find(|g| g["requires"] == json!([r]))
            .unwrap()
            .clone()
    };
    let gpu_group = by_requires("gpu=true");
    assert_eq!(gpu_group["workers"], json!([]));
    assert_eq!(gpu_group["pools"], json!(["gpu"]));
    assert_eq!(gpu_group["oldest_wait_seconds"], 30);
    let mars_group = by_requires("region=mars");
    assert_eq!(mars_group["unmatched"], true);

    // Two queued for classifiers at two per worker: one wanted. One for gpu.
    assert_eq!(
        demand["pools"],
        json!([
            { "pool": "classifiers", "provider": "process", "min": 0, "max": 3,
              "tasks_per_worker": 2, "queued": 2, "wanted": 1, "running": 0,
              "asked": 1, "size": 1, "limits": { "max": 3 } },
            { "pool": "gpu", "provider": "process", "min": 0, "max": 1,
              "tasks_per_worker": 1, "queued": 1, "wanted": 1, "running": 0,
              "asked": 1, "size": 1, "limits": { "max": 1 } },
        ])
    );

    // The task view agrees: a task a pool could serve is not unmatched.
    let (_, task) = board
        .get(
            &format!("/tasks/{}", gpu["id"].as_str().unwrap()),
            &board.dana,
        )
        .await;
    assert!(task.get("unmatched").is_none(), "{task}");
    let (_, task) = board
        .get(
            &format!("/tasks/{}", mars["id"].as_str().unwrap()),
            &board.dana,
        )
        .await;
    assert_eq!(task["unmatched"], true, "{task}");

    // A pool held at max 0 serves nothing: the gpu task is unmatched.
    let (status, answer) = board
        .change(
            &board.admin,
            "gpu",
            json!({ "changes": { "scale": { "max": 0 } }, "reason": "card is out" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (_, task) = board
        .get(
            &format!("/tasks/{}", gpu["id"].as_str().unwrap()),
            &board.dana,
        )
        .await;
    assert_eq!(task["unmatched"], true, "{task}");

    // Demand needs a token like every read.
    let request = Request::get("/demand").body(Body::empty()).unwrap();
    let response = board.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
