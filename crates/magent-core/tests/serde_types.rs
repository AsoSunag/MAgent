//! T1.2: every domain type round-trips through serde, and the event JSON is
//! frozen in insta snapshots so a format change is always a reviewed change.

mod common;

use std::fmt::Debug;

use common::*;
use magent_core::{
    Actor, ActorKind, Autonomy, ClaimTarget, Command, EVENT_SCHEMA_VERSION, Event, EventKind,
    LeaseId, Rejection, Source, Task, TaskId, TaskPatch, TaskState, WorkerId,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;
use time::Duration;

fn round_trip<T: Serialize + DeserializeOwned + PartialEq + Debug>(value: &T) {
    let text = serde_json::to_string(value).unwrap();
    let back: T = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{text}: {e}"));
    assert_eq!(&back, value, "{text}");
}

fn actors() -> Vec<Actor> {
    vec![
        human(),
        agent(WORKER),
        Actor::Connector {
            name: "github".into(),
        },
        Actor::Pipeline { task: task_id(9) },
        Actor::System,
    ]
}

fn commands() -> Vec<Command> {
    let (id, lease) = (task_id(1), lease_id(1));
    vec![
        Command::Create(new_task()),
        Command::Update {
            id,
            expected_version: 3,
            patch: TaskPatch {
                title: Some("New title".into()),
                ..TaskPatch::default()
            },
        },
        Command::Cancel {
            id,
            reason: Some("duplicate".into()),
        },
        Command::Comment {
            id,
            body: "Ship it".into(),
        },
        Command::Claim {
            target: ClaimTarget::Task { id },
        },
        Command::Claim {
            target: ClaimTarget::Next {
                task_type: "release-notes.draft".into(),
            },
        },
        Command::Heartbeat { lease },
        Command::Release { lease },
        Command::Submit {
            lease,
            result: json!({ "markdown": "# v1.3" }),
        },
        Command::ExpireLease { lease },
    ]
}

/// One event of every kind, with fixed ids and times.
fn event_kinds() -> Vec<EventKind> {
    let lease = lease_id(1);
    vec![
        EventKind::TaskCreated {
            task: new_task(),
            state: TaskState::Queued,
        },
        EventKind::TaskUpdated {
            patch: TaskPatch {
                priority: Some(2),
                ..TaskPatch::default()
            },
        },
        EventKind::TaskCancelled {
            reason: Some("duplicate".into()),
        },
        EventKind::CommentAdded {
            body: "Ship it".into(),
        },
        EventKind::TaskClaimed {
            worker: WorkerId::from(WORKER),
            lease,
            expires_at: T0 + Duration::seconds(LEASE_SECONDS),
        },
        EventKind::TaskStarted { lease },
        EventKind::LeaseReleased { lease },
        EventKind::LeaseExpired {
            lease,
            last_heartbeat: Some(T0 + Duration::seconds(60)),
        },
        EventKind::ResultSubmitted {
            lease,
            result: json!({ "markdown": "# v1.3" }),
            autonomy: Autonomy::L2,
        },
        Rejection::VersionConflict {
            expected: 1,
            actual: 2,
        }
        .to_event(&Command::Update {
            id: task_id(1),
            expected_version: 1,
            patch: TaskPatch {
                priority: Some(2),
                ..TaskPatch::default()
            },
        }),
    ]
}

fn event(n: u64, kind: EventKind) -> Event {
    let rejected = !kind.bumps_version();
    Event {
        seq: n as i64,
        id: ulid(10_000 + n as u128),
        task_id: Some(task_id(1)),
        version: if rejected { None } else { Some(n) },
        at: T0,
        actor: human(),
        schema: EVENT_SCHEMA_VERSION,
        kind,
    }
}

#[test]
fn ids_round_trip_as_plain_strings() {
    round_trip(&task_id(1));
    round_trip(&lease_id(1));
    round_trip(&WorkerId::from(WORKER));
    round_trip(&TaskId(ulid::Ulid::from_parts(u64::MAX >> 16, u128::MAX)));
    round_trip(&LeaseId(ulid::Ulid::nil()));
    assert_eq!(
        serde_json::to_value(task_id(1)).unwrap(),
        json!(task_id(1).to_string())
    );
    assert_eq!(
        serde_json::to_value(WorkerId::from(WORKER)).unwrap(),
        json!(WORKER)
    );
    assert_eq!(
        task_id(1).to_string().parse::<TaskId>().unwrap(),
        task_id(1)
    );
}

#[test]
fn enums_round_trip() {
    for actor in actors() {
        round_trip(&actor);
        round_trip(&actor.kind());
    }
    for state in TaskState::ALL {
        round_trip(&state);
        assert_eq!(serde_json::to_value(state).unwrap(), json!(state.as_str()));
    }
    for level in [
        Autonomy::L0,
        Autonomy::L1,
        Autonomy::L2,
        Autonomy::L3,
        Autonomy::L4,
    ] {
        round_trip(&level);
    }
    assert_eq!(serde_json::to_value(Autonomy::L2).unwrap(), json!("L2"));
    assert_eq!(
        serde_json::to_value(ActorKind::Agent).unwrap(),
        json!("agent")
    );
}

#[test]
fn task_types_round_trip() {
    round_trip(&new_task());
    round_trip(&Source {
        system: "github".into(),
        external_id: Some("issue-12".into()),
        url: Some("https://example.com/issues/12".into()),
    });
    round_trip(&TaskPatch::default());
    round_trip(&TaskPatch {
        title: Some("t".into()),
        inputs: Some(json!({ "a": 1 })),
        priority: Some(-1),
    });
    let task = Task {
        id: task_id(1),
        task_type: "release-notes.draft".into(),
        title: "Draft release notes".into(),
        inputs: json!({ "range": "v1.2..v1.3" }),
        deps: vec![task_id(2), task_id(3)],
        parent: Some(task_id(4)),
        state: TaskState::Claimed,
        priority: 7,
        source: Source::system("cli"),
        idempotency_key: Some("cli-123".into()),
        created_by: human(),
        holder: Some(WorkerId::from(WORKER)),
        version: 2,
    };
    round_trip(&task);
}

#[test]
fn new_task_fills_defaults() {
    let new: magent_core::NewTask = serde_json::from_value(json!({
        "task_type": "release-notes.draft",
        "title": "Draft",
        "source": { "system": "cli" }
    }))
    .unwrap();
    assert_eq!(new.inputs, serde_json::Value::Null);
    assert!(new.deps.is_empty());
    assert_eq!(
        (new.parent, new.priority, new.idempotency_key),
        (None, 0, None)
    );
}

#[test]
fn commands_round_trip() {
    for cmd in commands() {
        round_trip(&cmd);
    }
}

#[test]
fn rejections_round_trip() {
    let lease = lease_id(1);
    let all = [
        Rejection::TaskNotFound,
        Rejection::AlreadyExists,
        Rejection::VersionConflict {
            expected: 1,
            actual: 2,
        },
        Rejection::InvalidState {
            command: "claim".into(),
            state: TaskState::Done,
        },
        Rejection::InvalidInput {
            reason: "title is empty".into(),
        },
        Rejection::ActorNotAllowed {
            command: "claim".into(),
            actor: ActorKind::Human,
        },
        Rejection::LeaseMismatch { lease },
        Rejection::NotLeaseHolder,
        Rejection::LeaseExpired { lease },
        Rejection::LeaseNotExpired { lease },
    ];
    for rejection in all {
        round_trip(&rejection);
    }
}

#[test]
fn events_round_trip() {
    for (n, kind) in event_kinds().into_iter().enumerate() {
        round_trip(&event(n as u64 + 1, kind));
    }
    // A rejected create has neither task id nor version.
    let mut rejected_create = event(
        1,
        Rejection::TaskNotFound.to_event(&Command::Create(new_task())),
    );
    rejected_create.task_id = None;
    round_trip(&rejected_create);
}

#[test]
fn event_json_is_frozen() {
    let kinds = event_kinds();
    assert_eq!(kinds.len(), 10, "one snapshot per event kind");
    for (n, kind) in kinds.into_iter().enumerate() {
        let name = kind.name();
        insta::assert_json_snapshot!(name, event(n as u64 + 1, kind));
    }
}

#[test]
fn command_json_is_frozen() {
    insta::assert_json_snapshot!("commands", commands());
}
