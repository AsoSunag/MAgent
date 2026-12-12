//! Week 3, T1.3: the plan check is a pure function, tested on its own. The
//! handler only writes what it returns.

mod common;

use common::*;
use magent_core::{
    Actor, Command, EVENT_SCHEMA_VERSION, Event, EventKind, Rejection, SpawnLimits, Task, TaskId,
    TaskState, apply, child_key, decide, plan_children,
};
use serde_json::{Value, json};

fn limits() -> SpawnLimits {
    SpawnLimits {
        types: vec!["summarise-pr".into(), "release-notes.draft".into()],
        max_children: 3,
        max_depth: 1,
    }
}

/// A done run at the root of its tree.
fn run() -> Task {
    let mut board = Board::new();
    board.run(Command::Create(new_task()), human()).unwrap();
    let mut task = board.task().clone();
    task.task_type = "release-notes.run".into();
    task.priority = 7;
    task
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

/// Ids 100, 101, ... in plan order.
fn minter() -> impl FnMut() -> TaskId {
    let mut n = 100;
    move || {
        n += 1;
        task_id(n - 1)
    }
}

fn refused(result: Value, depth: u32) -> String {
    match plan_children(&run(), &result, &limits(), depth, minter()) {
        Err(Rejection::InvalidPlan { reason }) => reason,
        other => panic!("expected an invalid plan, got {other:?}"),
    }
}

#[test]
fn a_plan_becomes_children_of_the_run() {
    let run = run();
    let result = plan(vec![
        step("pr-1", "summarise-pr", &[]),
        step("pr-2", "summarise-pr", &[]),
        step("draft", "release-notes.draft", &["pr-1", "pr-2"]),
    ]);
    let children = plan_children(&run, &result, &limits(), 0, minter()).unwrap();

    assert_eq!(children.len(), 3);
    let ids: Vec<TaskId> = children.iter().map(|c| c.id).collect();
    assert_eq!(ids, [task_id(100), task_id(101), task_id(102)]);
    for child in &children {
        assert_eq!(child.task.parent, Some(run.id));
        assert_eq!(
            child.task.priority, 7,
            "children inherit the run's priority"
        );
        assert_eq!(child.task.source.system, "pipeline");
        let key = child_key(run.id, &child.step);
        assert_eq!(child.task.idempotency_key.as_deref(), Some(key.as_str()));
        assert_eq!(child.task.source.external_id.as_deref(), Some(key.as_str()));
        assert_eq!(child.task.inputs, json!({ "n": 1 }));
    }
    assert_eq!(children[0].state, TaskState::Queued);
    assert!(children[0].task.deps.is_empty());
    assert_eq!(children[2].state, TaskState::Blocked);
    assert_eq!(children[2].task.deps, [task_id(100), task_id(101)]);
    assert_eq!(children[2].task.title, "Step draft");
    assert!(matches!(
        children[2].event(),
        EventKind::TaskCreated {
            state: TaskState::Blocked,
            ..
        }
    ));
}

#[test]
fn deps_may_name_a_later_step_and_an_empty_plan_creates_nothing() {
    let result = plan(vec![
        step("draft", "release-notes.draft", &["pr-1"]),
        step("pr-1", "summarise-pr", &[]),
    ]);
    let children = plan_children(&run(), &result, &limits(), 0, minter()).unwrap();
    assert_eq!(children[0].task.deps, [task_id(101)]);

    // No children: nothing to check against the depth either.
    let none = plan_children(&run(), &plan(vec![]), &limits(), 5, minter()).unwrap();
    assert!(none.is_empty());
}

#[test]
fn a_plan_over_the_limits_is_refused() {
    let four = (1..=4)
        .map(|n| step(&format!("pr-{n}"), "summarise-pr", &[]))
        .collect();
    assert!(refused(plan(four), 0).contains("4 children"));

    // The run is itself a child: its children would be at depth 2.
    let one = plan(vec![step("pr-1", "summarise-pr", &[])]);
    assert!(refused(one, 1).contains("depth 2"));
}

#[test]
fn a_bad_plan_is_refused_with_the_reason() {
    let cases = [
        (json!({ "markdown": "# v1.3" }), "not a plan"),
        (
            json!({ "children": [{ "step": "a", "type": "summarise-pr", "title": "A", "autonomy": "L4" }] }),
            "not a plan",
        ),
        (
            plan(vec![step("a", "translate", &[])]),
            "does not allow type",
        ),
        (
            plan(vec![
                step("a", "summarise-pr", &[]),
                step("a", "summarise-pr", &[]),
            ]),
            "appears twice",
        ),
        (plan(vec![step("a b", "summarise-pr", &[])]), "step name"),
        (plan(vec![step("", "summarise-pr", &[])]), "step name"),
        (plan(vec![step("a", "summarise-pr", &["a"])]), "itself"),
        (plan(vec![step("a", "summarise-pr", &["b"])]), "not a step"),
        (
            plan(vec![
                step("a", "summarise-pr", &[]),
                step("b", "summarise-pr", &["a", "a"]),
            ]),
            "twice in deps",
        ),
        (
            plan(vec![
                step("a", "summarise-pr", &["c"]),
                step("b", "summarise-pr", &["a"]),
                step("c", "summarise-pr", &["b"]),
            ]),
            "cycle",
        ),
    ];
    for (result, expected) in cases {
        let reason = refused(result.clone(), 0);
        assert!(reason.contains(expected), "{result}: {reason}");
    }
    let mut untitled = step("a", "summarise-pr", &[]);
    untitled["title"] = json!(" ");
    assert!(refused(plan(vec![untitled]), 0).contains("title is empty"));
}

#[test]
fn an_invalid_plan_rule_is_named() {
    let rejection = Rejection::InvalidPlan { reason: "x".into() };
    assert_eq!(rejection.rule(), "invalid_plan");
}

/// T1.1: unblocking is an event of its own; only a blocked task takes it.
#[test]
fn task_unblocked_moves_a_blocked_task_to_the_queue() {
    let mut board = Board::new();
    let mut new = new_task();
    new.deps = vec![task_id(50)];
    board.run(Command::Create(new), human()).unwrap();
    assert_eq!(board.state(), TaskState::Blocked);

    let unblocked = |version| Event {
        seq: 9,
        id: ulid(9_000 + u128::from(version)),
        task_id: Some(board.id),
        worker_id: None,
        policy: None,
        pool: None,
        version: Some(version),
        at: T0,
        actor: Actor::System,
        schema: EVENT_SCHEMA_VERSION,
        kind: EventKind::TaskUnblocked,
    };
    let queued = apply(board.task.clone(), &unblocked(2)).unwrap().unwrap();
    assert_eq!(queued.state, TaskState::Queued);
    assert_eq!(queued.version, 2);

    // A queued task is not blocked: the event does not apply.
    assert!(apply(Some(queued), &unblocked(3)).is_err());
}

/// A done run may be cancelled while tasks below it are open; the store
/// cancels those in the same transaction. With none open, done stays done.
#[test]
fn a_done_run_is_cancelled_only_while_its_children_are_open() {
    let mut board = Board::new();
    board.run(Command::Create(new_task()), human()).unwrap();
    let mut done = board.task().clone();
    done.state = TaskState::Done;
    let cancel = Command::Cancel {
        id: done.id,
        reason: Some("not this release".into()),
        expected_version: None,
    };

    let mut ctx = board.ctx(human());
    assert_eq!(
        decide(&cancel, Some(&done), &ctx).unwrap_err().rule(),
        "invalid_state"
    );
    ctx.open_children = true;
    assert_eq!(
        decide(&cancel, Some(&done), &ctx).unwrap(),
        [EventKind::TaskCancelled {
            reason: Some("not this release".into()),
            lease: None,
        }]
    );
}
