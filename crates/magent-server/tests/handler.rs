//! T3.3: one `handle` path for every command: load, authorise, decide,
//! append. A refusal appends only `command_rejected`.

mod common;

use std::sync::Arc;

use common::{AGENT, TYPE, new_worker, register, register_workers, repo};
use magent_core::WorkerKind;
use magent_core::{
    Actor, ClaimTarget, Command, Event, EventKind, LeaseId, NewTask, Source, Task, TaskId,
    TaskPatch, TaskState, WorkerId,
};
use magent_server::{App, Config, FakeClock, Outcome, Refusal, StartError};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};
use ulid::Ulid;

fn start() -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap()
}

struct Harness {
    app: App,
    clock: Arc<FakeClock>,
    _dir: TempDir,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(start()));
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies: repo("policies"),
        pools: None,
    };
    let app = App::open(&config, clock.clone()).await.expect("app starts");
    register_workers(&app).await;
    Harness {
        app,
        clock,
        _dir: dir,
    }
}

fn human() -> Actor {
    Actor::human("gautier")
}

fn agent(worker: &str) -> Actor {
    Actor::Agent {
        worker: WorkerId::from(worker),
        version: "0.1.0".to_owned(),
    }
}

fn new_task(task_type: &str, inputs: Value) -> NewTask {
    NewTask {
        requires: Default::default(),
        task_type: task_type.to_owned(),
        title: "Release notes for v1.3".to_owned(),
        inputs,
        deps: vec![],
        parent: None,
        priority: 0,
        source: Source::system("cli"),
        idempotency_key: None,
    }
}

fn create_cmd() -> Command {
    Command::Create(new_task(TYPE, json!({"range": "v1.2..v1.3"})))
}

fn claim(id: TaskId) -> Command {
    Command::Claim {
        target: ClaimTarget::Task { id },
    }
}

#[track_caller]
fn accepted(outcome: Outcome) -> (Vec<Event>, Option<Task>) {
    match outcome {
        Outcome::Accepted { events, task, .. } => (events, task),
        other => panic!("expected the command to be accepted, got {other:?}"),
    }
}

#[track_caller]
fn refused(outcome: Outcome) -> (Refusal, Event) {
    match outcome {
        Outcome::Refused { refusal, event } => (refusal, event),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

impl Harness {
    async fn create(&self) -> Task {
        let (_, task) = accepted(self.app.handle(human(), create_cmd()).await.unwrap());
        task.expect("create returns the task")
    }

    async fn claim(&self, id: TaskId) -> LeaseId {
        let (events, _) = accepted(self.app.handle(agent(AGENT), claim(id)).await.unwrap());
        match &events[..] {
            [
                Event {
                    kind: EventKind::TaskClaimed { lease, .. },
                    ..
                },
            ] => *lease,
            other => panic!("{other:?}"),
        }
    }

    async fn events(&self) -> Vec<Event> {
        self.app.store().events().await.unwrap()
    }

    async fn assert_projection_exact(&self) {
        let diff = self.app.store().check_projection().await.unwrap();
        assert!(diff.is_empty(), "projection differs from the log: {diff:?}");
    }
}

/// D3: a refused command writes `command_rejected` and nothing else. Covers
/// refusals by the policy (actor kind, unregistered worker, bad inputs) and
/// by the state machine (stale version, wrong state, not the holder): each
/// adds exactly one event, takes no version, and leaves the task's row and
/// lease as they were.
#[tokio::test]
async fn refused_command_writes_only_command_rejected() {
    let h = harness().await;
    let queued = h.create().await;
    let held = h.create().await;
    let lease = h.claim(held.id).await;
    let held = h.app.store().task(held.id).await.unwrap().unwrap();

    let cases: Vec<(Actor, Command, &Task, &str)> = vec![
        (human(), claim(queued.id), &queued, "policy.actor_kind"),
        (
            agent("ghost-agent"),
            claim(queued.id),
            &queued,
            "policy.unknown_worker",
        ),
        (
            human(),
            Command::Update {
                id: queued.id,
                expected_version: 1,
                patch: TaskPatch {
                    inputs: Some(json!({"range": "main"})),
                    ..TaskPatch::default()
                },
            },
            &queued,
            "policy.input_schema",
        ),
        (
            human(),
            Command::Update {
                id: queued.id,
                expected_version: 7,
                patch: TaskPatch {
                    title: Some("Renamed".to_owned()),
                    ..TaskPatch::default()
                },
            },
            &queued,
            "version_conflict",
        ),
        // A claimed task takes no changes (a cancel ends the claim since
        // change C, so it is no refusal).
        (
            human(),
            Command::Update {
                id: held.id,
                expected_version: held.version,
                patch: TaskPatch {
                    title: Some("Renamed".to_owned()),
                    ..TaskPatch::default()
                },
            },
            &held,
            "invalid_state",
        ),
        (
            agent(AGENT),
            Command::Submit {
                lease: LeaseId(Ulid::from_parts(1, 1)),
                result: json!({"markdown": "x"}),
                transcripts: Vec::new(),
            },
            &held,
            "lease_mismatch",
        ),
        (
            agent(AGENT),
            Command::Submit {
                lease,
                result: json!({"text": "no markdown"}),
                transcripts: Vec::new(),
            },
            &held,
            "policy.output_schema",
        ),
    ];

    for (actor, command, task, rule) in cases {
        let before_events = h.events().await;
        let before_lease = h.app.store().task_lease(task.id).await.unwrap();

        let (refusal, event) = refused(h.app.handle(actor.clone(), command.clone()).await.unwrap());
        assert_eq!(refusal.rule(), rule, "{command:?}");

        let after = h.events().await;
        assert_eq!(
            after.len(),
            before_events.len() + 1,
            "{rule}: one event only"
        );
        assert_eq!(after.last(), Some(&event));
        // The lease-mismatch case names a lease with no row, so no task.
        let named_task = (rule != "lease_mismatch").then_some(task.id);
        assert_eq!(event.task_id, named_task, "{rule}");
        assert_eq!(event.version, None, "{rule}: no version bump");
        assert_eq!(event.actor, actor);
        match &event.kind {
            EventKind::CommandRejected {
                command: recorded,
                rule: recorded_rule,
                ..
            } => {
                assert_eq!(recorded, &command);
                assert_eq!(recorded_rule, rule);
            }
            other => panic!("{rule}: wrote {other:?}"),
        }

        let row = h.app.store().task(task.id).await.unwrap().unwrap();
        assert_eq!(&row, task, "{rule}: projection unchanged");
        let lease_after = h.app.store().task_lease(task.id).await.unwrap();
        assert_eq!(lease_after, before_lease, "{rule}: lease unchanged");
    }
    h.assert_projection_exact().await;
}

#[tokio::test]
async fn a_refused_create_names_no_task_and_makes_none() {
    let h = harness().await;
    let cases = [
        (
            new_task("no-such-type", json!({})),
            "policy.unknown_task_type",
        ),
        (new_task(TYPE, json!({"range": 12})), "policy.input_schema"),
    ];
    for (new, rule) in cases {
        let (refusal, event) = refused(h.app.handle(human(), Command::Create(new)).await.unwrap());
        assert_eq!(refusal.rule(), rule);
        assert_eq!(event.task_id, None);
    }
    // The policy lets humans, pipelines and connectors create; not agents.
    let (refusal, _) = refused(h.app.handle(agent(AGENT), create_cmd()).await.unwrap());
    assert_eq!(refusal.rule(), "policy.actor_kind");

    assert!(h.app.store().tasks().await.unwrap().is_empty());
    assert_eq!(h.events().await.len(), 3);
    h.assert_projection_exact().await;
}

#[tokio::test]
async fn a_command_on_a_missing_task_is_refused() {
    let h = harness().await;
    let missing = TaskId(Ulid::from_parts(5, 5));
    let (refusal, event) = refused(
        h.app
            .handle(
                human(),
                Command::Cancel {
                    id: missing,
                    reason: None,
                    expected_version: None,
                },
            )
            .await
            .unwrap(),
    );
    assert_eq!(refusal.rule(), "task_not_found");
    assert_eq!(event.task_id, Some(missing));
    h.assert_projection_exact().await;
}

/// The whole happy path through the handler: create, claim, heartbeats that
/// move the lease, and a submit that the L2 policy sends to approval.
#[tokio::test]
async fn claim_heartbeat_submit() {
    let h = harness().await;
    let task = h.create().await;
    assert_eq!(task.state, TaskState::Queued);
    assert_eq!(task.created_by, human());

    let lease = h.claim(task.id).await;
    let live = h.app.store().task_lease(task.id).await.unwrap().unwrap();
    assert_eq!(live.worker, WorkerId::from(AGENT));
    assert_eq!(live.expires_at, start() + Duration::seconds(300));

    // The first heartbeat starts the task; both move the expiry.
    h.clock.advance(Duration::seconds(100));
    let (events, task_now) = accepted(
        h.app
            .handle(agent(AGENT), Command::Heartbeat { lease })
            .await
            .unwrap(),
    );
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, EventKind::TaskStarted { lease });
    assert_eq!(task_now.unwrap().state, TaskState::InProgress);
    let live = h.app.store().task_lease(task.id).await.unwrap().unwrap();
    assert_eq!(live.expires_at, start() + Duration::seconds(400));
    assert_eq!(live.last_heartbeat, Some(start() + Duration::seconds(100)));

    h.clock.advance(Duration::seconds(100));
    let (events, _) = accepted(
        h.app
            .handle(agent(AGENT), Command::Heartbeat { lease })
            .await
            .unwrap(),
    );
    assert!(events.is_empty(), "later heartbeats write no event");
    let live = h.app.store().task_lease(task.id).await.unwrap().unwrap();
    assert_eq!(live.expires_at, start() + Duration::seconds(500));

    let (events, task_now) = accepted(
        h.app
            .handle(
                agent(AGENT),
                Command::Submit {
                    lease,
                    result: json!({"markdown": "# v1.3"}),
                    transcripts: Vec::new(),
                },
            )
            .await
            .unwrap(),
    );
    assert_eq!(events.len(), 1);
    let task_now = task_now.unwrap();
    assert_eq!(task_now.state, TaskState::AwaitingApproval);
    assert_eq!(task_now.version, 4);
    assert!(h.app.store().task_lease(task.id).await.unwrap().is_none());
    h.assert_projection_exact().await;
}

#[tokio::test]
async fn claim_next_takes_the_top_priority_or_finds_nothing() {
    let h = harness().await;
    let next = Command::Claim {
        target: ClaimTarget::Next {
            task_type: TYPE.to_owned(),
        },
    };
    let outcome = h.app.handle(agent(AGENT), next.clone()).await.unwrap();
    assert_eq!(outcome, Outcome::NothingToClaim);
    assert!(h.events().await.is_empty(), "an empty queue writes nothing");

    h.create().await;
    let mut urgent = new_task(TYPE, json!({"range": "v1.3..v1.4"}));
    urgent.priority = 5;
    let (_, urgent) = accepted(
        h.app
            .handle(human(), Command::Create(urgent))
            .await
            .unwrap(),
    );
    let urgent = urgent.unwrap();

    // A refused claim of the next task names no task: the actor did not pick
    // the head of the queue, so its history stays clean.
    let (refusal, event) = refused(
        h.app
            .handle(agent("ghost-agent"), next.clone())
            .await
            .unwrap(),
    );
    assert_eq!(refusal.rule(), "policy.unknown_worker");
    assert_eq!(event.task_id, None);
    assert_eq!(h.app.store().task_events(urgent.id).await.unwrap().len(), 1);

    let (_, claimed) = accepted(h.app.handle(agent(AGENT), next).await.unwrap());
    assert_eq!(claimed.unwrap().id, urgent.id);
    h.assert_projection_exact().await;
}

#[tokio::test]
async fn a_task_waits_blocked_while_its_deps_are_not_done() {
    let h = harness().await;
    let dep = h.create().await;
    let missing = TaskId(Ulid::from_parts(5, 5));
    for deps in [vec![dep.id], vec![missing]] {
        let mut new = new_task(TYPE, json!({"range": "v1.3..v1.4"}));
        new.deps = deps;
        let (_, task) = accepted(h.app.handle(human(), Command::Create(new)).await.unwrap());
        assert_eq!(task.unwrap().state, TaskState::Blocked);
    }
}

/// A dep counts as met only once it is done: here an L4 type, whose submit
/// goes straight to done.
#[tokio::test]
async fn a_task_with_done_deps_is_queued() {
    let dir = tempfile::tempdir().unwrap();
    let policies = dir.path().join("policies");
    std::fs::create_dir(&policies).unwrap();
    std::fs::write(
        policies.join("quick.yaml"),
        "type: quick\nautonomy: L4\ncreate: {kinds: [human]}\nclaim: {kinds: [agent]}\n\
         lease_seconds: 60\ninput_schema: {type: object}\n",
    )
    .unwrap();
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies,
        pools: None,
    };
    let app = App::open(&config, Arc::new(FakeClock::new(start())))
        .await
        .unwrap();
    register(
        &app,
        new_worker("quick-agent", WorkerKind::Agent, &["quick"]),
    )
    .await;
    let create = |deps: Vec<TaskId>| {
        let mut new = new_task("quick", json!({}));
        new.deps = deps;
        Command::Create(new)
    };

    let (_, dep) = accepted(app.handle(human(), create(vec![])).await.unwrap());
    let dep = dep.unwrap();
    let (_, waiting) = accepted(app.handle(human(), create(vec![dep.id])).await.unwrap());
    assert_eq!(waiting.unwrap().state, TaskState::Blocked);

    let (events, _) = accepted(
        app.handle(agent("quick-agent"), claim(dep.id))
            .await
            .unwrap(),
    );
    let EventKind::TaskClaimed { lease, .. } = events[0].kind else {
        panic!("{events:?}");
    };
    let submit = Command::Submit {
        lease,
        result: json!({}),
        transcripts: Vec::new(),
    };
    let (_, done) = accepted(app.handle(agent("quick-agent"), submit).await.unwrap());
    assert_eq!(done.unwrap().state, TaskState::Done);

    let (_, ready) = accepted(app.handle(human(), create(vec![dep.id])).await.unwrap());
    assert_eq!(ready.unwrap().state, TaskState::Queued);
}

#[tokio::test]
async fn startup_fails_fast_on_a_broken_policy() {
    let dir = tempfile::tempdir().unwrap();
    let policies = dir.path().join("policies");
    std::fs::create_dir(&policies).unwrap();
    std::fs::write(
        policies.join("broken.yaml"),
        "type: broken\nautonomy: L2\nlease_seconds: 0\n",
    )
    .unwrap();
    let database = dir.path().join("board.sqlite");
    let config = Config {
        database: database.clone(),
        data_dir: database.with_extension("data"),
        admins: Vec::new(),
        policies,
        pools: None,
    };
    let err = App::open(&config, Arc::new(FakeClock::new(start())))
        .await
        .expect_err("a broken policy stops startup");
    assert!(matches!(err, StartError::Policies(_)), "{err:?}");
    let message = err.to_string();
    assert!(message.contains("broken.yaml"), "{message}");
    assert!(!database.exists(), "the database is not touched");
}

/// A new board has no workers: they come in through the registry, as
/// the admin registers them. No fixture is read at startup.
#[tokio::test]
async fn a_new_board_has_no_workers_until_registered() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies: repo("policies"),
        pools: None,
    };
    let app = App::open(&config, Arc::new(FakeClock::new(start())))
        .await
        .unwrap();
    assert!(app.store().workers().await.unwrap().is_empty());
    // An agent with no record is refused.
    let (_, task) = accepted(app.handle(human(), create_cmd()).await.unwrap());
    let claim = claim(task.unwrap().id);
    let (refusal, _) = refused(app.handle(agent(AGENT), claim).await.unwrap());
    assert_eq!(refusal.rule(), "policy.unknown_worker");

    register_workers(&app).await;
    let worker = app
        .store()
        .worker(&WorkerId::from(AGENT))
        .await
        .unwrap()
        .expect("registered");
    assert_eq!(worker.capabilities, [TYPE]);
    assert_eq!(app.store().workers().await.unwrap().len(), 3);
}
