//! T6.1: `board metrics` over a fixed event log.
//!
//! The log is written through the core's `decide` and the store, as the
//! board writes it: three task types at their rungs (L4 summaries, an L2
//! draft rejected once then approved, L3 translations with one sampled for
//! review) and an L0 sign-off by a person with no worker version. The test
//! runs the real binary on it, as JSON and as a table, then rebuilds the
//! projection with `board replay --rebuild` and checks the numbers did not
//! move.

use std::path::Path;
use std::process::Command as Process;

use magent_core::{
    Actor, Autonomy, ClaimTarget, Command, Ctx, LeaseId, NewTask, Source, TaskId, TypePolicy,
    WorkerId, decide,
};
use magent_store::{NewEvent, Store};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime, macros::datetime};
use ulid::Ulid;

const BOARD: &str = env!("CARGO_BIN_EXE_board");
const T0: OffsetDateTime = datetime!(2026-12-09 09:00 UTC);

struct Log {
    store: Store,
    now: OffsetDateTime,
    next: u128,
}

impl Log {
    fn mint(&mut self) -> Ulid {
        self.next += 1;
        Ulid::from_parts(1_796_806_800_000, self.next)
    }

    /// Decide `cmd` on `task` and append what it decided; panics on a refusal.
    async fn run(
        &mut self,
        cmd: Command,
        task: Option<TaskId>,
        actor: Actor,
        autonomy: Autonomy,
        version: Option<&str>,
        review: bool,
    ) -> TaskId {
        self.now += Duration::seconds(10);
        let id = task.unwrap_or_else(|| TaskId(self.mint()));
        let current = match task {
            Some(id) => self.store.task(id).await.unwrap(),
            None => None,
        };
        let policy = TypePolicy {
            requires: magent_core::Selector::EMPTY,
            max_concurrent: None,
            lease_seconds: 300,
            autonomy,
        };
        let mut ctx = Ctx::new(actor.clone(), self.now, LeaseId(self.mint()), policy);
        ctx.lease = match task {
            Some(id) => self.store.task_lease(id).await.unwrap(),
            None => None,
        };
        ctx.worker_version = version.map(str::to_owned);
        ctx.review = review;
        let kinds = decide(&cmd, current.as_ref(), &ctx).expect("the command is allowed");
        let events = kinds
            .into_iter()
            .map(|kind| NewEvent {
                id: self.mint(),
                at: self.now,
                actor: actor.clone(),
                kind,
            })
            .collect();
        self.store
            .append(Some(id), current.as_ref(), events)
            .await
            .unwrap();
        id
    }

    async fn create(&mut self, task_type: &str, autonomy: Autonomy) -> TaskId {
        let new = NewTask {
            requires: Default::default(),
            task_type: task_type.into(),
            title: format!("a {task_type}"),
            inputs: json!({}),
            deps: vec![],
            parent: None,
            priority: 0,
            source: Source::system("cli"),
            idempotency_key: None,
        };
        let actor = Actor::human("gautier");
        self.run(Command::Create(new), None, actor, autonomy, None, false)
            .await
    }

    /// Claim `task` and submit a result as `actor` at `version`.
    async fn work(
        &mut self,
        task: TaskId,
        actor: &Actor,
        autonomy: Autonomy,
        version: Option<&str>,
        review: bool,
    ) {
        let claim = Command::Claim {
            target: ClaimTarget::Task { id: task },
        };
        self.run(claim, Some(task), actor.clone(), autonomy, version, false)
            .await;
        let lease = self.store.task_lease(task).await.unwrap().unwrap().lease;
        let submit = Command::Submit {
            lease,
            result: json!({ "ok": true }),
            transcripts: vec![],
        };
        self.run(submit, Some(task), actor.clone(), autonomy, version, review)
            .await;
    }

    async fn review(&mut self, task: TaskId, autonomy: Autonomy, approve: bool) {
        let cmd = if approve {
            Command::Approve { id: task }
        } else {
            Command::Reject {
                id: task,
                feedback: "say which PR".into(),
            }
        };
        self.run(
            cmd,
            Some(task),
            Actor::human("admin"),
            autonomy,
            None,
            false,
        )
        .await;
    }
}

fn agent(worker: &str, version: &str) -> Actor {
    Actor::Agent {
        worker: WorkerId::from(worker),
        version: version.into(),
    }
}

async fn fixed_log(db: &Path) {
    let store = Store::open(db).await.unwrap();
    let mut log = Log {
        store,
        now: T0,
        next: 0,
    };
    use Autonomy::{L0, L2, L3, L4};

    // L4: three summaries apply on submit, two from one version.
    for version in ["s1", "s1", "s2"] {
        let task = log.create("summarise-pr", L4).await;
        let worker = agent("pr-summariser", version);
        log.work(task, &worker, L4, Some(version), false).await;
    }

    // L2: d1's draft is rejected, d1 redoes it and it is approved; d2's
    // draft is approved the first time.
    let draft = log.create("release-notes.draft", L2).await;
    let d1 = agent("release-notes-agent", "d1");
    log.work(draft, &d1, L2, Some("d1"), false).await;
    log.review(draft, L2, false).await;
    log.work(draft, &d1, L2, Some("d1"), false).await;
    log.review(draft, L2, true).await;
    let draft = log.create("release-notes.draft", L2).await;
    let d2 = agent("release-notes-agent", "d2");
    log.work(draft, &d2, L2, Some("d2"), false).await;
    log.review(draft, L2, true).await;

    // L3: the type's first result is sampled and approved; the next applies.
    let translator = agent("release-notes-translator", "t1");
    let sampled = log.create("translate", L3).await;
    log.work(sampled, &translator, L3, Some("t1"), true).await;
    log.review(sampled, L3, true).await;
    let applied = log.create("translate", L3).await;
    log.work(applied, &translator, L3, Some("t1"), false).await;

    // L0: a person signs off; the admin approves. No worker version.
    let sign_off = log.create("sign-off", L0).await;
    let person = Actor::Human {
        id: "gautier".into(),
        worker: Some(WorkerId::from("gautier")),
    };
    log.work(sign_off, &person, L0, None, false).await;
    log.review(sign_off, L0, true).await;

    log.store.close().await;
}

fn board(args: &[&str]) -> String {
    let out = Process::new(BOARD).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "board {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn row(
    task_type: &str,
    version: Option<&str>,
    [submitted, approved, rejected, applied, resubmitted]: [u64; 5],
    approval_rate: Option<f64>,
    rework_rate: Option<f64>,
) -> Value {
    json!({
        "task_type": task_type,
        "worker_version": version,
        "submitted": submitted,
        "approved": approved,
        "rejected": rejected,
        "applied": applied,
        "resubmitted": resubmitted,
        "approval_rate": approval_rate,
        "rework_rate": rework_rate,
    })
}

#[tokio::test]
async fn metrics_per_type_and_version() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("board.sqlite");
    fixed_log(&db).await;
    let db = db.to_str().unwrap();

    let expected = json!({
        "by_type": [
            row("release-notes.draft", None, [3, 2, 1, 0, 1], Some(2.0 / 3.0), Some(1.0 / 3.0)),
            row("sign-off", None, [1, 1, 0, 0, 0], Some(1.0), Some(0.0)),
            row("summarise-pr", None, [3, 0, 0, 3, 0], None, Some(0.0)),
            row("translate", None, [2, 1, 0, 1, 0], Some(1.0), Some(0.0)),
        ],
        "by_version": [
            row("release-notes.draft", Some("d1"), [2, 1, 1, 0, 1], Some(0.5), Some(0.5)),
            row("release-notes.draft", Some("d2"), [1, 1, 0, 0, 0], Some(1.0), Some(0.0)),
            row("sign-off", Some("unknown"), [1, 1, 0, 0, 0], Some(1.0), Some(0.0)),
            row("summarise-pr", Some("s1"), [2, 0, 0, 2, 0], None, Some(0.0)),
            row("summarise-pr", Some("s2"), [1, 0, 0, 1, 0], None, Some(0.0)),
            row("translate", Some("t1"), [2, 1, 0, 1, 0], Some(1.0), Some(0.0)),
        ],
    });
    let json_out = board(&["metrics", "--db", db, "--json"]);
    let got: Value = serde_json::from_str(&json_out).unwrap();
    assert_eq!(got, expected);

    let table = board(&["metrics", "--db", db]);
    let lines: Vec<&str> = table.lines().collect();
    assert!(lines[0].starts_with("TYPE / VERSION"), "{table}");
    let draft = lines
        .iter()
        .find(|l| l.starts_with("release-notes.draft"))
        .unwrap();
    assert_eq!(
        draft.split_whitespace().collect::<Vec<_>>(),
        ["release-notes.draft", "3", "0", "2", "1", "1", "67%", "33%"]
    );
    let d1 = lines
        .iter()
        .find(|l| l.trim_start().starts_with("d1"))
        .unwrap();
    assert_eq!(
        d1.split_whitespace().collect::<Vec<_>>(),
        ["d1", "2", "0", "1", "1", "1", "50%", "50%"]
    );
    let summaries = lines
        .iter()
        .find(|l| l.starts_with("summarise-pr"))
        .unwrap();
    assert_eq!(
        summaries.split_whitespace().collect::<Vec<_>>(),
        ["summarise-pr", "3", "3", "0", "0", "0", "-", "0%"]
    );

    let only: Value = serde_json::from_str(&board(&[
        "metrics",
        "--db",
        db,
        "--json",
        "--type",
        "translate",
    ]))
    .unwrap();
    assert_eq!(only["by_type"].as_array().unwrap().len(), 1);
    assert_eq!(only["by_version"][0]["worker_version"], "t1");
    assert_eq!(
        board(&["metrics", "--db", db, "--type", "transalte"]),
        "no results for type transalte\n"
    );

    // The numbers come from the log alone: a rebuilt projection gives the same.
    board(&["replay", "--db", db, "--rebuild"]);
    board(&["replay", "--db", db, "--check"]);
    assert_eq!(board(&["metrics", "--db", db, "--json"]), json_out);
}

/// Week 6, design decision 13: `GET /metrics/ladder` serves what
/// `board metrics --json` prints, from the same function, so the web UI and
/// the CLI never disagree.
#[tokio::test]
async fn the_ladder_route_serves_what_board_metrics_prints() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use http_body_util::BodyExt;
    use magent_core::{NewWorker, WorkerKind};
    use magent_server::{App, Config, Outcome, Principal, SystemClock, router};
    use tower::ServiceExt;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("board.sqlite");
    fixed_log(&db).await;
    let config = Config {
        database: db.clone(),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../policies"),
        pools: None,
    };
    let app = App::open(&config, std::sync::Arc::new(SystemClock))
        .await
        .unwrap();
    let Outcome::WorkerAccepted {
        token: Some(token), ..
    } = app
        .handle_as(
            Principal::admin(),
            Command::RegisterWorker(NewWorker {
                labels: Default::default(),
                id: WorkerId::from("gautier"),
                kind: WorkerKind::Human,
                owner: "gautier".into(),
                capabilities: vec![],
                version: "0".into(),
            }),
        )
        .await
        .unwrap()
    else {
        panic!("registered");
    };
    let get = |uri: &'static str| {
        let request = Request::get(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let router = router(app.clone());
        async move {
            let response = router.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        }
    };
    let served = get("/metrics/ladder").await;
    let one = get("/metrics/ladder?type=translate").await;
    app.store().close().await;

    let db = db.to_str().unwrap();
    let printed: Value = serde_json::from_str(&board(&["metrics", "--db", db, "--json"])).unwrap();
    assert_eq!(served, printed);
    assert_eq!(served["by_type"].as_array().unwrap().len(), 4);
    let printed_one: Value = serde_json::from_str(&board(&[
        "metrics",
        "--db",
        db,
        "--json",
        "--type",
        "translate",
    ]))
    .unwrap();
    assert_eq!(one, printed_one);
}

#[test]
fn metrics_refuses_a_missing_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("nothing.sqlite");
    let out = Process::new(BOARD)
        .args(["metrics", "--db", db.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no such database"));
    assert!(!db.exists());
}

/// One task's whole life, decided command by command against the task as
/// the previous events left it, then appended in one go.
struct Life {
    id: TaskId,
    task: Option<magent_core::Task>,
    version: u64,
    events: Vec<NewEvent>,
    lease: Option<magent_core::LiveLease>,
}

impl Life {
    fn step(
        &mut self,
        log: &mut Log,
        cmd: Command,
        actor: &Actor,
        autonomy: Autonomy,
        version: Option<&str>,
    ) {
        log.now += Duration::seconds(1);
        let policy = TypePolicy {
            requires: magent_core::Selector::EMPTY,
            max_concurrent: None,
            lease_seconds: 300,
            autonomy,
        };
        let mut ctx = Ctx::new(actor.clone(), log.now, LeaseId(log.mint()), policy);
        ctx.lease = self.lease.clone();
        ctx.worker_version = version.map(str::to_owned);
        let kinds = decide(&cmd, self.task.as_ref(), &ctx).expect("the command is allowed");
        for kind in kinds {
            let bumped = kind.bumps_version().then(|| {
                self.version += 1;
                self.version
            });
            match &kind {
                magent_core::EventKind::TaskClaimed {
                    worker,
                    lease,
                    expires_at,
                    ..
                } => {
                    self.lease = Some(magent_core::LiveLease {
                        lease: *lease,
                        worker: worker.clone(),
                        expires_at: *expires_at,
                        last_heartbeat: None,
                    });
                }
                magent_core::EventKind::ResultSubmitted { .. } => self.lease = None,
                _ => {}
            }
            let event = magent_core::Event {
                seq: 0,
                id: log.mint(),
                task_id: Some(self.id),
                worker_id: None,
                policy: None,
                pool: None,
                version: bumped,
                at: log.now,
                actor: actor.clone(),
                schema: magent_core::EVENT_SCHEMA_VERSION,
                kind,
            };
            self.task = magent_core::apply(self.task.take(), &event).unwrap();
            self.events.push(NewEvent {
                id: event.id,
                at: event.at,
                actor: event.actor,
                kind: event.kind,
            });
        }
    }
}

/// Week 4, T1.4: a log of 100,000 events, generated here, read through the
/// cursor by the real binary. `board metrics` must give the numbers the
/// in-memory fold gives over the same log, and `board replay --check` must
/// fold it clean.
#[tokio::test]
async fn a_100k_event_log_streams() {
    const EVENTS: usize = 100_000;
    const COMMENTS: usize = 40;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("board.sqlite");
    let store = Store::open(&db).await.unwrap();
    let mut log = Log {
        store,
        now: T0,
        next: 0,
    };
    let creator = Actor::human("gautier");
    let reviewer = Actor::human("admin");
    let mut written = 0;
    let mut n = 0u32;
    while written < EVENTS {
        n += 1;
        let id = TaskId(log.mint());
        let mut life = Life {
            id,
            task: None,
            version: 0,
            events: Vec::new(),
            lease: None,
        };
        // Three shapes, so every counter moves: an L4 summary applied on
        // submit, an L2 draft approved first time, and one rejected once
        // and approved on the rework. Versions vary with the task.
        let (task_type, autonomy, rework) = match n % 3 {
            0 => ("summarise-pr", Autonomy::L4, false),
            1 => ("release-notes.draft", Autonomy::L2, false),
            _ => ("release-notes.draft", Autonomy::L2, true),
        };
        let version = format!("v{}", n % 7);
        let worker = agent("worker", &version);
        let new = NewTask {
            requires: Default::default(),
            task_type: task_type.into(),
            title: format!("task {n}"),
            inputs: json!({}),
            deps: vec![],
            parent: None,
            priority: 0,
            source: Source::system("cli"),
            idempotency_key: None,
        };
        life.step(&mut log, Command::Create(new), &creator, autonomy, None);
        let rounds = if rework { 2 } else { 1 };
        for round in 0..rounds {
            let claim = Command::Claim {
                target: ClaimTarget::Task { id },
            };
            life.step(&mut log, claim, &worker, autonomy, Some(&version));
            let lease = life.lease.as_ref().unwrap().lease;
            let submit = Command::Submit {
                lease,
                result: json!({ "ok": true }),
                transcripts: vec![],
            };
            life.step(&mut log, submit, &worker, autonomy, Some(&version));
            if autonomy == Autonomy::L4 {
                break;
            }
            let review = if round + 1 < rounds {
                Command::Reject {
                    id,
                    feedback: "again".into(),
                }
            } else {
                Command::Approve { id }
            };
            life.step(&mut log, review, &reviewer, autonomy, None);
        }
        // Comments fill the log out to its size: each is one more event for
        // both folds to read, without a finished task's unblock scan per
        // event, which would make the fixture's own writes the slow part.
        for c in 0..COMMENTS {
            let comment = Command::Comment {
                id,
                body: format!("note {c}"),
            };
            life.step(&mut log, comment, &creator, autonomy, None);
        }
        written += life.events.len();
        log.store.append(Some(id), None, life.events).await.unwrap();
    }
    let in_memory = magent_core::metrics(&log.store.events().await.unwrap());
    log.store.close().await;
    assert!(written >= EVENTS);

    let db = db.to_str().unwrap();
    let streamed: Value = serde_json::from_str(&board(&["metrics", "--db", db, "--json"])).unwrap();
    assert_eq!(streamed, serde_json::to_value(&in_memory).unwrap());
    assert_eq!(streamed["by_type"].as_array().unwrap().len(), 2);
    let check = board(&["replay", "--db", db, "--check"]);
    assert!(check.starts_with("ok:"), "{check}");
}
