//! Week 3, Day 1: blocked tasks are unblocked when their deps are done
//! (T1.1), and a pipeline run's result creates its children through the
//! gate, in one transaction and within the spawn rule's limits (T1.3).

mod common;

use std::path::Path;
use std::sync::Arc;

use common::{new_worker, register};
use magent_core::{
    Actor, ClaimTarget, Command, Event, EventKind, LeaseId, NewTask, Rejection, Source, Task,
    TaskId, TaskState, WorkerId, WorkerKind, child_key,
};
use magent_server::{App, Config, FakeClock, Outcome, Refusal};
use magent_store::{NewChild, NewEvent, StoreError, run_cancelled};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use ulid::Ulid;

const AGENT: &str = "pipe-agent";

/// Test policies: an L4 run and an L2 run that spawn `step` and `review`
/// tasks, and a `nested` run that tries to go one level too deep.
const POLICIES: &[(&str, &str)] = &[
    (
        "run",
        "type: run\nautonomy: L4\ncreate: {kinds: [human]}\nclaim: {kinds: [agent]}\n\
         lease_seconds: 60\nspawn: {types: [step, review, gpu-step], max_children: 3, max_depth: 1}\n\
         input_schema: {type: object}\n",
    ),
    (
        "slow-run",
        "type: slow-run\nautonomy: L2\ncreate: {kinds: [human]}\nclaim: {kinds: [agent]}\n\
         lease_seconds: 60\nspawn: {types: [step], max_children: 3, max_depth: 1}\n\
         input_schema: {type: object}\n",
    ),
    (
        "nested",
        "type: nested\nautonomy: L4\ncreate: {kinds: [human, pipeline]}\n\
         claim: {kinds: [agent]}\nlease_seconds: 60\n\
         spawn: {types: [nested, step], max_children: 2, max_depth: 1}\n\
         input_schema: {type: object}\n",
    ),
    (
        "step",
        "type: step\nautonomy: L4\ncreate: {kinds: [human, pipeline]}\nclaim: {kinds: [agent]}\n\
         lease_seconds: 60\n\
         input_schema: {type: object, properties: {n: {type: integer}}}\n",
    ),
    (
        "gpu-step",
        "type: gpu-step\nautonomy: L4\ncreate: {kinds: [pipeline]}\n\
         claim: {kinds: [agent], requires: [gpu]}\nlease_seconds: 60\n\
         input_schema: {type: object}\n",
    ),
    (
        "review",
        "type: review\nautonomy: L2\ncreate: {kinds: [human, pipeline]}\n\
         claim: {kinds: [agent]}\nlease_seconds: 60\ninput_schema: {type: object}\n",
    ),
];

struct Harness {
    app: App,
    clock: Arc<FakeClock>,
    _dir: TempDir,
}

fn write_policies(dir: &Path) {
    std::fs::create_dir(dir).unwrap();
    for (name, text) in POLICIES {
        std::fs::write(dir.join(format!("{name}.yaml")), text).unwrap();
    }
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let policies = dir.path().join("policies");
    write_policies(&policies);
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies,
        pools: None,
    };
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let app = App::open(&config, clock.clone()).await.expect("app starts");
    register(
        &app,
        new_worker(
            AGENT,
            WorkerKind::Agent,
            &["run", "slow-run", "nested", "step", "review", "gpu-step"],
        ),
    )
    .await;
    Harness {
        app,
        clock,
        _dir: dir,
    }
}

fn human() -> Actor {
    Actor::human("gautier")
}

fn agent() -> Actor {
    Actor::Agent {
        worker: WorkerId::from(AGENT),
        version: "0.1.0".to_owned(),
    }
}

fn accepted(outcome: Outcome) -> (Vec<Event>, Task, Vec<Event>) {
    match outcome {
        Outcome::Accepted {
            events,
            task: Some(task),
            cascade,
        } => (events, task, cascade),
        other => panic!("expected an accepted command, got {other:?}"),
    }
}

fn refused(outcome: Outcome) -> Refusal {
    match outcome {
        Outcome::Refused { refusal, .. } => refusal,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn step(name: &str, task_type: &str, deps: &[&str]) -> Value {
    json!({
        "step": name,
        "type": task_type,
        "title": format!("Step {name}"),
        "inputs": { "n": 1 },
        "deps": deps,
    })
}

fn plan(steps: Vec<Value>) -> Value {
    json!({ "children": steps })
}

impl Harness {
    async fn create(&self, task_type: &str, deps: Vec<TaskId>) -> Task {
        let new = NewTask {
            requires: Default::default(),
            task_type: task_type.to_owned(),
            title: format!("A {task_type} task"),
            inputs: json!({}),
            deps,
            parent: None,
            priority: 0,
            source: Source::system("cli"),
            idempotency_key: None,
        };
        let outcome = self.app.handle(human(), Command::Create(new)).await;
        accepted(outcome.unwrap()).1
    }

    async fn claim(&self, id: TaskId) -> LeaseId {
        let command = Command::Claim {
            target: ClaimTarget::Task { id },
        };
        let (events, _, _) = accepted(self.app.handle(agent(), command).await.unwrap());
        match &events[0].kind {
            EventKind::TaskClaimed { lease, .. } => *lease,
            other => panic!("expected task_claimed, got {other:?}"),
        }
    }

    async fn submit(&self, lease: LeaseId, result: Value) -> Outcome {
        let command = Command::Submit {
            lease,
            result,
            transcripts: Vec::new(),
        };
        self.app.handle(agent(), command).await.unwrap()
    }

    /// Claim and submit; the result's outcome.
    async fn work(&self, id: TaskId, result: Value) -> Outcome {
        let lease = self.claim(id).await;
        self.submit(lease, result).await
    }

    async fn task(&self, id: TaskId) -> Task {
        self.app.store().task(id).await.unwrap().unwrap()
    }

    async fn state(&self, id: TaskId) -> TaskState {
        self.task(id).await.state
    }

    async fn task_count(&self) -> usize {
        self.app.store().tasks().await.unwrap().len()
    }

    /// The projection is the fold of the log, and a rebuild gives the same
    /// rows back.
    async fn assert_replays(&self) {
        let store = self.app.store();
        assert!(store.check_projection().await.unwrap().is_empty());
        let before = store.tasks().await.unwrap();
        store.rebuild_projection().await.unwrap();
        assert_eq!(store.tasks().await.unwrap(), before);
    }
}

/// T1.1: when a task reaches done, every blocked task whose deps are now
/// all done is queued in the same transaction, with one `task_unblocked`
/// each, written by the board.
#[tokio::test]
async fn dep_done_unblocks_children() {
    let h = harness().await;
    let a = h.create("step", vec![]).await;
    let b = h.create("step", vec![]).await;
    let both = h.create("step", vec![a.id, b.id]).await;
    let only_a = h.create("step", vec![a.id]).await;
    assert_eq!(both.state, TaskState::Blocked);
    assert_eq!(only_a.state, TaskState::Blocked);

    // a is L4: its submit takes it straight to done.
    let (events, done, cascade) = accepted(h.work(a.id, json!({})).await);
    assert_eq!(done.state, TaskState::Done);
    assert_eq!(cascade.len(), 1, "{cascade:?}");
    let unblocked = &cascade[0];
    assert_eq!(unblocked.kind, EventKind::TaskUnblocked);
    assert_eq!(unblocked.task_id, Some(only_a.id));
    assert_eq!(unblocked.actor, Actor::System);
    assert_eq!(unblocked.version, Some(2));
    assert_eq!(
        unblocked.seq,
        events.last().unwrap().seq + 1,
        "written in the same append, right after the result"
    );
    assert_eq!(h.state(only_a.id).await, TaskState::Queued);
    assert_eq!(h.state(both.id).await, TaskState::Blocked, "b is not done");

    let (_, _, cascade) = accepted(h.work(b.id, json!({})).await);
    assert_eq!(cascade.len(), 1);
    assert_eq!(cascade[0].task_id, Some(both.id));
    assert_eq!(h.state(both.id).await, TaskState::Queued);

    // The unblocked tasks are claimable like any queued task.
    h.claim(both.id).await;
    h.assert_replays().await;
}

/// Decision of 8 December: a cancelled dep leaves its dependants blocked.
#[tokio::test]
async fn a_cancelled_dep_leaves_its_dependants_blocked() {
    let h = harness().await;
    let dep = h.create("step", vec![]).await;
    let waiting = h.create("step", vec![dep.id]).await;
    let cancel = Command::Cancel {
        id: dep.id,
        reason: None,
        expected_version: None,
    };
    let (_, _, cascade) = accepted(h.app.handle(human(), cancel).await.unwrap());
    assert!(cascade.is_empty());
    assert_eq!(h.state(waiting.id).await, TaskState::Blocked);
}

/// A create decided against a stale read (its dep was not yet done) is
/// checked again inside its own transaction, so it is never left blocked.
#[tokio::test]
async fn a_blocked_create_whose_deps_are_done_is_unblocked_at_once() {
    let h = harness().await;
    let dep = h.create("step", vec![]).await;
    accepted(h.work(dep.id, json!({})).await);

    let id = TaskId(Ulid::generate());
    let mut new = NewTask {
        requires: Default::default(),
        task_type: "step".into(),
        title: "Late".into(),
        inputs: json!({}),
        deps: vec![dep.id],
        parent: None,
        priority: 0,
        source: Source::system("cli"),
        idempotency_key: None,
    };
    new.deps = vec![dep.id];
    let created = NewEvent {
        id: Ulid::generate(),
        at: h.app.now(),
        actor: human(),
        kind: EventKind::TaskCreated {
            task: new,
            state: TaskState::Blocked,
        },
    };
    let appended = h
        .app
        .store()
        .append(Some(id), None, vec![created])
        .await
        .unwrap();
    assert_eq!(appended.cascade.len(), 1);
    assert_eq!(appended.cascade[0].kind, EventKind::TaskUnblocked);
    assert_eq!(h.state(id).await, TaskState::Queued);
    h.assert_replays().await;
}

/// T1.3: where an L4 run's result is applied (on submit), the gate creates
/// one `task_created` per child, by the run, in the run's own transaction.
#[tokio::test]
async fn pipeline_children_created_in_one_transaction() {
    let h = harness().await;
    let run = h.create("run", vec![]).await;
    let result = plan(vec![
        step("first", "step", &[]),
        step("second", "step", &["first"]),
        step("check", "review", &["first", "second"]),
    ]);
    let (events, done, cascade) = accepted(h.work(run.id, result).await);
    assert_eq!(done.state, TaskState::Done);
    assert_eq!(cascade.len(), 3);

    let mut seq = events.last().unwrap().seq;
    let mut ids = Vec::new();
    for (event, name) in cascade.iter().zip(["first", "second", "check"]) {
        seq += 1;
        assert_eq!(event.seq, seq, "one append, no gap");
        assert_eq!(event.actor, Actor::Pipeline { task: run.id });
        assert_eq!(event.version, Some(1));
        let id = event.task_id.unwrap();
        let child = h.task(id).await;
        assert_eq!(child.parent, Some(run.id));
        assert_eq!(child.created_by, Actor::Pipeline { task: run.id });
        assert_eq!(child.idempotency_key, Some(child_key(run.id, name)));
        assert_eq!(child.source.system, "pipeline");
        assert_eq!(child.title, format!("Step {name}"));
        ids.push(id);
    }
    let children = h.app.store().children(run.id).await.unwrap();
    assert_eq!(
        children.iter().map(|c| c.id).collect::<Vec<_>>(),
        ids,
        "children in creation order"
    );
    assert_eq!(children[0].state, TaskState::Queued);
    assert_eq!(children[1].state, TaskState::Blocked);
    assert_eq!(children[1].deps, [ids[0]]);
    assert_eq!(children[2].deps, [ids[0], ids[1]]);

    // The tree runs on its own from here: finishing a step unblocks the next.
    let (_, _, cascade) = accepted(h.work(ids[0], json!({})).await);
    assert_eq!(cascade.len(), 1);
    assert_eq!(cascade[0].task_id, Some(ids[1]));
    accepted(h.work(ids[1], json!({})).await);
    assert_eq!(h.state(ids[2]).await, TaskState::Queued);
    h.assert_replays().await;
}

/// If one child cannot be written, nothing is: not the result, not the
/// other children.
#[tokio::test]
async fn a_failed_child_write_leaves_nothing() {
    let h = harness().await;
    let run = h.create("run", vec![]).await;
    h.claim(run.id).await;
    let run = h.task(run.id).await;
    let before = h.app.store().log().await.unwrap().len();

    // Someone already holds the second child's key.
    let squatter = NewTask {
        idempotency_key: Some(child_key(run.id, "second")),
        ..NewTask {
            requires: Default::default(),
            task_type: "step".into(),
            title: "Squatter".into(),
            inputs: json!({}),
            deps: vec![],
            parent: None,
            priority: 0,
            source: Source::system("cli"),
            idempotency_key: None,
        }
    };
    accepted(
        h.app
            .handle(human(), Command::Create(squatter))
            .await
            .unwrap(),
    );
    let before = before + 1;

    let child = |name: &str| {
        let mut task = NewTask {
            requires: Default::default(),
            task_type: "step".into(),
            title: name.into(),
            inputs: json!({}),
            deps: vec![],
            parent: Some(run.id),
            priority: 0,
            source: Source::system("pipeline"),
            idempotency_key: Some(child_key(run.id, name)),
        };
        task.source.external_id = task.idempotency_key.clone();
        NewChild {
            id: TaskId(Ulid::generate()),
            event: NewEvent {
                id: Ulid::generate(),
                at: h.app.now(),
                actor: Actor::Pipeline { task: run.id },
                kind: EventKind::TaskCreated {
                    task,
                    state: TaskState::Queued,
                },
            },
        }
    };
    let comment = NewEvent {
        id: Ulid::generate(),
        at: h.app.now(),
        actor: human(),
        kind: EventKind::CommentAdded {
            body: "spawning".into(),
        },
    };
    let err = h
        .app
        .store()
        .append_with(
            Some(run.id),
            Some(&run),
            vec![comment],
            vec![child("first"), child("second")],
            Ulid::generate,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::IdempotencyKeyTaken { .. }),
        "{err:?}"
    );
    assert_eq!(h.app.store().log().await.unwrap().len(), before);
    assert!(h.app.store().children(run.id).await.unwrap().is_empty());
    assert_eq!(h.task(run.id).await, run);
}

/// T1.3: a plan the gate cannot carry out is refused with the reason, and
/// nothing is created: the run keeps its claim and can submit again.
#[tokio::test]
async fn plan_over_limits_creates_nothing() {
    let h = harness().await;
    let run = h.create("run", vec![]).await;
    let lease = h.claim(run.id).await;
    let count = h.task_count().await;

    let four = (1..=4)
        .map(|n| step(&format!("s{n}"), "step", &[]))
        .collect();
    let mut bad_inputs = step("s1", "step", &[]);
    bad_inputs["inputs"] = json!({ "n": "one" });
    let cases = [
        (plan(four), "4 children"),
        (plan(vec![step("s1", "nested", &[])]), "does not allow type"),
        (plan(vec![step("s1", "step", &["nope"])]), "not a step"),
        (
            plan(vec![
                step("s1", "step", &["s2"]),
                step("s2", "step", &["s1"]),
            ]),
            "cycle",
        ),
        (plan(vec![bad_inputs]), "input_schema"),
        (json!({ "markdown": "no plan" }), "not a plan"),
    ];
    for (result, want) in cases {
        let refusal = refused(h.submit(lease, result.clone()).await);
        let Refusal::State(Rejection::InvalidPlan { reason }) = &refusal else {
            panic!("{result}: expected invalid_plan, got {refusal:?}");
        };
        assert!(reason.contains(want), "{result}: {reason}");
        assert_eq!(refusal.rule(), "invalid_plan");
        assert_eq!(h.task_count().await, count, "{result}: nothing created");
        assert_eq!(h.state(run.id).await, TaskState::Claimed);
    }

    // The same lease can still submit a good plan.
    let (_, _, cascade) = accepted(h.submit(lease, plan(vec![step("s1", "step", &[])])).await);
    assert_eq!(cascade.len(), 1);
    h.assert_replays().await;
}

/// max_depth counts from the root: a run that is itself a child may not
/// create children under a max_depth of 1.
#[tokio::test]
async fn a_plan_too_deep_creates_nothing() {
    let h = harness().await;
    let root = h.create("nested", vec![]).await;
    let (_, _, cascade) = accepted(
        h.work(root.id, plan(vec![step("inner", "nested", &[])]))
            .await,
    );
    let inner = cascade[0].task_id.unwrap();

    let lease = h.claim(inner).await;
    let count = h.task_count().await;
    let refusal = refused(h.submit(lease, plan(vec![step("leaf", "step", &[])])).await);
    assert_eq!(refusal.rule(), "invalid_plan");
    assert!(format!("{refusal:?}").contains("depth 2"), "{refusal:?}");
    assert_eq!(h.task_count().await, count);
}

/// An L0 to L2 run's plan is checked on submit, so a bad one never waits
/// for review; its children are created where the result is approved.
#[tokio::test]
async fn an_l2_run_creates_its_children_on_approval() {
    let h = harness().await;
    let run = h.create("slow-run", vec![]).await;
    let lease = h.claim(run.id).await;
    let count = h.task_count().await;

    let refusal = refused(h.submit(lease, plan(vec![step("s1", "review", &[])])).await);
    assert_eq!(refusal.rule(), "invalid_plan");

    let good = plan(vec![step("s1", "step", &[]), step("s2", "step", &["s1"])]);
    let (_, waiting, cascade) = accepted(h.submit(lease, good).await);
    assert_eq!(waiting.state, TaskState::AwaitingApproval);
    assert!(cascade.is_empty(), "nothing before approval");
    assert_eq!(h.task_count().await, count);

    let approve = Command::Approve { id: run.id };
    let (events, done, cascade) = accepted(h.app.handle(human(), approve).await.unwrap());
    assert_eq!(done.state, TaskState::Done);
    assert!(matches!(events[0].kind, EventKind::ResultApproved { .. }));
    assert_eq!(cascade.len(), 2);
    assert!(
        cascade
            .iter()
            .all(|e| e.actor == Actor::Pipeline { task: run.id })
    );
    assert_eq!(h.task_count().await, count + 2);
    h.assert_replays().await;
}

/// Decision of 8 December: cancelling a run cancels its open children. A
/// claimed child's lease ends with it; a child awaiting review is left be.
#[tokio::test]
async fn cancelling_a_run_cancels_its_open_children() {
    let h = harness().await;
    let run = h.create("run", vec![]).await;
    let (_, _, cascade) = accepted(
        h.work(
            run.id,
            plan(vec![
                step("claimed", "step", &[]),
                step("blocked", "step", &["claimed"]),
                step("reviewed", "review", &[]),
            ]),
        )
        .await,
    );
    let ids: Vec<TaskId> = cascade.iter().map(|e| e.task_id.unwrap()).collect();
    let (claimed, blocked, reviewed) = (ids[0], ids[1], ids[2]);
    let lease = h.claim(claimed).await;
    accepted(h.work(reviewed, json!({})).await);
    assert_eq!(h.state(reviewed).await, TaskState::AwaitingApproval);

    // Only the run's creator (or an admin) may cancel it, as any task.
    let cancel = Command::Cancel {
        id: run.id,
        reason: Some("wrong range".into()),
        expected_version: None,
    };
    let refusal = refused(h.app.handle(agent(), cancel.clone()).await.unwrap());
    assert_eq!(refusal.rule(), "policy.not_creator");

    let (_, run_after, cascade) = accepted(h.app.handle(human(), cancel.clone()).await.unwrap());
    assert_eq!(run_after.state, TaskState::Cancelled);
    assert_eq!(cascade.len(), 2, "{cascade:?}");
    for event in &cascade {
        assert_eq!(event.actor, Actor::System);
        let EventKind::TaskCancelled {
            reason,
            lease: ended,
        } = &event.kind
        else {
            panic!("expected task_cancelled, got {:?}", event.kind);
        };
        assert_eq!(reason.as_deref(), Some(run_cancelled(run.id).as_str()));
        if event.task_id == Some(claimed) {
            assert_eq!(*ended, Some(lease));
        } else {
            assert_eq!(*ended, None);
        }
    }
    assert_eq!(h.state(claimed).await, TaskState::Cancelled);
    assert_eq!(h.state(blocked).await, TaskState::Cancelled);
    assert_eq!(h.state(reviewed).await, TaskState::AwaitingApproval);

    // The child's holder learns its work is no longer wanted.
    let refusal = refused(h.submit(lease, json!({})).await);
    assert_eq!(refusal.rule(), "lease_cancelled");

    // Nothing open is left: a second cancel is refused.
    let refusal = refused(h.app.handle(human(), cancel).await.unwrap());
    assert_eq!(refusal.rule(), "invalid_state");
    h.assert_replays().await;
}

/// A done run with no open task below it stays done.
#[tokio::test]
async fn a_finished_run_cannot_be_cancelled() {
    let h = harness().await;
    let run = h.create("run", vec![]).await;
    let (_, _, cascade) = accepted(h.work(run.id, plan(vec![step("s1", "step", &[])])).await);
    accepted(h.work(cascade[0].task_id.unwrap(), json!({})).await);
    let cancel = Command::Cancel {
        id: run.id,
        reason: None,
        expected_version: None,
    };
    let refusal = refused(h.app.handle(human(), cancel).await.unwrap());
    assert_eq!(refusal.rule(), "invalid_state");
    assert_eq!(h.state(run.id).await, TaskState::Done);
}

/// The repo's own release-notes.run policy, end to end on the board: a plan
/// shaped like the demo's creates the tree, and the draft waits on every
/// summary.
#[tokio::test]
async fn the_release_notes_run_spawns_its_tree() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies: common::repo("policies"),
        pools: None,
    };
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let app = App::open(&config, clock).await.unwrap();
    register(
        &app,
        new_worker("planner", WorkerKind::Agent, &["release-notes.run"]),
    )
    .await;
    let planner = Actor::Agent {
        worker: WorkerId::from("planner"),
        version: "0.1.0".into(),
    };
    let new = NewTask {
        requires: Default::default(),
        task_type: "release-notes.run".into(),
        title: "Release notes for v0.2".into(),
        inputs: json!({ "range": "v0.1..v0.2", "languages": ["en"] }),
        deps: vec![],
        parent: None,
        priority: 0,
        source: Source::system("cli"),
        idempotency_key: None,
    };
    let (_, run, _) = accepted(app.handle(human(), Command::Create(new)).await.unwrap());
    let claim = Command::Claim {
        target: ClaimTarget::Task { id: run.id },
    };
    let (events, _, _) = accepted(app.handle(planner.clone(), claim).await.unwrap());
    let EventKind::TaskClaimed { lease, .. } = events[0].kind else {
        panic!("expected a claim");
    };
    let range = "v0.1..v0.2";
    let result = json!({ "children": [
        { "step": "pr-12", "type": "summarise-pr", "title": "Summarise #12",
          "inputs": { "pr": 12, "range": range } },
        { "step": "pr-14", "type": "summarise-pr", "title": "Summarise #14",
          "inputs": { "pr": 14, "range": range } },
        { "step": "draft", "type": "release-notes.draft", "title": "Draft the notes in French",
          "inputs": { "range": range, "language": "fr" }, "deps": ["pr-12", "pr-14"] },
        { "step": "translate-en", "type": "translate", "title": "Translate into English",
          "inputs": { "language": "en" }, "deps": ["draft"] },
        { "step": "sign-off", "type": "sign-off", "title": "Sign off v0.2",
          "inputs": { "range": range }, "deps": ["translate-en"] },
    ]});
    let submit = Command::Submit {
        lease,
        result,
        transcripts: Vec::new(),
    };
    let (_, done, cascade) = accepted(app.handle(planner, submit).await.unwrap());
    assert_eq!(done.state, TaskState::Done);
    assert_eq!(cascade.len(), 5);
    let children = app.store().children(run.id).await.unwrap();
    let states: Vec<(&str, TaskState)> = children
        .iter()
        .map(|c| (c.task_type.as_str(), c.state))
        .collect();
    assert_eq!(
        states,
        [
            ("summarise-pr", TaskState::Queued),
            ("summarise-pr", TaskState::Queued),
            ("release-notes.draft", TaskState::Blocked),
            ("translate", TaskState::Blocked),
            ("sign-off", TaskState::Blocked),
        ]
    );
    assert_eq!(children[2].deps, [children[0].id, children[1].id]);
}

/// Write a run's children straight to the store, as an earlier application
/// of `result` would have (T2.1 tests a second one). Returns their ids.
async fn write_children(h: &Harness, run: &Task, result: &Value) -> Vec<TaskId> {
    let rule = magent_core::SpawnLimits {
        types: vec!["step".into(), "review".into()],
        max_children: 3,
        max_depth: 1,
    };
    let children =
        magent_core::plan_children(run, result, &rule, 0, || TaskId(Ulid::generate())).unwrap();
    let ids = children.iter().map(|c| c.id).collect();
    let note = NewEvent {
        id: Ulid::generate(),
        at: h.app.now(),
        actor: human(),
        kind: EventKind::CommentAdded {
            body: "applied before the crash".into(),
        },
    };
    let children = children
        .iter()
        .map(|c| NewChild {
            id: c.id,
            event: NewEvent {
                id: Ulid::generate(),
                at: h.app.now(),
                actor: Actor::Pipeline { task: run.id },
                kind: c.event(),
            },
        })
        .collect();
    h.app
        .store()
        .append_with(
            Some(run.id),
            Some(run),
            vec![note],
            children,
            Ulid::generate,
        )
        .await
        .unwrap();
    ids
}

/// T2.1: a run whose result is applied a second time (a retry after a
/// crash, or a second claim after the first lease expired) finds every
/// child by its idempotency key `<run>:<step>` and creates none. The run
/// still finishes. A plan that differs from the children already made is
/// refused, not merged, and so is a key held by a task the run did not make.
#[tokio::test]
async fn retried_run_creates_no_duplicates() {
    let h = harness().await;
    let result = plan(vec![
        step("first", "step", &[]),
        step("second", "step", &["first"]),
        step("check", "review", &["first", "second"]),
    ]);

    // The first application's children are in; the run is applied again
    // by a second claim, after the first lease expired.
    let run = h.create("run", vec![]).await;
    h.claim(run.id).await;
    h.clock.advance(time::Duration::seconds(61));
    h.app.sweep().await.unwrap();
    let run = h.task(run.id).await;
    assert_eq!(run.state, TaskState::Queued);
    let ids = write_children(&h, &run, &result).await;
    let tasks = h.task_count().await;
    let (events, done, cascade) = accepted(h.work(run.id, result.clone()).await);
    assert_eq!(done.state, TaskState::Done);
    assert!(
        events.iter().any(|e| e.kind.name() == "result_applied"),
        "{events:?}"
    );
    assert!(cascade.is_empty(), "no child is created twice: {cascade:?}");
    assert_eq!(h.task_count().await, tasks);
    let mut children: Vec<TaskId> = h
        .app
        .store()
        .children(run.id)
        .await
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect();
    let mut ids = ids;
    children.sort();
    ids.sort();
    assert_eq!(children, ids);

    // A different plan on retry is refused with the reason; nothing lands.
    for different in [
        plan(vec![
            step("first", "step", &[]),
            step("second", "step", &["first"]),
        ]),
        plan(vec![
            step("first", "step", &[]),
            step("second", "step", &[]),
            step("check", "review", &["first", "second"]),
        ]),
        plan(vec![
            step("first", "step", &[]),
            step("second", "step", &["first"]),
            step("other", "review", &["first", "second"]),
        ]),
    ] {
        let run = h.create("run", vec![]).await;
        write_children(&h, &run, &result).await;
        let tasks = h.task_count().await;
        let lease = h.claim(run.id).await;
        let refusal = refused(h.submit(lease, different).await);
        match refusal {
            Refusal::State(Rejection::InvalidPlan { reason }) => {
                assert!(reason.contains("same plan"), "{reason}");
            }
            other => panic!("expected invalid_plan, got {other:?}"),
        }
        assert_eq!(h.task_count().await, tasks);
        assert_eq!(h.state(run.id).await, TaskState::Claimed);
    }

    // A key someone else took is not adopted as the run's child.
    let run = h.create("run", vec![]).await;
    let squatter = NewTask {
        requires: Default::default(),
        task_type: "step".into(),
        title: "Step first".into(),
        inputs: json!({ "n": 1 }),
        deps: vec![],
        parent: Some(run.id),
        priority: 0,
        source: Source::system("pipeline"),
        idempotency_key: Some(child_key(run.id, "first")),
    };
    accepted(
        h.app
            .handle(human(), Command::Create(squatter))
            .await
            .unwrap(),
    );
    let refusal = refused(h.work(run.id, plan(vec![step("first", "step", &[])])).await);
    assert_eq!(refusal.rule(), "invalid_plan");
    h.assert_replays().await;
}

/// T2.2: a claim hands the task its deps' applied results, each under its
/// step name, so a child reads what the steps before it produced.
#[tokio::test]
async fn a_claim_carries_its_deps_results() {
    let h = harness().await;
    let run = h.create("run", vec![]).await;
    let result = plan(vec![
        step("first", "step", &[]),
        step("second", "step", &[]),
        step("check", "review", &["first", "second"]),
    ]);
    let (_, _, cascade) = accepted(h.work(run.id, result).await);
    let ids: Vec<TaskId> = cascade.iter().map(|e| e.task_id.unwrap()).collect();
    accepted(h.work(ids[0], json!({ "summary": "one" })).await);
    accepted(h.work(ids[1], json!({ "summary": "two" })).await);

    let check = h.task(ids[2]).await;
    assert_eq!(check.state, TaskState::Queued);
    let deps = h.app.dep_results(&check).await.unwrap();
    let got: Vec<(Option<&str>, &Value)> = deps
        .iter()
        .map(|d| (d.step.as_deref(), &d.result))
        .collect();
    assert_eq!(
        got,
        [
            (Some("first"), &json!({ "summary": "one" })),
            (Some("second"), &json!({ "summary": "two" }))
        ]
    );
    assert_eq!(deps[0].task, ids[0]);
    assert_eq!(deps[0].task_type, "step");

    // A dep no pipeline made has no step name.
    let plain = h.create("step", vec![]).await;
    accepted(h.work(plain.id, json!({ "summary": "by hand" })).await);
    let after = h.create("step", vec![plain.id]).await;
    let deps = h.app.dep_results(&after).await.unwrap();
    assert_eq!(deps[0].step, None);
    assert_eq!(deps[0].result, json!({ "summary": "by hand" }));
}

/// Week 7, design decision 18: a child's requirements are its type's floor,
/// then its step's, then its run's only when the step asks to inherit them.
/// A retried run with other requirements is a different plan.
#[tokio::test]
async fn children_take_their_floor_their_step_and_inherit_only_when_asked() {
    let h = harness().await;
    let new = NewTask {
        requires: magent_core::Selector::parse(["net=internal"]).unwrap(),
        task_type: "run".to_owned(),
        title: "A run".to_owned(),
        inputs: json!({}),
        deps: Vec::new(),
        parent: None,
        priority: 0,
        source: Source::system("cli"),
        idempotency_key: None,
    };
    let outcome = h.app.handle(human(), Command::Create(new)).await;
    let run = accepted(outcome.unwrap()).1;
    // The run itself needs net=internal: give the agent its labels.
    h.app
        .handle_as(
            magent_server::Principal::admin(),
            Command::ChangeLabels {
                worker: WorkerId::from(AGENT),
                labels: [("net".to_owned(), "internal".to_owned())].into(),
                reason: "runs read internal repos".to_owned(),
            },
        )
        .await
        .unwrap();
    let mut plain = step("plain", "step", &[]);
    plain["requires"] = json!(["os=linux"]);
    let mut gpu = step("gpu", "gpu-step", &[]);
    gpu["requires"] = json!(["region in (eu)"]);
    let mut inherit = step("inherit", "gpu-step", &[]);
    inherit["inherit_requires"] = json!(true);
    let (_, _, cascade) = accepted(h.work(run.id, plan(vec![plain, gpu, inherit])).await);
    let mut requires = Vec::new();
    for event in &cascade {
        requires.push(h.task(event.task_id.unwrap()).await.requires.to_string());
    }
    assert_eq!(
        requires,
        ["os=linux", "gpu, region in (eu)", "gpu, net=internal"]
    );
    h.assert_replays().await;

    // Without the labels, the GPU child cannot be claimed.
    let refused = refused(
        h.app
            .handle(
                agent(),
                Command::Claim {
                    target: ClaimTarget::Task {
                        id: cascade[1].task_id.unwrap(),
                    },
                },
            )
            .await
            .unwrap(),
    );
    assert_eq!(refused.rule(), "claim.requirements");
}
