//! T3.2: `authorize` checks the actor kind, the worker both ways, and the
//! inputs and results against their schemas.

use magent_core::{
    Actor, ClaimTarget, Command, EventKind, LeaseId, NewTask, Source, Task, TaskId, TaskPatch,
    TaskState, Worker, WorkerId, WorkerKind, WorkerStatus,
};
use magent_policy::{Decision, Denial, DenyRule, Policy, Scope, authorize, check_scope};
use serde_json::{Value, json};
use ulid::Ulid;

const NOTES: &str = r#"
type: notes
autonomy: L2
create:
  kinds: [human, pipeline]
claim:
  kinds: [agent]
  workers: [listed-capable, listed-incapable]
lease_seconds: 60
input_schema:
  type: object
  required: [range]
  properties:
    range: { type: string }
output_schema:
  type: object
  required: [markdown]
"#;

fn policy() -> Policy {
    Policy::from_yaml(NOTES).expect("test policy loads")
}

fn worker(id: &str, capabilities: &[&str]) -> Worker {
    Worker {
        id: WorkerId::from(id),
        kind: WorkerKind::Agent,
        owner: "test".to_owned(),
        capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
        version: "1".to_owned(),
        status: WorkerStatus::Active,
        revision: 1,
    }
}

fn agent(worker: &Worker) -> Actor {
    Actor::Agent {
        worker: worker.id.clone(),
        version: worker.version.clone(),
    }
}

fn human() -> Actor {
    Actor::human("gautier")
}

fn task(state: TaskState) -> Task {
    Task {
        id: TaskId(Ulid::from_parts(1, 1)),
        task_type: "notes".to_owned(),
        title: "Notes".to_owned(),
        inputs: json!({"range": "v1..v2"}),
        deps: vec![],
        parent: None,
        state,
        priority: 0,
        source: Source::system("cli"),
        idempotency_key: None,
        created_by: human(),
        holder: None,
        version: 1,
    }
}

fn create(inputs: Value) -> Command {
    Command::Create(NewTask {
        task_type: "notes".to_owned(),
        title: "Notes".to_owned(),
        inputs,
        deps: vec![],
        parent: None,
        priority: 0,
        source: Source::system("cli"),
        idempotency_key: None,
    })
}

fn claim(task: &Task) -> Command {
    Command::Claim {
        target: ClaimTarget::Task { id: task.id },
    }
}

fn lease() -> LeaseId {
    LeaseId(Ulid::from_parts(2, 2))
}

#[track_caller]
fn denied(decision: Decision, rule: DenyRule) -> Denial {
    match decision {
        Decision::Deny(denial) if denial.rule == rule => denial,
        other => panic!("expected a {rule:?} denial, got {other:?}"),
    }
}

/// D3: a claim checks the worker's capabilities and the type's claim rule.
/// Four cases: the policy lists the worker or not, the worker lists the type
/// or not. Only both together allow the claim.
#[test]
fn claim_checks_worker_and_type() {
    let policy = policy();
    let task = task(TaskState::Queued);
    let cases = [
        (worker("listed-capable", &["notes"]), None),
        (
            worker("listed-incapable", &["other"]),
            Some(DenyRule::WorkerLacksCapability),
        ),
        (
            worker("unlisted-capable", &["notes"]),
            Some(DenyRule::WorkerNotInPolicy),
        ),
        (
            worker("unlisted-incapable", &[]),
            Some(DenyRule::WorkerNotInPolicy),
        ),
    ];
    for (worker, refusal) in cases {
        let decision = authorize(
            &claim(&task),
            &agent(&worker),
            Some(&task),
            &policy,
            Some(&worker),
        );
        match refusal {
            None => assert_eq!(decision, Decision::Allow, "{}", worker.id),
            Some(rule) => {
                let denial = denied(decision, rule);
                assert!(
                    denial.reason.contains(worker.id.as_str()),
                    "{}",
                    denial.reason
                );
            }
        }
    }
}

#[test]
fn a_policy_without_a_worker_list_allows_any_capable_worker() {
    let open =
        Policy::from_yaml(&NOTES.replace("  workers: [listed-capable, listed-incapable]\n", ""))
            .unwrap();
    let task = task(TaskState::Queued);
    let capable = worker("anyone", &["notes"]);
    let decision = authorize(
        &claim(&task),
        &agent(&capable),
        Some(&task),
        &open,
        Some(&capable),
    );
    assert_eq!(decision, Decision::Allow);

    let incapable = worker("anyone-else", &["other"]);
    let decision = authorize(
        &claim(&task),
        &agent(&incapable),
        Some(&task),
        &open,
        Some(&incapable),
    );
    denied(decision, DenyRule::WorkerLacksCapability);
}

#[test]
fn only_the_claim_kinds_may_claim() {
    let policy = policy();
    let task = task(TaskState::Queued);
    let denial = denied(
        authorize(&claim(&task), &human(), Some(&task), &policy, None),
        DenyRule::ActorKind,
    );
    assert_eq!(denial.reason, "human actors cannot claim notes tasks");
}

#[test]
fn an_agent_needs_a_registered_active_worker() {
    let policy = policy();
    let task = task(TaskState::Queued);
    let known = worker("listed-capable", &["notes"]);

    // No worker row at all, or the row of a different worker.
    denied(
        authorize(&claim(&task), &agent(&known), Some(&task), &policy, None),
        DenyRule::UnknownWorker,
    );
    let other = worker("listed-incapable", &["notes"]);
    denied(
        authorize(
            &claim(&task),
            &agent(&known),
            Some(&task),
            &policy,
            Some(&other),
        ),
        DenyRule::UnknownWorker,
    );

    // Disabled: refused for every command, comments too. That includes the
    // lease commands, so a disabled worker cannot even release its lease:
    // it runs out and the task goes back to the queue.
    let disabled = Worker {
        status: WorkerStatus::Disabled,
        ..known.clone()
    };
    for command in [
        claim(&task),
        Command::Comment {
            id: task.id,
            body: "hi".to_owned(),
        },
        Command::Heartbeat { lease: lease() },
        Command::Release { lease: lease() },
        Command::Submit {
            lease: lease(),
            result: json!({"markdown": "x"}),
        },
    ] {
        denied(
            authorize(
                &command,
                &agent(&known),
                Some(&task),
                &policy,
                Some(&disabled),
            ),
            DenyRule::WorkerDisabled,
        );
    }
}

#[test]
fn create_checks_the_kind_and_the_inputs() {
    let policy = policy();
    let ok = create(json!({"range": "v1..v2"}));
    assert_eq!(
        authorize(&ok, &human(), None, &policy, None),
        Decision::Allow
    );
    let pipeline = Actor::Pipeline {
        task: TaskId(Ulid::from_parts(9, 9)),
    };
    assert_eq!(
        authorize(&ok, &pipeline, None, &policy, None),
        Decision::Allow
    );

    let connector = Actor::Connector {
        name: "github".to_owned(),
    };
    denied(
        authorize(&ok, &connector, None, &policy, None),
        DenyRule::ActorKind,
    );

    let denial = denied(
        authorize(&create(json!({"range": 7})), &human(), None, &policy, None),
        DenyRule::InputSchema,
    );
    assert!(denial.reason.contains("/range"), "{}", denial.reason);
    assert!(denial.rule.is_invalid_input());
}

#[test]
fn update_and_cancel_follow_the_create_rule() {
    let policy = policy();
    let task = task(TaskState::Queued);
    let worker = worker("listed-capable", &["notes"]);
    let patch = |inputs: Option<Value>| Command::Update {
        id: task.id,
        expected_version: 1,
        patch: TaskPatch {
            inputs,
            ..TaskPatch::default()
        },
    };
    let cancel = Command::Cancel {
        id: task.id,
        reason: None,
    };

    for command in [patch(None), cancel.clone()] {
        assert_eq!(
            authorize(&command, &human(), Some(&task), &policy, None),
            Decision::Allow
        );
        denied(
            authorize(
                &command,
                &agent(&worker),
                Some(&task),
                &policy,
                Some(&worker),
            ),
            DenyRule::ActorKind,
        );
    }
    // New inputs are checked like a create's.
    denied(
        authorize(
            &patch(Some(json!({}))),
            &human(),
            Some(&task),
            &policy,
            None,
        ),
        DenyRule::InputSchema,
    );
}

#[test]
fn anyone_known_may_comment() {
    let policy = policy();
    let task = task(TaskState::Claimed);
    let comment = Command::Comment {
        id: task.id,
        body: "looks good".to_owned(),
    };
    let worker = worker("unlisted-incapable", &[]);
    assert_eq!(
        authorize(&comment, &human(), Some(&task), &policy, None),
        Decision::Allow
    );
    assert_eq!(
        authorize(
            &comment,
            &agent(&worker),
            Some(&task),
            &policy,
            Some(&worker)
        ),
        Decision::Allow
    );
}

#[test]
fn submit_checks_the_output_schema() {
    let policy = policy();
    let task = task(TaskState::InProgress);
    let worker = worker("listed-capable", &["notes"]);
    let submit = |result: Value| Command::Submit {
        lease: lease(),
        result,
    };
    assert_eq!(
        authorize(
            &submit(json!({"markdown": "# Notes"})),
            &agent(&worker),
            Some(&task),
            &policy,
            Some(&worker)
        ),
        Decision::Allow
    );
    let denial = denied(
        authorize(
            &submit(json!({"text": "x"})),
            &agent(&worker),
            Some(&task),
            &policy,
            Some(&worker),
        ),
        DenyRule::OutputSchema,
    );
    assert!(denial.reason.contains("markdown"), "{}", denial.reason);
}

#[test]
fn only_the_system_expires_leases() {
    let policy = policy();
    let task = task(TaskState::Claimed);
    let expire = Command::ExpireLease { lease: lease() };
    assert_eq!(
        authorize(&expire, &Actor::System, Some(&task), &policy, None),
        Decision::Allow
    );
    denied(
        authorize(&expire, &human(), Some(&task), &policy, None),
        DenyRule::ActorKind,
    );
}

#[test]
fn a_policy_for_another_type_refuses() {
    let other = Policy::from_yaml(&NOTES.replace("type: notes", "type: other")).unwrap();
    let task = task(TaskState::Queued);
    let cancel = Command::Cancel {
        id: task.id,
        reason: None,
    };
    denied(
        authorize(&cancel, &human(), Some(&task), &other, None),
        DenyRule::UnknownTaskType,
    );
}

#[test]
fn a_denial_records_as_command_rejected() {
    let command = create(json!({}));
    let denial = Denial::unknown_task_type("nope");
    match denial.to_event(&command) {
        EventKind::CommandRejected {
            command: recorded,
            rule,
            reason,
        } => {
            assert_eq!(recorded, command);
            assert_eq!(rule, "policy.unknown_task_type");
            assert_eq!(reason, r#"no policy for task type "nope""#);
        }
        other => panic!("{other:?}"),
    }
}

/// Week 2 T1.3: a connector token may only create, change, cancel and
/// comment; the admin and worker scopes cover every task command.
#[test]
fn the_scope_comes_before_the_policy() {
    let task = task(TaskState::Queued);
    let task_commands = [
        create(json!({"range": "v1..v2"})),
        Command::Update {
            id: task.id,
            expected_version: 1,
            patch: TaskPatch {
                priority: Some(1),
                ..TaskPatch::default()
            },
        },
        Command::Cancel {
            id: task.id,
            reason: None,
        },
        Command::Comment {
            id: task.id,
            body: "hi".to_owned(),
        },
    ];
    let lease_commands = [
        claim(&task),
        Command::Claim {
            target: ClaimTarget::Next {
                task_type: "notes".to_owned(),
            },
        },
        Command::Heartbeat { lease: lease() },
        Command::Release { lease: lease() },
        Command::Submit {
            lease: lease(),
            result: json!({}),
        },
        Command::ExpireLease { lease: lease() },
    ];
    for command in task_commands.iter().chain(&lease_commands) {
        assert_eq!(check_scope(Scope::Admin, command), Ok(()));
        assert_eq!(check_scope(Scope::Worker, command), Ok(()));
    }
    for command in &task_commands {
        assert_eq!(check_scope(Scope::Connector, command), Ok(()));
    }
    for command in &lease_commands {
        let denial = check_scope(Scope::Connector, command).unwrap_err();
        assert_eq!(denial.rule, DenyRule::Scope);
        assert_eq!(denial.rule.as_str(), "policy.scope");
        assert!(!denial.rule.is_invalid_input(), "a 403, not a 400");
        assert!(
            denial.reason.contains("connector token"),
            "{}",
            denial.reason
        );
    }
}

/// Week 2 T1.3: a person acting through a worker record is held to it like
/// an agent: the record must exist, be theirs, and be active.
#[test]
fn a_human_with_a_worker_needs_it_registered_and_active() {
    let policy = policy();
    let task = task(TaskState::Queued);
    let comment = Command::Comment {
        id: task.id,
        body: "hi".to_owned(),
    };
    let record = Worker {
        kind: WorkerKind::Human,
        ..worker("gautier-cli", &[])
    };
    let bound = record.actor();
    assert_eq!(
        bound,
        Actor::Human {
            id: "test".to_owned(),
            worker: Some(WorkerId::from("gautier-cli")),
        }
    );
    assert!(authorize(&comment, &bound, Some(&task), &policy, Some(&record)).is_allowed());
    denied(
        authorize(&comment, &bound, Some(&task), &policy, None),
        DenyRule::UnknownWorker,
    );
    let disabled = Worker {
        status: WorkerStatus::Disabled,
        ..record.clone()
    };
    denied(
        authorize(&comment, &bound, Some(&task), &policy, Some(&disabled)),
        DenyRule::WorkerDisabled,
    );
    // A person with no worker record behind them is not checked for one.
    assert!(authorize(&comment, &human(), Some(&task), &policy, None).is_allowed());
}
