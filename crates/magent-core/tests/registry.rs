//! Week 2 T2.1 to T2.3: `decide_worker` for the registry commands, the
//! principal match change B uses, and the worker version on claims and
//! results.

mod common;

use common::*;
use magent_core::{
    Actor, ClaimTarget, Command, EventKind, NewWorker, Rejection, TaskState, TokenId, Worker,
    WorkerId, WorkerKind, WorkerStatus, decide, decide_worker,
};
use serde_json::json;

fn token() -> TokenId {
    TokenId(ulid(77))
}

fn new_worker(id: &str) -> NewWorker {
    NewWorker {
        id: WorkerId::from(id),
        kind: WorkerKind::Agent,
        owner: "gautier".to_owned(),
        capabilities: vec!["release-notes.draft".to_owned()],
        version: "1.0.0".to_owned(),
    }
}

fn registered(status: WorkerStatus) -> Worker {
    let new = new_worker(WORKER);
    Worker {
        id: new.id,
        kind: new.kind,
        owner: new.owner,
        capabilities: new.capabilities,
        version: new.version,
        status,
        revision: 2,
    }
}

#[test]
fn register_issues_the_first_token() {
    let new = new_worker(WORKER);
    let kinds = decide_worker(&Command::RegisterWorker(new.clone()), None, token()).unwrap();
    assert_eq!(
        kinds,
        vec![
            EventKind::WorkerRegistered { worker: new },
            EventKind::WorkerTokenRotated { token: token() },
        ]
    );
}

#[test]
fn register_refuses_a_taken_id_and_bad_records() {
    let active = registered(WorkerStatus::Active);
    let cmd = Command::RegisterWorker(new_worker(WORKER));
    assert_eq!(
        decide_worker(&cmd, Some(&active), token()),
        Err(Rejection::AlreadyExists)
    );

    let bad = [
        NewWorker {
            id: WorkerId::from("has space"),
            ..new_worker(WORKER)
        },
        NewWorker {
            id: WorkerId::from(""),
            ..new_worker(WORKER)
        },
        NewWorker {
            owner: " ".to_owned(),
            ..new_worker(WORKER)
        },
        NewWorker {
            kind: WorkerKind::Human,
            owner: "admin".to_owned(),
            ..new_worker(WORKER)
        },
        NewWorker {
            version: String::new(),
            ..new_worker(WORKER)
        },
        NewWorker {
            capabilities: vec!["a".to_owned(), "a".to_owned()],
            ..new_worker(WORKER)
        },
    ];
    for new in bad {
        let err = decide_worker(&Command::RegisterWorker(new.clone()), None, token())
            .expect_err(&format!("{new:?} must be refused"));
        assert_eq!(err.rule(), "invalid_input", "{new:?}");
    }
}

#[test]
fn disable_enable_and_rotate_follow_the_status() {
    let active = registered(WorkerStatus::Active);
    let disabled = registered(WorkerStatus::Disabled);
    let id = WorkerId::from(WORKER);
    let disable = Command::DisableWorker {
        worker: id.clone(),
        reason: Some("rotating keys".to_owned()),
    };
    let enable = Command::EnableWorker { worker: id.clone() };
    let rotate = Command::RotateToken { worker: id.clone() };

    assert_eq!(
        decide_worker(&disable, Some(&active), token()).unwrap(),
        vec![EventKind::WorkerDisabled {
            reason: Some("rotating keys".to_owned())
        }]
    );
    assert_eq!(
        decide_worker(&enable, Some(&disabled), token()).unwrap(),
        vec![EventKind::WorkerEnabled]
    );
    assert_eq!(
        decide_worker(&rotate, Some(&active), token()).unwrap(),
        vec![EventKind::WorkerTokenRotated { token: token() }]
    );

    for (cmd, worker) in [
        (&disable, &disabled),
        (&enable, &active),
        (&rotate, &disabled),
    ] {
        let err = decide_worker(cmd, Some(worker), token()).unwrap_err();
        assert_eq!(err.rule(), "invalid_state", "{cmd:?}");
        assert!(matches!(err, Rejection::WorkerState { .. }));
    }
    for cmd in [&disable, &enable, &rotate] {
        assert_eq!(
            decide_worker(cmd, None, token()),
            Err(Rejection::WorkerNotFound)
        );
    }
    assert_eq!(Rejection::WorkerNotFound.rule(), "worker_not_found");
}

#[test]
fn capabilities_must_change_and_be_valid() {
    let active = registered(WorkerStatus::Active);
    let change = |capabilities: &[&str]| Command::ChangeCapabilities {
        worker: WorkerId::from(WORKER),
        capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
    };
    assert_eq!(
        decide_worker(
            &change(&["release-notes.draft", "triage"]),
            Some(&active),
            token()
        )
        .unwrap(),
        vec![EventKind::WorkerCapabilitiesChanged {
            capabilities: vec!["release-notes.draft".to_owned(), "triage".to_owned()]
        }]
    );
    // No capabilities is allowed: a connector or a person may need none.
    assert!(decide_worker(&change(&[]), Some(&active), token()).is_ok());
    for same_or_bad in [&["release-notes.draft"][..], &["x", "x"], &[" "]] {
        let err = decide_worker(&change(same_or_bad), Some(&active), token()).unwrap_err();
        assert_eq!(err.rule(), "invalid_input", "{same_or_bad:?}");
    }
}

#[test]
fn decide_leaves_registry_commands_to_decide_worker() {
    let b = board_in(TaskState::Queued);
    let err = decide(
        &Command::EnableWorker {
            worker: WorkerId::from(WORKER),
        },
        Some(b.task()),
        &b.ctx(Actor::System),
    )
    .unwrap_err();
    assert_eq!(err.rule(), "invalid_input");
}

/// Change B matches the creator as a principal, not as an exact actor.
#[test]
fn the_same_principal_survives_versions_and_worker_records() {
    let person = Actor::human("gautier");
    let through_cli = Actor::Human {
        id: "gautier".to_owned(),
        worker: Some(WorkerId::from("gautier-cli")),
    };
    assert!(person.same_principal(&through_cli));
    assert!(through_cli.same_principal(&person));
    assert!(!person.same_principal(&Actor::human("someone-else")));

    let v1 = agent(WORKER);
    let v2 = Actor::Agent {
        worker: WorkerId::from(WORKER),
        version: "2.0.0".to_owned(),
    };
    assert!(v1.same_principal(&v2));
    assert!(!v1.same_principal(&agent("another-agent")));
    // A person and an agent are never the same principal, even by name.
    assert!(!Actor::human(WORKER).same_principal(&v1));
    assert!(Actor::System.same_principal(&Actor::System));
}

/// T2.3: claims and results record the worker's version from the context.
#[test]
fn claims_and_results_record_the_worker_version() {
    let mut b = board_in(TaskState::Queued);
    let mut ctx = b.ctx(agent(WORKER));
    ctx.worker_version = Some("1.4.0".to_owned());
    let kinds = b
        .run_with(
            Command::Claim {
                target: ClaimTarget::Task { id: b.id },
            },
            ctx,
        )
        .unwrap();
    assert!(matches!(
        &kinds[..],
        [EventKind::TaskClaimed { worker_version: Some(v), .. }] if v == "1.4.0"
    ));
    let lease = b.lease_id();
    let mut ctx = b.ctx(agent(WORKER));
    ctx.worker_version = Some("1.4.0".to_owned());
    let kinds = b
        .run_with(
            Command::Submit {
                lease,
                result: json!({"markdown": "# v1.4"}),
                transcripts: Vec::new(),
            },
            ctx,
        )
        .unwrap();
    assert!(matches!(
        &kinds[..],
        [EventKind::ResultSubmitted { worker_version: Some(v), .. }] if v == "1.4.0"
    ));
}
