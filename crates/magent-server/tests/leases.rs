//! T5.1 and T5.2: one holder per task under concurrent claims, and lease
//! expiry through the sweeper, with a fake clock.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use common::{AGENT, TYPE, new_worker, register, register_workers, repo};
use magent_core::{
    Actor, ClaimTarget, Command, Event, EventKind, LeaseId, NewTask, NewWorker, Source, Task,
    TaskId, TaskState, WorkerId, WorkerKind,
};
use magent_server::{App, Config, FakeClock, Outcome, Refusal, Sweep, spawn_sweeper};
use serde_json::json;
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};

/// `lease_seconds` in policies/release-notes.draft.yaml.
const LEASE: Duration = Duration::seconds(300);

fn start() -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap()
}

struct Harness {
    app: App,
    clock: Arc<FakeClock>,
    _dir: TempDir,
}

/// The repo's policies and the usual workers, on a fresh database file.
async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    open(dir, repo("policies")).await
}

async fn open(dir: TempDir, policies: PathBuf) -> Harness {
    let clock = Arc::new(FakeClock::new(start()));
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies,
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
        let new = NewTask {
            requires: Default::default(),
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

    let workers: Vec<NewWorker> = (0..CLAIMERS)
        .map(|n| NewWorker {
            labels: Default::default(),
            id: WorkerId(format!("agent-{n:02}")),
            kind: WorkerKind::Agent,
            owner: "gautier".to_owned(),
            capabilities: vec![TYPE.to_owned()],
            version: "0.1.0".to_owned(),
        })
        .collect();
    for worker in &workers {
        register(&h.app, worker.clone()).await;
    }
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

/// A copy of the repo policy whose claim rule is changed by `edit`.
fn policy_dir(edit: impl Fn(&str) -> String) -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let policies = dir.path().join("policies");
    std::fs::create_dir(&policies).unwrap();
    let policy = std::fs::read_to_string(repo("policies/release-notes.draft.yaml")).unwrap();
    let edited = edit(&policy);
    assert_ne!(edited, policy, "the edit applies");
    std::fs::write(policies.join("release-notes.draft.yaml"), edited).unwrap();
    (dir, policies)
}

/// Change A (week 2): a type may let people claim. A person claims through
/// a worker record of kind human, held to the same two-sided check as an
/// agent: listed in claim.workers, and the type in its capabilities. The
/// claim is recorded under the person, with their worker attached.
#[tokio::test]
async fn human_with_worker_record_can_claim() {
    let (dir, policies) = policy_dir(|p| {
        p.replace("kinds: [agent]", "kinds: [agent, human]")
            .replace(
                "workers: [release-notes-agent]",
                "workers: [release-notes-agent, gautier-desk, gautier-phone]",
            )
    });
    let h = open(dir, policies).await;
    register(
        &h.app,
        new_worker("gautier-desk", WorkerKind::Human, &[TYPE]),
    )
    .await;
    register(&h.app, new_worker("gautier-phone", WorkerKind::Human, &[])).await;
    let desk = h
        .app
        .store()
        .worker(&WorkerId::from("gautier-desk"))
        .await
        .unwrap()
        .unwrap();
    let person = desk.actor();
    assert_eq!(
        person,
        Actor::Human {
            id: "gautier".to_owned(),
            worker: Some(WorkerId::from("gautier-desk")),
        }
    );

    let task = h.create().await;
    let (events, held) = accepted(h.app.handle(person.clone(), claim(task.id)).await.unwrap());
    assert_eq!(events[0].actor, person);
    assert!(matches!(
        &events[0].kind,
        EventKind::TaskClaimed { worker, worker_version: Some(v), .. }
            if worker.as_str() == "gautier-desk" && v == "0.1.0"
    ));
    let held = held.unwrap();
    assert_eq!(held.state, TaskState::Claimed);
    assert_eq!(held.holder, Some(WorkerId::from("gautier-desk")));

    // The person works the lease like an agent would.
    let EventKind::TaskClaimed { lease, .. } = events[0].kind else {
        unreachable!()
    };
    accepted(
        h.app
            .handle(person.clone(), Command::Heartbeat { lease })
            .await
            .unwrap(),
    );
    accepted(
        h.app
            .handle(person, Command::Release { lease })
            .await
            .unwrap(),
    );
    h.assert_projection_exact().await;
}

/// Change A keeps the worker record's side of the check: a person whose
/// record lacks the capability is refused, and so is a person with no
/// record at all.
#[tokio::test]
async fn a_human_without_the_capability_cannot_claim() {
    let (dir, policies) = policy_dir(|p| {
        p.replace("kinds: [agent]", "kinds: [agent, human]")
            .replace(
                "workers: [release-notes-agent]",
                "workers: [release-notes-agent, gautier-phone]",
            )
    });
    let h = open(dir, policies).await;
    register(&h.app, new_worker("gautier-phone", WorkerKind::Human, &[])).await;
    let phone = h
        .app
        .store()
        .worker(&WorkerId::from("gautier-phone"))
        .await
        .unwrap()
        .unwrap();
    let task = h.create().await;

    let (refusal, event) = refused(h.app.handle(phone.actor(), claim(task.id)).await.unwrap());
    assert_eq!(refusal.rule(), "policy.worker_capabilities");
    assert_eq!(event.task_id, Some(task.id));
    let (refusal, _) = refused(h.app.handle(human(), claim(task.id)).await.unwrap());
    assert_eq!(refusal.rule(), "policy.unknown_worker");
    assert_eq!(h.task(task.id).await.state, TaskState::Queued);
}

/// The repo policy still lets only its agent claim: a person is refused on
/// the claim kinds before any worker check.
#[tokio::test]
async fn the_repo_policy_keeps_claims_to_its_agent() {
    let h = harness().await;
    let task = h.create().await;
    let person = Actor::Human {
        id: "gautier".to_owned(),
        worker: Some(WorkerId::from("gautier")),
    };
    let (refusal, _) = refused(h.app.handle(person, claim(task.id)).await.unwrap());
    assert_eq!(refusal.rule(), "policy.actor_kind");
}

/// Change C (week 2): the creator cancels a task an agent holds. One
/// `task_cancelled` names the lease, the lease row goes in the same append,
/// and the agent's next heartbeat, release or submit on that lease is
/// refused as gone (410), filed under the cancelled task. The sweeper has
/// nothing left to expire.
#[tokio::test]
async fn cancelling_claimed_task_ends_lease() {
    let h = harness().await;
    let task = h.create().await;
    let lease = h.claim(task.id).await;
    // A first heartbeat: in progress, as a working agent would be.
    accepted(
        h.app
            .handle(agent(AGENT), Command::Heartbeat { lease })
            .await
            .unwrap(),
    );
    assert_eq!(h.task(task.id).await.state, TaskState::InProgress);

    let cancel = Command::Cancel {
        id: task.id,
        reason: Some("superseded by v1.4".to_owned()),
        expected_version: None,
    };
    let (events, cancelled) = accepted(h.app.handle(human(), cancel).await.unwrap());
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].kind,
        EventKind::TaskCancelled {
            reason: Some("superseded by v1.4".to_owned()),
            lease: Some(lease),
        }
    );
    let cancelled = cancelled.unwrap();
    assert_eq!(cancelled.state, TaskState::Cancelled);
    assert_eq!(cancelled.holder, None);
    assert_eq!(h.app.store().lease(lease).await.unwrap(), None);
    assert_eq!(h.app.store().task_lease(task.id).await.unwrap(), None);

    for command in [
        Command::Heartbeat { lease },
        Command::Release { lease },
        Command::Submit {
            lease,
            result: json!({"markdown": "# v1.3"}),
            transcripts: Vec::new(),
        },
    ] {
        let (refusal, event) = refused(h.app.handle(agent(AGENT), command.clone()).await.unwrap());
        assert_eq!(refusal.rule(), "lease_cancelled", "{command:?}");
        assert_eq!(
            magent_server::refusal_status(&refusal),
            axum::http::StatusCode::GONE
        );
        match &event.kind {
            EventKind::CommandRejected { reason, .. } => {
                assert!(reason.contains("cancelled"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(event.task_id, Some(task.id), "filed under the task");
        assert_eq!(event.version, None);
    }
    assert_eq!(h.task(task.id).await, cancelled, "refusals change nothing");

    // Nothing for the sweeper: the lease went with the task.
    h.clock.advance(LEASE + Duration::seconds(1));
    let swept = h.app.sweep().await.unwrap();
    assert_eq!(swept, Sweep::default());
    h.assert_projection_exact().await;
}

/// Change C keeps change B: only the creator or an admin cancels a claimed
/// task. The holder itself cannot cancel its way out; it releases.
#[tokio::test]
async fn only_the_creator_or_an_admin_cancels_a_claimed_task() {
    let h = harness().await;
    let task = h.create().await;
    let lease = h.claim(task.id).await;
    let cancel = Command::Cancel {
        id: task.id,
        reason: None,
        expected_version: None,
    };
    let (refusal, _) = refused(h.app.handle(agent(AGENT), cancel.clone()).await.unwrap());
    assert_eq!(refusal.rule(), "policy.not_creator");
    assert!(h.app.store().lease(lease).await.unwrap().is_some());

    let (events, _) = accepted(
        h.app
            .handle_as(magent_server::Principal::admin(), cancel)
            .await
            .unwrap(),
    );
    assert!(matches!(
        events[0].kind,
        EventKind::TaskCancelled { lease: Some(l), .. } if l == lease
    ));
    h.assert_projection_exact().await;
}
