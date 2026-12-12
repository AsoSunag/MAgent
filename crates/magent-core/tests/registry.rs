//! Week 2 T2.1 to T2.3: `decide_worker` for the registry commands, the
//! principal match change B uses, and the worker version on claims and
//! results.

mod common;

use common::*;
use magent_core::{
    Actor, ClaimTarget, Command, Event, EventKind, Labels, NewWorker, Rejection, TaskState,
    TokenId, Worker, WorkerId, WorkerKind, WorkerStatus, apply_worker, decide, decide_worker,
    parse_label,
};
use serde_json::json;

fn token() -> TokenId {
    TokenId(ulid(77))
}

fn new_worker(id: &str) -> NewWorker {
    NewWorker {
        labels: Default::default(),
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
        labels: Default::default(),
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
        NewWorker {
            labels: labels(&[("gpu", "")]),
            ..new_worker(WORKER)
        },
        NewWorker {
            labels: labels(&[("has space", "true")]),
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

fn labels(pairs: &[(&str, &str)]) -> Labels {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

/// Week 7, design decision 18: labels are replaced whole, with a reason,
/// and only by a change that changes them.
#[test]
fn labels_must_change_be_valid_and_say_why() {
    let active = registered(WorkerStatus::Active);
    let change = |pairs: &[(&str, &str)], reason: &str| Command::ChangeLabels {
        worker: WorkerId::from(WORKER),
        labels: labels(pairs),
        reason: reason.to_owned(),
    };
    assert_eq!(
        decide_worker(
            &change(&[("gpu", "true"), ("net", "internal")], "new GPU box"),
            Some(&active),
            token()
        )
        .unwrap(),
        vec![EventKind::WorkerLabelsChanged {
            labels: labels(&[("gpu", "true"), ("net", "internal")]),
            reason: "new GPU box".to_owned(),
        }]
    );
    // A disabled worker's labels can change: they say what it is, not
    // whether it works.
    let disabled = registered(WorkerStatus::Disabled);
    assert!(decide_worker(&change(&[("gpu", "true")], "why"), Some(&disabled), token()).is_ok());

    let refused = [
        // Unchanged: the worker has no labels.
        change(&[], "nothing"),
        change(&[("gpu", "true")], " "),
        change(&[("gpu", "")], "empty value"),
        change(&[("-gpu", "true")], "key starts with a dash"),
        change(&[("gpu/", "true")], "key ends with a slash"),
        change(&[("gpu", "a b")], "space in value"),
        change(&[(&"k".repeat(64), "v")], "key too long"),
        change(&[("k", &"v".repeat(64))], "value too long"),
    ];
    for cmd in &refused {
        let err = decide_worker(cmd, Some(&active), token()).unwrap_err();
        assert_eq!(err.rule(), "invalid_input", "{cmd:?}");
    }
    let many: Vec<(String, String)> = (0..33).map(|n| (format!("k{n}"), "v".into())).collect();
    let too_many = Command::ChangeLabels {
        worker: WorkerId::from(WORKER),
        labels: many.into_iter().collect(),
        reason: "too many".into(),
    };
    assert_eq!(
        decide_worker(&too_many, Some(&active), token())
            .unwrap_err()
            .rule(),
        "invalid_input"
    );
    assert_eq!(
        decide_worker(&change(&[("gpu", "true")], "why"), None, token()),
        Err(Rejection::WorkerNotFound)
    );
    assert_eq!(change(&[], "x").name(), "worker.labels");
}

/// The worker's labels are the fold of its registration and its label
/// changes; an empty change clears them.
#[test]
fn apply_worker_folds_labels() {
    let new = NewWorker {
        labels: labels(&[("os", "linux")]),
        ..new_worker(WORKER)
    };
    let at = |n: u64, kind: EventKind| Event {
        seq: n as i64,
        id: ulid(u128::from(n)),
        task_id: None,
        worker_id: Some(WorkerId::from(WORKER)),
        policy: None,
        pool: None,
        version: Some(n),
        at: T0,
        actor: Actor::human("admin"),
        schema: magent_core::EVENT_SCHEMA_VERSION,
        kind,
    };
    let w = apply_worker(None, &at(1, EventKind::WorkerRegistered { worker: new }))
        .unwrap()
        .unwrap();
    assert_eq!(w.labels, labels(&[("os", "linux")]));
    let w = apply_worker(
        Some(w),
        &at(
            2,
            EventKind::WorkerLabelsChanged {
                labels: labels(&[("gpu", "true"), ("os", "linux")]),
                reason: "GPU added".into(),
            },
        ),
    )
    .unwrap()
    .unwrap();
    assert_eq!(w.labels, labels(&[("gpu", "true"), ("os", "linux")]));
    assert_eq!(w.revision, 2);
    let w = apply_worker(
        Some(w),
        &at(
            3,
            EventKind::WorkerLabelsChanged {
                labels: Labels::new(),
                reason: "repurposed".into(),
            },
        ),
    )
    .unwrap()
    .unwrap();
    assert!(w.labels.is_empty());
}

#[test]
fn parse_label_takes_key_equals_value() {
    assert_eq!(
        parse_label("gpu=true"),
        Ok(("gpu".to_owned(), "true".to_owned()))
    );
    assert_eq!(
        parse_label("app.unreal=5.5"),
        Ok(("app.unreal".to_owned(), "5.5".to_owned()))
    );
    assert_eq!(
        parse_label("example.com/zone=eu-west-1"),
        Ok(("example.com/zone".to_owned(), "eu-west-1".to_owned()))
    );
    for bad in ["gpu", "=true", "gpu=", "gpu=a=b", "g pu=true"] {
        assert!(parse_label(bad).is_err(), "{bad}");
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
