//! T1.2: every domain type round-trips through serde, and the event JSON is
//! frozen in insta snapshots so a format change is always a reviewed change.

mod common;

use std::fmt::Debug;

use common::*;
use magent_core::{
    Actor, ActorKind, Autonomy, ClaimTarget, Command, Counts, EVENT_SCHEMA_VERSION, Event,
    EventKind, Labels, LeaseId, NewTask, NewWorker, Rejection, Selector, Source, Task, TaskId,
    TaskPatch, TaskState, TokenId, TranscriptId, Worker, WorkerId, WorkerKind, WorkerStatus,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;
use time::Duration;
use ulid::Ulid;

fn round_trip<T: Serialize + DeserializeOwned + PartialEq + Debug>(value: &T) {
    let text = serde_json::to_string(value).unwrap();
    let back: T = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{text}: {e}"));
    assert_eq!(&back, value, "{text}");
}

fn actors() -> Vec<Actor> {
    vec![
        human(),
        Actor::Human {
            id: "gautier".into(),
            worker: Some(WorkerId::from("gautier-cli")),
        },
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
            expected_version: None,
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
            transcripts: Vec::new(),
        },
        Command::ExpireLease { lease },
        Command::Approve { id },
        Command::Reject {
            id,
            feedback: "Group the fixes by component".into(),
        },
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
            lease: None,
        },
        EventKind::CommentAdded {
            body: "Ship it".into(),
        },
        EventKind::TaskClaimed {
            worker: WorkerId::from(WORKER),
            lease,
            expires_at: T0 + Duration::seconds(LEASE_SECONDS),
            worker_version: Some("1.4.0".into()),
            copilot: None,
        },
        EventKind::TaskStarted { lease },
        EventKind::LeaseReleased {
            lease,
            reason: Some("worker_disabled".into()),
        },
        EventKind::LeaseExpired {
            lease,
            last_heartbeat: Some(T0 + Duration::seconds(60)),
        },
        EventKind::ResultSubmitted {
            lease,
            result: json!({ "markdown": "# v1.3" }),
            autonomy: Autonomy::L2,
            worker_version: Some("1.4.0".into()),
            review: false,
        },
        EventKind::ResultApproved {
            worker_version: Some("1.4.0".into()),
        },
        EventKind::ResultRejected {
            feedback: "Group the fixes by component".into(),
            worker_version: Some("1.4.0".into()),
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
        // D8, last so the earlier snapshots keep their numbers.
        EventKind::TranscriptAttached {
            transcript: TranscriptId(ulid(500)),
            lease,
            session: "4f0c2b1e-9a7d-4c11-8f3e-1d2c3b4a5f60".into(),
            bytes: 18_432,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            redactions: 3,
        },
        // Week 3, T1.1.
        EventKind::TaskUnblocked,
        // Week 3, T2.3 and T2.4.
        EventKind::ResultApplied {
            worker_version: Some("1.4.0".into()),
        },
        EventKind::TranscriptExpired {
            transcript: TranscriptId(ulid(500)),
            attached_at: T0,
            retain_days: 90,
        },
    ]
}

fn event(n: u64, kind: EventKind) -> Event {
    let rejected = !kind.bumps_version();
    Event {
        seq: n as i64,
        id: ulid(10_000 + n as u128),
        task_id: Some(task_id(1)),
        worker_id: None,
        policy: None,
        pool: None,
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
        requires: Default::default(),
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
        submission: None,
        feedback: Some("Group the fixes by component".into()),
        version: 2,
        copilot: None,
    };
    round_trip(&task);
    round_trip(&Task {
        copilot: Some(magent_core::Copilot {
            person: "gautier".into(),
            requested_at: T0,
            worker: Some(WorkerId::from(WORKER)),
        }),
        ..task.clone()
    });
    round_trip(&magent_core::Submission {
        by: human(),
        worker: WorkerId::from(WORKER),
        worker_version: Some("1.4.0".into()),
    });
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
        Rejection::LeaseCancelled { lease },
        Rejection::InvalidPlan {
            reason: "step \"a\" depends on itself".into(),
        },
        Rejection::Requirements {
            unmet: vec!["gpu=true".into(), "region in (eu, fr)".into()],
        },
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
    assert_eq!(kinds.len(), 16, "one snapshot per event kind");
    for (n, kind) in kinds.into_iter().enumerate() {
        let name = kind.name();
        insta::assert_json_snapshot!(name, event(n as u64 + 1, kind));
    }
    // Week 3, D9: a pipeline run's child, created by the run.
    let mut child = new_task();
    child.parent = Some(task_id(9));
    child.deps = vec![task_id(8)];
    child.source = Source {
        system: "pipeline".into(),
        external_id: Some(format!("{}:draft", task_id(9))),
        url: None,
    };
    child.idempotency_key = child.source.external_id.clone();
    let mut created = event(
        1,
        EventKind::TaskCreated {
            task: child,
            state: TaskState::Blocked,
        },
    );
    created.actor = Actor::Pipeline { task: task_id(9) };
    insta::assert_json_snapshot!("task_created_by_pipeline", created);
    // Week 3, T2.3: an L3 result held back as the review sample says so;
    // every other result reads as before.
    insta::assert_json_snapshot!(
        "result_submitted_for_review",
        event(
            2,
            EventKind::ResultSubmitted {
                lease: lease_id(1),
                result: json!({ "text": "Release notes" }),
                autonomy: Autonomy::L3,
                worker_version: Some("1.4.0".into()),
                review: true,
            }
        )
    );
    // Change C: cancelling a claimed task names the lease it ends.
    let lease = lease_id(1);
    insta::assert_json_snapshot!(
        "task_cancelled_with_lease",
        event(
            3,
            EventKind::TaskCancelled {
                reason: Some("no longer needed".into()),
                lease: Some(lease),
            }
        )
    );
}

#[test]
fn command_json_is_frozen() {
    insta::assert_json_snapshot!("commands", commands());
    // D8: a submit that attaches transcripts lists them; one that attaches
    // none reads as a week 1 submit (above).
    insta::assert_json_snapshot!(
        "submit_with_transcripts",
        Command::Submit {
            lease: lease_id(1),
            result: json!({ "markdown": "# v1.3" }),
            transcripts: vec![TranscriptId(ulid(500))],
        }
    );
    // Week 3, T2.4: issued by the sweeper only.
    insta::assert_json_snapshot!(
        "expire_transcript",
        Command::ExpireTranscript {
            id: task_id(1),
            transcript: TranscriptId(ulid(500)),
        }
    );
}

fn new_worker() -> NewWorker {
    NewWorker {
        labels: Default::default(),
        id: WorkerId::from(WORKER),
        kind: WorkerKind::Agent,
        owner: "gautier".into(),
        capabilities: vec!["release-notes.draft".into()],
        version: "0.1.0".into(),
    }
}

/// One worker event of every kind.
fn worker_event_kinds() -> Vec<EventKind> {
    vec![
        EventKind::WorkerRegistered {
            worker: new_worker(),
        },
        EventKind::WorkerCapabilitiesChanged {
            capabilities: vec!["release-notes.draft".into(), "changelog.draft".into()],
        },
        EventKind::WorkerDisabled {
            reason: Some("key leaked".into()),
        },
        EventKind::WorkerEnabled,
        EventKind::WorkerVersionChanged {
            from: "0.1.0".into(),
            to: "0.2.0".into(),
        },
        EventKind::WorkerTokenRotated {
            token: TokenId(Ulid::from_parts(1_796_720_400_000, 77)),
        },
        // Week 7: last, so the earlier kinds keep their frozen seq.
        EventKind::WorkerLabelsChanged {
            labels: labels(&[("net", "internal"), ("gpu", "true")]),
            reason: "moved to the GPU box".into(),
        },
    ]
}

fn worker_event(n: u64, kind: EventKind) -> Event {
    let mut event = event(n, kind);
    event.task_id = None;
    event.worker_id = Some(WorkerId::from(WORKER));
    event.actor = Actor::System;
    event
}

#[test]
fn worker_events_round_trip_and_are_frozen() {
    let kinds = worker_event_kinds();
    assert_eq!(kinds.len(), 7, "one snapshot per worker event kind");
    for (n, kind) in kinds.into_iter().enumerate() {
        let event = worker_event(n as u64 + 1, kind);
        round_trip(&event);
        insta::assert_json_snapshot!(event.kind.name(), event);
    }
}

/// Week 6, design decision 16: one policy event of every kind, on the
/// task type's own stream.
#[test]
fn policy_events_round_trip_and_are_frozen() {
    let kinds = vec![
        EventKind::PolicyCreated {
            policy: json!({
                "type": "chore",
                "autonomy": "L0",
                "create": { "kinds": ["human"] },
                "claim": { "kinds": ["human"] },
                "approve": { "kinds": ["human"] },
                "lease_seconds": 600,
                "input_schema": { "type": "object" },
                "transcripts": { "retain_days": 90 },
            }),
            source: Some("policies/chore.yaml".into()),
            reason: None,
            channel: None,
        },
        EventKind::AutonomyChanged {
            from: Autonomy::L0,
            to: Autonomy::L1,
            reason: "every chore approved since week 5".into(),
            channel: "cli".into(),
            evidence: Some(Counts {
                submitted: 12,
                approved: 12,
                ..Counts::default()
            }),
        },
    ];
    for (n, kind) in kinds.into_iter().enumerate() {
        let mut event = event(n as u64 + 1, kind);
        event.task_id = None;
        event.policy = Some("chore".into());
        event.actor = if n == 0 {
            Actor::System
        } else {
            Actor::Human {
                id: "gautier".into(),
                worker: None,
            }
        };
        assert_eq!(event.stream(), magent_core::Stream::Policy);
        round_trip(&event);
        insta::assert_json_snapshot!(event.kind.name(), event);
    }
}

fn labels(pairs: &[(&str, &str)]) -> Labels {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

/// Week 7, design decision 18: a registration with labels carries them in
/// key order; one without reads and writes exactly as before (the
/// `worker_registered` snapshot above is unchanged).
#[test]
fn labels_json_is_frozen() {
    let event = worker_event(
        1,
        EventKind::WorkerRegistered {
            worker: NewWorker {
                labels: labels(&[("os", "linux"), ("gpu", "true"), ("app.unreal", "5.5")]),
                ..new_worker()
            },
        },
    );
    round_trip(&event);
    insta::assert_json_snapshot!("worker_registered_with_labels", event);
    insta::assert_json_snapshot!(
        "change_labels",
        Command::ChangeLabels {
            worker: WorkerId::from(WORKER),
            labels: labels(&[("net", "internal")]),
            reason: "drafts read internal repos".into(),
        }
    );

    // A week 6 registration, with no labels, still reads, and its worker
    // has none.
    let text = r#"{"type":"worker_registered","worker":{"id":"release-notes-agent","kind":"agent","owner":"gautier","capabilities":["release-notes.draft"],"version":"0.1.0"}}"#;
    let kind: EventKind = serde_json::from_str(text).unwrap();
    let EventKind::WorkerRegistered { worker } = &kind else {
        panic!("{kind:?}");
    };
    assert!(worker.labels.is_empty());
    assert_eq!(serde_json::to_string(&kind).unwrap(), text);
    // A projection stored before week 7 has no labels either.
    let old: Worker = serde_json::from_value(json!({
        "id": WORKER, "kind": "agent", "owner": "gautier", "capabilities": [],
        "version": "1", "status": "active", "revision": 1,
    }))
    .unwrap();
    assert!(old.labels.is_empty());
}

/// Week 7, design decision 18: a task's effective requirements are an
/// optional field of `task_created`, each written as text; a task with none
/// reads and writes exactly as before (the `task_created` snapshot above
/// is unchanged). The multi-type claim keeps its own shape.
#[test]
fn requirements_json_is_frozen() {
    let mut task = common::new_task();
    task.requires =
        Selector::parse(["net=internal", "region in (fr, eu)", "gpu", "!spot"]).unwrap();
    let event = event(
        1,
        EventKind::TaskCreated {
            task,
            state: TaskState::Queued,
        },
    );
    round_trip(&event);
    insta::assert_json_snapshot!("task_created_with_requirements", event);
    let claim = Command::Claim {
        target: ClaimTarget::Any {
            task_types: vec!["release-notes.draft".into(), "chore".into()],
        },
    };
    round_trip(&claim);
    insta::assert_json_snapshot!("claim_any", claim);
    let rejected = Rejection::Requirements {
        unmet: vec!["gpu".into()],
    };
    assert_eq!(rejected.rule(), "claim.requirements");
    insta::assert_json_snapshot!("command_rejected_requirements", rejected.to_event(&claim));

    // A week 6 task_created, with no requirements, still reads and writes
    // back the same JSON, and its task requires nothing.
    let text = r#"{"type":"task_created","task":{"task_type":"chore","title":"t","inputs":{},"deps":[],"parent":null,"priority":0,"source":{"system":"cli"},"idempotency_key":null},"state":"queued"}"#;
    let kind: EventKind = serde_json::from_str(text).unwrap();
    let EventKind::TaskCreated { task, .. } = &kind else {
        panic!("{kind:?}");
    };
    assert!(task.requires.is_empty());
    assert_eq!(serde_json::to_string(&kind).unwrap(), text);
    // A bad requirement is refused when read, naming it.
    let err = serde_json::from_value::<NewTask>(json!({
        "task_type": "chore", "title": "t", "source": { "system": "cli" },
        "requires": ["gpu=="],
    }))
    .unwrap_err();
    assert!(err.to_string().contains("gpu=="), "{err}");
}

#[test]
fn workers_round_trip() {
    for kind in WorkerKind::ALL {
        round_trip(&kind);
        assert_eq!(serde_json::to_value(kind).unwrap(), json!(kind.as_str()));
    }
    round_trip(&new_worker());
    round_trip(&Worker {
        labels: Default::default(),
        id: WorkerId::from(WORKER),
        kind: WorkerKind::Copilot,
        owner: "gautier".into(),
        capabilities: vec![],
        version: "1".into(),
        status: WorkerStatus::Disabled,
        revision: 4,
    });
}

#[test]
fn actor_json_is_frozen() {
    insta::assert_json_snapshot!("actors", actors());
}

/// Schema 1 still: a week 1 event, with no `worker_id` and a human with no
/// `worker`, reads back unchanged, and writes back the same JSON.
#[test]
fn week_1_events_still_read() {
    let text = r#"{"seq":6,"id":"01M9BJPQ5Z0000000000000000","task_id":"01M9BJPPYZTW1ZWFMWRTNX5MCZ","version":2,"at":"2026-12-08T19:39:49Z","actor":{"kind":"human","id":"gautier"},"schema":1,"kind":{"type":"comment_added","body":"first comment"}}"#;
    let event: Event = serde_json::from_str(text).unwrap();
    assert_eq!(event.worker_id, None);
    assert_eq!(event.actor, Actor::human("gautier"));
    assert_eq!(event.schema, EVENT_SCHEMA_VERSION);
    let again: serde_json::Value = serde_json::to_value(&event).unwrap();
    let original: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(again, original);
}

/// Week 6 day 2: a type a person created carries the reason and the
/// channel, and the policy commands keep their shape.
#[test]
fn a_person_created_type_and_the_policy_commands_are_frozen() {
    let mut event = event(
        1,
        EventKind::PolicyCreated {
            policy: json!({
                "type": "triage",
                "description": "Sort incoming bugs",
                "autonomy": "L0",
                "create": { "kinds": ["human"] },
                "claim": { "kinds": ["human"] },
                "approve": { "kinds": ["human"] },
                "lease_seconds": 600,
                "input_schema": { "type": "object" },
                "transcripts": { "retain_days": 90 },
            }),
            source: None,
            reason: Some("we triage every Monday".into()),
            channel: Some("ui".into()),
        },
    );
    event.task_id = None;
    event.policy = Some("triage".into());
    event.actor = Actor::Human {
        id: "gautier".into(),
        worker: Some("gautier-cli".into()),
    };
    round_trip(&event);
    insta::assert_json_snapshot!("policy_created_by_person", event);

    let commands = vec![
        Command::CreateTaskType {
            new: magent_core::NewTaskType {
                name: "triage".into(),
                description: Some("Sort incoming bugs".into()),
                autonomy: Autonomy::L0,
                input_schema: None,
                output_schema: Some(json!({ "type": "object" })),
            },
            reason: "we triage every Monday".into(),
            channel: "ui".into(),
        },
        Command::SetRung {
            task_type: "chore".into(),
            to: Autonomy::L1,
            reason: "every chore approved since week 5".into(),
            channel: "mcp".into(),
            expected_revision: Some(1),
        },
    ];
    for cmd in &commands {
        round_trip(cmd);
        assert!(cmd.is_policy());
        assert_eq!(cmd.task_id(), None);
    }
    insta::assert_json_snapshot!("policy_commands", commands);
}

/// Week 7, design decision 19: a pool's events are frozen on the pool's own
/// stream, and so is the command that changes one.
#[test]
fn pool_events_and_the_pool_command_are_frozen() {
    let pool = json!({
        "pool": "drafters",
        "provider": "docker",
        "start": { "image": "ghcr.io/asosunag/magent-demo:1.3.0" },
        "worker": {
            "kind": "agent",
            "owner": "gautier",
            "capabilities": ["release-notes.draft"],
            "labels": { "model": "opus", "net": "internal" },
        },
        "scale": {
            "min": 0, "max": 3, "tasks_per_worker": 1,
            "idle_seconds": 300, "cooldown_seconds": 30,
        },
    });
    let mut changed = pool.clone();
    changed["scale"]["max"] = json!(5);
    let kinds = vec![
        EventKind::PoolCreated {
            pool,
            source: Some("pools/drafters.yaml".into()),
        },
        EventKind::PoolChanged {
            pool: changed,
            reason: "release week".into(),
            channel: "mcp".into(),
        },
    ];
    for (n, kind) in kinds.into_iter().enumerate() {
        let mut event = event(n as u64 + 1, kind);
        event.task_id = None;
        event.pool = Some("drafters".into());
        event.actor = if n == 0 {
            Actor::System
        } else {
            Actor::Human {
                id: "gautier".into(),
                worker: Some("gautier-copilot".into()),
            }
        };
        assert_eq!(event.stream(), magent_core::Stream::Pool);
        round_trip(&event);
        insta::assert_json_snapshot!(event.kind.name(), event);
    }

    let command = Command::ChangePool {
        pool: "drafters".into(),
        changes: json!({ "scale": { "max": 5 } }),
        reason: "release week".into(),
        channel: "cli".into(),
        expected_revision: Some(1),
    };
    assert_eq!(command.name(), "pool.change");
    assert!(command.is_pool() && !command.is_policy() && !command.is_registry());
    round_trip(&command);
    insta::assert_json_snapshot!("pool_command", command);
}

#[test]
fn the_scalers_event_actor_and_commands_are_frozen() {
    let mut event = event(
        0,
        EventKind::PoolScaled {
            from: 0,
            to: 2,
            queued: 2,
            wanted: 2,
        },
    );
    event.task_id = None;
    event.version = None;
    event.pool = Some("drafters".into());
    event.actor = Actor::Scaler {
        name: "scaler".into(),
    };
    assert_eq!(event.stream(), magent_core::Stream::Pool);
    assert!(!event.kind.bumps_version(), "a scale step changes no pool");
    assert_eq!(event.actor.kind().as_str(), "scaler");
    round_trip(&event);
    insta::assert_json_snapshot!("pool_scaled", event);

    let commands = vec![
        Command::StartSlot {
            pool: "drafters".into(),
            slot: 1,
        },
        Command::StopSlot {
            pool: "drafters".into(),
            slot: 1,
            reason: "idle for 300s".into(),
        },
        Command::RecordScale {
            pool: "drafters".into(),
            from: 0,
            to: 2,
            queued: 2,
            wanted: 2,
        },
    ];
    let names: Vec<&str> = commands.iter().map(Command::name).collect();
    assert_eq!(names, ["pool.slot_start", "pool.slot_stop", "pool.scale"]);
    for command in &commands {
        assert!(command.is_scaler() && command.is_pool());
        assert!(!command.is_registry() && !command.is_policy());
        assert_eq!(command.pool_name(), Some("drafters"));
        round_trip(command);
    }
    insta::assert_json_snapshot!("scaler_commands", commands);
}

/// Week 7, day 6: a type's concurrency limit, the scaler's records of the
/// limit that binds a pool, and the commands behind them.
#[test]
fn the_limits_events_and_commands_are_frozen() {
    let mut changed = event(
        2,
        EventKind::MaxConcurrentChanged {
            from: None,
            to: Some(2),
            reason: "the GitHub API rate limit".into(),
            channel: "cli".into(),
        },
    );
    changed.task_id = None;
    changed.policy = Some("release-notes.collect".into());
    changed.actor = Actor::Human {
        id: "gautier".into(),
        worker: None,
    };
    assert_eq!(changed.stream(), magent_core::Stream::Policy);
    assert!(changed.kind.bumps_version());
    round_trip(&changed);
    insta::assert_json_snapshot!("max_concurrent_changed", changed);

    let records = vec![
        EventKind::PoolCapped {
            limit: "provider".into(),
            asked: 3,
            size: 1,
        },
        EventKind::PoolUncapped {
            limit: "provider".into(),
        },
    ];
    for kind in records {
        let mut event = event(0, kind);
        event.task_id = None;
        event.version = None;
        event.pool = Some("drafters".into());
        event.actor = Actor::Scaler {
            name: "scaler".into(),
        };
        assert_eq!(event.stream(), magent_core::Stream::Pool);
        assert!(!event.kind.bumps_version(), "a record changes no pool");
        round_trip(&event);
        insta::assert_json_snapshot!(event.kind.name(), event);
    }

    let report = Command::ReportCapacity {
        pool: "drafters".into(),
        running: 1,
        fits: 2,
    };
    assert_eq!(report.name(), "pool.capacity");
    assert!(report.is_scaler() && report.is_pool());
    round_trip(&report);
    let limit = Command::SetMaxConcurrent {
        task_type: "release-notes.collect".into(),
        max: Some(2),
        reason: "the GitHub API rate limit".into(),
        channel: "cli".into(),
        expected_revision: Some(1),
    };
    assert_eq!(limit.name(), "policy.max_concurrent");
    assert!(limit.is_policy() && !limit.is_pool());
    round_trip(&limit);
    insta::assert_json_snapshot!("limits_commands", vec![report, limit]);

    let refusal = Rejection::Concurrency {
        task_type: "release-notes.collect".into(),
        max: 2,
    };
    assert_eq!(refusal.rule(), "claim.max_concurrent");
}

/// Week 7, day 6: `max_concurrent_changed` sets or takes away the type's
/// `claim.max_concurrent`, starting from the limit on record.
#[test]
fn a_max_concurrent_change_folds_into_the_claim_rule() {
    use magent_core::{PolicyRecord, apply_policy};
    let record = PolicyRecord {
        task_type: "chore".into(),
        autonomy: Autonomy::L0,
        policy: json!({ "type": "chore", "autonomy": "L0", "claim": { "kinds": ["human"] } }),
        revision: 1,
    };
    let change = |from: Option<u32>, to: Option<u32>, version: u64| {
        let mut event = event(
            version,
            EventKind::MaxConcurrentChanged {
                from,
                to,
                reason: "rate limit".into(),
                channel: "cli".into(),
            },
        );
        event.task_id = None;
        event.policy = Some("chore".into());
        event.version = Some(version);
        event
    };
    let set = apply_policy(Some(record.clone()), &change(None, Some(2), 2))
        .unwrap()
        .unwrap();
    assert_eq!(set.policy["claim"]["max_concurrent"], 2);
    assert_eq!(set.revision, 2);
    let cleared = apply_policy(Some(set.clone()), &change(Some(2), None, 3))
        .unwrap()
        .unwrap();
    assert!(cleared.policy["claim"].get("max_concurrent").is_none());
    assert_eq!(cleared.policy["claim"], record.policy["claim"]);
    // From a limit the record does not hold, to the same, or to 0: refused.
    assert!(apply_policy(Some(set.clone()), &change(Some(3), Some(4), 3)).is_err());
    assert!(apply_policy(Some(set.clone()), &change(Some(2), Some(2), 3)).is_err());
    assert!(apply_policy(Some(set), &change(Some(2), Some(0), 3)).is_err());
}

/// Week 7, day 7: copilot mode's events and commands keep their JSON, and
/// every claim before it reads back with no copilot.
#[test]
fn the_copilot_events_and_commands_are_frozen() {
    let lease = lease_id(1);
    let kinds = vec![
        EventKind::CopilotRequested,
        EventKind::CopilotRequestCancelled {
            reason: Some("I'll do it myself".into()),
        },
        EventKind::TaskClaimed {
            worker: WorkerId::from("unreal-1"),
            lease,
            expires_at: T0 + Duration::seconds(LEASE_SECONDS),
            worker_version: Some("1.4.0".into()),
            copilot: Some("gautier".into()),
        },
    ];
    let names = [
        "copilot_requested",
        "copilot_request_cancelled",
        "task_claimed_as_copilot",
    ];
    for (n, (kind, name)) in kinds.into_iter().zip(names).enumerate() {
        let mut event = event(n as u64 + 2, kind);
        // The worker claims; the event names the person it works for.
        if let EventKind::TaskClaimed { worker, .. } = &event.kind {
            event.actor = Actor::Agent {
                worker: worker.clone(),
                version: "1.4.0".into(),
            };
        }
        assert_eq!(event.stream(), magent_core::Stream::Task);
        assert!(event.kind.bumps_version());
        round_trip(&event);
        insta::assert_json_snapshot!(name, event);
    }
    let before: EventKind = serde_json::from_value(json!({
        "type": "task_claimed",
        "worker": WORKER,
        "lease": lease,
        "expires_at": "2026-12-01T09:00:00Z",
    }))
    .unwrap();
    assert!(matches!(
        before,
        EventKind::TaskClaimed { copilot: None, .. }
    ));

    let commands = vec![
        Command::RequestCopilot { id: task_id(1) },
        Command::CancelCopilotRequest {
            id: task_id(1),
            reason: None,
        },
        Command::Claim {
            target: ClaimTarget::Copilot { id: task_id(1) },
        },
    ];
    let names: Vec<&str> = commands.iter().map(Command::name).collect();
    assert_eq!(
        names,
        ["task.copilot_request", "task.copilot_cancel", "claim"]
    );
    for command in &commands {
        assert_eq!(command.task_id(), Some(task_id(1)));
        round_trip(command);
    }
    insta::assert_json_snapshot!("copilot_commands", commands);

    let rules: Vec<&str> = [
        Rejection::CopilotHeld {
            person: "gautier".into(),
        },
        Rejection::NoCopilotRequest,
        Rejection::CopilotPersonSubmits {
            person: "gautier".into(),
        },
    ]
    .iter()
    .map(Rejection::rule)
    .collect();
    assert_eq!(
        rules,
        [
            "claim.copilot_requested",
            "copilot.no_request",
            "copilot.person_submits"
        ]
    );
}
