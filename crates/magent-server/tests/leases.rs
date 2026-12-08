//! T5.1 and T5.2: one holder per task under concurrent claims, and lease
//! expiry through the sweeper, with a fake clock.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use magent_core::{
    Actor, ClaimTarget, Command, Event, EventKind, LeaseId, NewTask, Source, Task, TaskId,
    TaskState, Worker, WorkerId, WorkerStatus,
};
use magent_server::{App, Config, FakeClock, Outcome, Refusal, Sweep, spawn_sweeper};
use serde_json::json;
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};

const TYPE: &str = "release-notes.draft";
const AGENT: &str = "release-notes-agent";
/// `lease_seconds` in policies/release-notes.draft.yaml.
const LEASE: Duration = Duration::seconds(300);

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

fn start() -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap()
}

struct Harness {
    app: App,
    clock: Arc<FakeClock>,
    _dir: TempDir,
}

/// The repo's policies and dev workers, on a fresh database file.
async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    open(dir, repo("policies")).await
}

async fn open(dir: TempDir, policies: PathBuf) -> Harness {
    let clock = Arc::new(FakeClock::new(start()));
    let config = Config {
        database: dir.path().join("board.sqlite"),
        policies,
        workers: Some(repo("fixtures/workers.dev.yaml")),
    };
    let app = App::open(&config, clock.clone()).await.expect("app starts");
    Harness {
        app,
        clock,
        _dir: dir,
    }
}

fn human() -> Actor {
    Actor::Human {
        id: "gautier".to_owned(),
    }
}

fn agent(worker: &str) -> Actor {
    Actor::Agent {
        worker: WorkerId::from(worker),
        version: "0.1.0".to_owned(),
    }
}

fn claim(id: TaskId) -> Command {
    Command::Claim {
        target: ClaimTarget::Task { id },
    }
}

#[track_caller]
fn accepted(outcome: Outcome) -> (Vec<Event>, Option<Task>) {
    match outcome {
        Outcome::Accepted { events, task } => (events, task),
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
        let new = NewTask {
            task_type: TYPE.to_owned(),
            title: "Release notes for v1.3".to_owned(),
            inputs: json!({"range": "v1.2..v1.3"}),
            deps: vec![],
            parent: None,
            priority: 0,
            source: Source::system("cli"),
            idempotency_key: None,
        };
        let (_, task) = accepted(
            self.app
                .handle(human(), Command::Create(new))
                .await
                .unwrap(),
        );
        task.unwrap()
    }

    async fn claim(&self, id: TaskId) -> LeaseId {
        let (events, _) = accepted(self.app.handle(agent(AGENT), claim(id)).await.unwrap());
        match events[0].kind {
            EventKind::TaskClaimed { lease, .. } => lease,
            ref other => panic!("{other:?}"),
        }
    }

    async fn task(&self, id: TaskId) -> Task {
        self.app.store().task(id).await.unwrap().unwrap()
    }

    async fn assert_projection_exact(&self) {
        let diff = self.app.store().check_projection().await.unwrap();
        assert!(diff.is_empty(), "projection differs from the log: {diff:?}");
    }
}

/// D2: two workers can't hold one claim. Twenty registered workers claim the
/// same task at once on a real SQLite file: exactly one `task_claimed`, and
/// the other nineteen are refused because the task is already claimed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_one_worker_holds_a_claim() {
    const CLAIMERS: usize = 20;

    // The repo policy lets only release-notes-agent claim; this copy lets
    // any worker with the capability.
    let dir = tempfile::tempdir().unwrap();
    let policies = dir.path().join("policies");
    std::fs::create_dir(&policies).unwrap();
    let policy = std::fs::read_to_string(repo("policies/release-notes.draft.yaml")).unwrap();
    let open_policy: String = policy
        .lines()
        .filter(|line| !line.trim_start().starts_with("workers:"))
        .map(|line| format!("{line}\n"))
        .collect();
    assert!(!open_policy.contains("workers:"), "claim.workers removed");
    std::fs::write(policies.join("release-notes.draft.yaml"), open_policy).unwrap();
    let h = open(dir, policies).await;

    let workers: Vec<Worker> = (0..CLAIMERS)
        .map(|n| Worker {
            id: WorkerId(format!("agent-{n:02}")),
            kind: "agent".to_owned(),
            owner: "gautier".to_owned(),
            capabilities: vec![TYPE.to_owned()],
            version: "0.1.0".to_owned(),
            status: WorkerStatus::Active,
        })
        .collect();
    h.app.store().upsert_workers(&workers).await.unwrap();
    let task = h.create().await;

    let barrier = Arc::new(tokio::sync::Barrier::new(CLAIMERS));
    let claims: Vec<_> = workers
        .iter()
        .map(|worker| {
            let app = h.app.clone();
            let barrier = barrier.clone();
            let actor = agent(worker.id.as_str());
            tokio::spawn(async move {
                barrier.wait().await;
                app.handle(actor, claim(task.id)).await
            })
        })
        .collect();

    let mut winners = Vec::new();
    let mut refusals = Vec::new();
    for (worker, claim) in workers.iter().zip(claims) {
        match claim.await.unwrap().expect("no claim fails outright") {
            Outcome::Accepted { .. } => winners.push(worker.id.clone()),
            Outcome::Refused { refusal, .. } => refusals.push(refusal.rule().to_owned()),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(winners.len(), 1, "exactly one claim lands: {winners:?}");
    assert_eq!(refusals, vec!["invalid_state"; CLAIMERS - 1]);

    let events = h.app.store().task_events(task.id).await.unwrap();
    let count = |name: &str| events.iter().filter(|e| e.kind.name() == name).count();
    assert_eq!(count("task_claimed"), 1);
    assert_eq!(count("command_rejected"), CLAIMERS - 1);
    assert_eq!(events.len(), 1 + 1 + (CLAIMERS - 1));

    let held = h.task(task.id).await;
    assert_eq!(held.state, TaskState::Claimed);
    assert_eq!(held.version, 2);
    assert_eq!(held.holder.as_ref(), Some(&winners[0]));
    let lease = h.app.store().task_lease(task.id).await.unwrap().unwrap();
    assert_eq!(lease.worker, winners[0]);
    h.assert_projection_exact().await;
}

/// D2: a claim expires without a heartbeat. With a fake clock, a lease is
/// still live at its expiry instant and expires one second later: the sweep
/// writes `lease_expired` as the system, drops the lease, and the task goes
/// back to the queue, where another claim can take it.
#[tokio::test]
async fn expired_lease_returns_task_to_queue() {
    let h = harness().await;
    let task = h.create().await;
    let lease = h.claim(task.id).await;

    h.clock.advance(LEASE);
    assert_eq!(h.app.sweep().await.unwrap(), Sweep::default());
    assert_eq!(h.task(task.id).await.state, TaskState::Claimed);

    h.clock.advance(Duration::seconds(1));
    let sweep = h.app.sweep().await.unwrap();
    assert_eq!(sweep.expired, vec![(lease, task.id)]);
    assert!(sweep.refused.is_empty());

    let queued = h.task(task.id).await;
    assert_eq!(queued.state, TaskState::Queued);
    assert_eq!(queued.holder, None);
    assert_eq!(queued.version, 3);
    assert!(h.app.store().task_lease(task.id).await.unwrap().is_none());

    let events = h.app.store().task_events(task.id).await.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.actor, Actor::System);
    assert_eq!(
        last.kind,
        EventKind::LeaseExpired {
            lease,
            last_heartbeat: None,
        }
    );

    // The old holder's lease is gone: its heartbeat is refused.
    let (refusal, _) = refused(
        h.app
            .handle(agent(AGENT), Command::Heartbeat { lease })
            .await
            .unwrap(),
    );
    assert_eq!(refusal.rule(), "lease_mismatch");

    // A second sweep has nothing left to do, and the task can be claimed again.
    assert_eq!(h.app.sweep().await.unwrap(), Sweep::default());
    let again = h.claim(task.id).await;
    assert_ne!(again, lease);
    h.assert_projection_exact().await;
}

/// Heartbeats keep a lease out of the sweep; once they stop, the lease
/// expires one `lease_seconds` after the last one, which the event records.
#[tokio::test]
async fn heartbeats_keep_a_lease_alive() {
    let h = harness().await;
    let task = h.create().await;
    let lease = h.claim(task.id).await;

    for _ in 0..3 {
        h.clock.advance(Duration::seconds(200));
        accepted(
            h.app
                .handle(agent(AGENT), Command::Heartbeat { lease })
                .await
                .unwrap(),
        );
        assert_eq!(h.app.sweep().await.unwrap(), Sweep::default());
    }
    let last_heartbeat = start() + Duration::seconds(600);
    assert_eq!(h.task(task.id).await.state, TaskState::InProgress);

    h.clock.advance(LEASE + Duration::seconds(1));
    let sweep = h.app.sweep().await.unwrap();
    assert_eq!(sweep.expired, vec![(lease, task.id)]);
    let events = h.app.store().task_events(task.id).await.unwrap();
    assert_eq!(
        events.last().unwrap().kind,
        EventKind::LeaseExpired {
            lease,
            last_heartbeat: Some(last_heartbeat),
        }
    );
    assert_eq!(h.task(task.id).await.state, TaskState::Queued);
    h.assert_projection_exact().await;
}

/// One sweep expires every lease that ran out, and leaves live ones alone.
#[tokio::test]
async fn a_sweep_expires_only_the_leases_that_ran_out() {
    let h = harness().await;
    let first = h.create().await;
    let second = h.create().await;
    let third = h.create().await;
    let a = h.claim(first.id).await;
    let b = h.claim(second.id).await;
    h.clock.advance(Duration::seconds(100));
    let c = h.claim(third.id).await;

    h.clock.advance(LEASE);
    let sweep = h.app.sweep().await.unwrap();
    assert_eq!(sweep.expired.len(), 2);
    let mut expired: Vec<_> = sweep.expired.iter().map(|(l, _)| *l).collect();
    expired.sort();
    let mut want = vec![a, b];
    want.sort();
    assert_eq!(expired, want);
    assert_eq!(h.task(third.id).await.state, TaskState::Claimed);
    assert_eq!(
        h.app
            .store()
            .task_lease(third.id)
            .await
            .unwrap()
            .unwrap()
            .lease,
        c
    );
    h.assert_projection_exact().await;
}

/// Only the system may expire a lease, and only once it has run out. Agents
/// and humans are refused by the policy; the system is refused by the state
/// machine while the lease is live.
#[tokio::test]
async fn only_the_system_expires_leases() {
    let h = harness().await;
    let task = h.create().await;
    let lease = h.claim(task.id).await;
    h.clock.advance(LEASE + Duration::seconds(1));

    for actor in [agent(AGENT), human()] {
        let (refusal, _) = refused(
            h.app
                .handle(actor, Command::ExpireLease { lease })
                .await
                .unwrap(),
        );
        assert_eq!(refusal.rule(), "policy.actor_kind");
    }
    assert_eq!(h.task(task.id).await.state, TaskState::Claimed);

    let other = h.create().await;
    let live = h.claim(other.id).await;
    let (refusal, _) = refused(
        h.app
            .handle(Actor::System, Command::ExpireLease { lease: live })
            .await
            .unwrap(),
    );
    assert_eq!(refusal.rule(), "lease_not_expired");
    h.assert_projection_exact().await;
}

/// The background sweeper finds an expired lease on its own.
#[tokio::test]
async fn the_spawned_sweeper_expires_leases() {
    let h = harness().await;
    let task = h.create().await;
    h.claim(task.id).await;
    h.clock.advance(LEASE + Duration::seconds(1));

    let sweeper = spawn_sweeper(h.app.clone(), std::time::Duration::from_millis(10));
    let waited = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while h.task(task.id).await.state != TaskState::Queued {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    sweeper.abort();
    assert!(waited.is_ok(), "the sweeper returned the task to the queue");
    h.assert_projection_exact().await;
}
