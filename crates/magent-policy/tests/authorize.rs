//! T3.2: `authorize` checks the actor kind, the worker both ways, and the
//! inputs and results against their schemas.

use magent_core::{
    Actor, ClaimTarget, Command, EventKind, LeaseId, NewTask, NewWorker, Source, Submission, Task,
    TaskId, TaskPatch, TaskState, Worker, WorkerId, WorkerKind, WorkerStatus,
};
use magent_policy::{
    Decision, Denial, DenyRule, Policy, Scope, authorize, authorize_as, authorize_scaler,
    check_scope,
};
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
        labels: Default::default(),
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
        requires: Default::default(),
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
        submission: None,
        feedback: None,
        version: 1,
        copilot: None,
    }
}

fn create(inputs: Value) -> Command {
    Command::Create(NewTask {
        requires: Default::default(),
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

    // Change A: a type may let people claim. A person claims through a
    // worker record, checked both ways like an agent's; without one, no.
    let open = Policy::from_yaml(&NOTES.replace("kinds: [agent]", "kinds: [agent, human]"))
        .expect("open policy loads");
    let record = Worker {
        kind: WorkerKind::Human,
        ..worker("listed-capable", &["notes"])
    };
    assert!(
        authorize(
            &claim(&task),
            &record.actor(),
            Some(&task),
            &open,
            Some(&record)
        )
        .is_allowed()
    );
    let incapable = Worker {
        kind: WorkerKind::Human,
        ..worker("listed-capable", &["other"])
    };
    denied(
        authorize(
            &claim(&task),
            &incapable.actor(),
            Some(&task),
            &open,
            Some(&incapable),
        ),
        DenyRule::WorkerLacksCapability,
    );
    denied(
        authorize(&claim(&task), &human(), Some(&task), &open, None),
        DenyRule::UnknownWorker,
    );
}

/// Design decision 20: an agent takes a person's copilot request whatever
/// the type's claim rule and its own capabilities, since the person's right
/// to the task was checked when they asked and only the person submits. It
/// must still be an active agent worker.
#[test]
fn a_copilot_claim_needs_an_active_agent_not_the_types_claim_rule() {
    let people_only =
        Policy::from_yaml(&NOTES.replace("kinds: [agent]", "kinds: [human]").replace(
            "  workers: [listed-capable, listed-incapable]\n",
            "  workers: [gautier]\n",
        ))
        .expect("people-only policy loads");
    let task = task(TaskState::Queued);
    let copilot = Command::Claim {
        target: ClaimTarget::Copilot { id: task.id },
    };
    // Not a kind the type lets claim, not in its worker list, and without
    // the type among its capabilities: a plain claim is refused, a copilot
    // claim allowed.
    let helper = worker("helper", &["other"]);
    denied(
        authorize(
            &claim(&task),
            &agent(&helper),
            Some(&task),
            &people_only,
            Some(&helper),
        ),
        DenyRule::ActorKind,
    );
    assert!(
        authorize(
            &copilot,
            &agent(&helper),
            Some(&task),
            &people_only,
            Some(&helper)
        )
        .is_allowed()
    );

    // Still an active, registered agent.
    let disabled = Worker {
        status: WorkerStatus::Disabled,
        ..helper.clone()
    };
    denied(
        authorize(
            &copilot,
            &agent(&helper),
            Some(&task),
            &people_only,
            Some(&disabled),
        ),
        DenyRule::WorkerDisabled,
    );
    denied(
        authorize(&copilot, &agent(&helper), Some(&task), &people_only, None),
        DenyRule::UnknownWorker,
    );
    let record = Worker {
        kind: WorkerKind::Human,
        ..worker("gautier", &["notes"])
    };
    denied(
        authorize(
            &copilot,
            &record.actor(),
            Some(&task),
            &people_only,
            Some(&record),
        ),
        DenyRule::ActorKind,
    );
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
            transcripts: Vec::new(),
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

/// Change B: only the task's creator, or an admin, may update or cancel
/// it. The creator is matched as a principal: the same person through any of
/// their worker records, or the same agent at any version.
#[test]
fn only_the_creator_or_an_admin_updates_and_cancels() {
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
        expected_version: None,
    };
    let through_record = Actor::Human {
        id: "gautier".to_owned(),
        worker: None,
    };
    let other_human = Actor::human("someone-else");
    let connector = Actor::Connector {
        name: "github".to_owned(),
    };

    for command in [patch(None), cancel.clone()] {
        // The creator, and the creator without a record.
        assert_eq!(
            authorize(&command, &human(), Some(&task), &policy, None),
            Decision::Allow
        );
        assert!(authorize(&command, &through_record, Some(&task), &policy, None).is_allowed());
        // An admin, whoever the task's creator.
        assert!(
            authorize_as(
                &command,
                &Actor::human("admin"),
                Scope::Admin,
                Some(&task),
                &policy,
                None
            )
            .is_allowed()
        );
        // Anyone else, whatever the create rule says about their kind.
        for (actor, record) in [
            (other_human.clone(), None),
            (connector.clone(), None),
            (agent(&worker), Some(&worker)),
        ] {
            let denial = denied(
                authorize(&command, &actor, Some(&task), &policy, record),
                DenyRule::NotCreator,
            );
            assert_eq!(denial.rule.as_str(), "policy.not_creator");
            assert!(!denial.rule.is_invalid_input(), "a 403, not a 400");
        }
        let connector_scope = authorize_as(
            &command,
            &connector,
            Scope::Connector,
            Some(&task),
            &policy,
            None,
        );
        denied(connector_scope, DenyRule::NotCreator);
    }

    // A task an agent created is the agent's, at any version.
    let by_agent = Task {
        created_by: agent(&worker),
        ..task.clone()
    };
    let upgraded = Actor::Agent {
        worker: worker.id.clone(),
        version: "2".to_owned(),
    };
    assert!(authorize(&cancel, &upgraded, Some(&by_agent), &policy, Some(&worker)).is_allowed());
    denied(
        authorize(&cancel, &human(), Some(&by_agent), &policy, None),
        DenyRule::NotCreator,
    );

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
        transcripts: Vec::new(),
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
        expected_version: None,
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
            expected_version: None,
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
            transcripts: Vec::new(),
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

/// Week 2 T2.1: the registry is the admin's. A worker or connector token
/// can neither register a worker nor change one, its own included.
#[test]
fn only_the_admin_scope_runs_registry_commands() {
    let id = WorkerId::from("listed-capable");
    let registry = [
        Command::RegisterWorker(NewWorker {
            labels: Default::default(),
            id: id.clone(),
            kind: WorkerKind::Agent,
            owner: "test".to_owned(),
            capabilities: vec!["notes".to_owned()],
            version: "1".to_owned(),
        }),
        Command::ChangeCapabilities {
            worker: id.clone(),
            capabilities: vec!["notes".to_owned(), "other".to_owned()],
        },
        Command::DisableWorker {
            worker: id.clone(),
            reason: None,
        },
        Command::EnableWorker { worker: id.clone() },
        Command::RotateToken { worker: id },
    ];
    for command in &registry {
        assert!(command.is_registry());
        assert_eq!(check_scope(Scope::Admin, command), Ok(()));
        for scope in [Scope::Worker, Scope::Connector] {
            let denial = check_scope(scope, command).unwrap_err();
            assert_eq!(denial.rule, DenyRule::Scope);
            assert!(denial.reason.contains(command.name()), "{}", denial.reason);
        }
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

// --- the approval gate ---

/// A task whose result, from `by` through `worker`, awaits approval.
fn awaiting(by: Actor, worker: &str) -> Task {
    Task {
        submission: Some(Submission {
            by,
            worker: WorkerId::from(worker),
            worker_version: Some("1".to_owned()),
        }),
        ..task(TaskState::AwaitingApproval)
    }
}

fn reviews(task: &Task) -> [Command; 2] {
    [
        Command::Approve { id: task.id },
        Command::Reject {
            id: task.id,
            feedback: "more detail".to_owned(),
        },
    ]
}

fn person(id: &str, kind: WorkerKind) -> Worker {
    Worker {
        kind,
        owner: id.to_owned(),
        ..worker(&format!("{id}-cli"), &[])
    }
}

#[test]
fn a_policy_without_an_approve_block_lets_any_person_review() {
    let policy = policy();
    assert_eq!(policy.approve().kinds, vec![magent_core::ActorKind::Human]);
    assert_eq!(policy.approve().workers, None);
    let agent_worker = worker("listed-capable", &["notes"]);
    let task = awaiting(agent(&agent_worker), "listed-capable");
    let reviewer = person("dana", WorkerKind::Human);
    for command in reviews(&task) {
        assert!(
            authorize(
                &command,
                &reviewer.actor(),
                Some(&task),
                &policy,
                Some(&reviewer)
            )
            .is_allowed(),
            "{command:?}"
        );
    }
}

#[test]
fn models_and_intakes_never_review() {
    let policy = policy();
    let agent_worker = worker("listed-capable", &["notes"]);
    let other = worker("listed-incapable", &["notes"]);
    let task = awaiting(agent(&agent_worker), "listed-capable");
    for command in reviews(&task) {
        // Another model is refused by kind, like the submitter itself.
        denied(
            authorize(&command, &agent(&other), Some(&task), &policy, Some(&other)),
            DenyRule::ActorKind,
        );
        denied(
            authorize(
                &command,
                &Actor::Pipeline {
                    task: TaskId(Ulid::from_parts(1, 2)),
                },
                Some(&task),
                &policy,
                None,
            ),
            DenyRule::ActorKind,
        );
        // A connector token cannot even ask.
        denied(
            match check_scope(Scope::Connector, &command) {
                Ok(()) => Decision::Allow,
                Err(denial) => Decision::Deny(denial),
            },
            DenyRule::Scope,
        );
        // A person acting through a copilot worker reviews in person.
        let copilot = person("dana", WorkerKind::Copilot);
        let denial = denied(
            authorize(
                &command,
                &copilot.actor(),
                Some(&task),
                &policy,
                Some(&copilot),
            ),
            DenyRule::ActorKind,
        );
        assert!(denial.reason.contains("copilot"), "{}", denial.reason);
    }
}

/// Everyone but an admin is refused a review of their own result. An admin
/// may approve their own work (decided 9 December 2026), so the one person
/// on a small board can sign off.
#[test]
fn only_an_admin_reviews_their_own_result() {
    let policy = policy();
    // A human who claimed and submitted, through any of their workers.
    let cli = person("gautier", WorkerKind::Human);
    let task = awaiting(cli.actor(), "gautier-cli");
    let laptop = Worker {
        id: WorkerId::from("gautier-laptop"),
        ..cli.clone()
    };
    for command in reviews(&task) {
        for (actor, record) in [(cli.actor(), Some(&cli)), (laptop.actor(), Some(&laptop))] {
            let denial = denied(
                authorize_as(
                    &command,
                    &actor,
                    Scope::Worker,
                    Some(&task),
                    &policy,
                    record,
                ),
                DenyRule::SelfApproval,
            );
            assert_eq!(denial.rule.as_str(), "policy.self_approval");
        }
        // An admin token acting as that same person may.
        assert!(
            authorize_as(
                &command,
                &Actor::human("gautier"),
                Scope::Admin,
                Some(&task),
                &policy,
                None
            )
            .is_allowed()
        );
        // Someone else may.
        let dana = person("dana", WorkerKind::Human);
        assert!(authorize(&command, &dana.actor(), Some(&task), &policy, Some(&dana)).is_allowed());
    }
}

#[test]
fn approve_workers_limits_who_reviews() {
    let yaml = NOTES.replace(
        "lease_seconds: 60",
        "approve:\n  kinds: [human]\n  workers: [dana-cli]\nlease_seconds: 60",
    );
    let policy = Policy::from_yaml(&yaml).expect("policy with approve block loads");
    let agent_worker = worker("listed-capable", &["notes"]);
    let task = awaiting(agent(&agent_worker), "listed-capable");
    let dana = person("dana", WorkerKind::Human);
    let sam = person("sam", WorkerKind::Human);
    for command in reviews(&task) {
        assert!(authorize(&command, &dana.actor(), Some(&task), &policy, Some(&dana)).is_allowed());
        let denial = denied(
            authorize(&command, &sam.actor(), Some(&task), &policy, Some(&sam)),
            DenyRule::NotApprover,
        );
        assert_eq!(denial.rule.as_str(), "policy.approve_workers");
        // The admin reviews whatever the list says.
        assert!(
            authorize_as(
                &command,
                &Actor::human("admin"),
                Scope::Admin,
                Some(&task),
                &policy,
                None
            )
            .is_allowed()
        );
    }
}

#[test]
fn the_loader_keeps_approval_to_people() {
    for (block, want) in [
        (
            "approve:\n  kinds: [agent]",
            "approve.kinds: only humans can approve, found agent",
        ),
        (
            "approve:\n  kinds: [pipeline]",
            "approve.kinds: only humans can approve, found pipeline",
        ),
        (
            "approve:\n  kinds: [connector]",
            "approve.kinds: only humans can approve, found connector",
        ),
        (
            "approve:\n  kinds: []",
            "approve.kinds: must name at least one",
        ),
        (
            "approve:\n  workers: []",
            "approve.workers: must name at least one worker",
        ),
    ] {
        let yaml = NOTES.replace("lease_seconds: 60", &format!("{block}\nlease_seconds: 60"));
        let err = Policy::from_yaml(&yaml).expect_err(block);
        assert!(err.contains(want), "{block}: {err}");
    }
}

/// Week 7, design decision 19: a scaler's token starts and stops its
/// pools' slots and records scale steps, and nothing else; no other token
/// but the admin's issues those commands.
#[test]
fn a_scaler_token_only_scales_and_only_its_own_pools() {
    let scaling = [
        Command::StartSlot {
            pool: "drafters".into(),
            slot: 1,
        },
        Command::StopSlot {
            pool: "drafters".into(),
            slot: 1,
            reason: "idle".into(),
        },
        Command::RecordScale {
            pool: "drafters".into(),
            from: 0,
            to: 1,
            queued: 1,
            wanted: 1,
        },
    ];
    for command in &scaling {
        assert_eq!(check_scope(Scope::Admin, command), Ok(()));
        assert_eq!(check_scope(Scope::Scaler, command), Ok(()));
        for scope in [Scope::Worker, Scope::Connector] {
            let denial = check_scope(scope, command).unwrap_err();
            assert_eq!(denial.rule, DenyRule::Scope, "{scope:?}");
        }
    }
    let task = task(TaskState::Queued);
    let everything_else = [
        create(json!({ "range": "a..b" })),
        claim(&task),
        Command::Claim {
            target: ClaimTarget::Next {
                task_type: "notes".into(),
            },
        },
        Command::Approve { id: task.id },
        Command::Comment {
            id: task.id,
            body: "hi".into(),
        },
        Command::EnableWorker {
            worker: WorkerId::from("drafters-1"),
        },
        Command::ChangePool {
            pool: "drafters".into(),
            changes: json!({ "scale": { "max": 9 } }),
            reason: "more".into(),
            channel: "cli".into(),
            expected_revision: None,
        },
        Command::SetRung {
            task_type: "notes".into(),
            to: magent_core::Autonomy::L4,
            reason: "trust me".into(),
            channel: "cli".into(),
            expected_revision: None,
        },
    ];
    for command in &everything_else {
        let denial = check_scope(Scope::Scaler, command).unwrap_err();
        assert_eq!(denial.rule, DenyRule::Scope, "{}", command.name());
    }

    let scaler = Worker {
        kind: WorkerKind::Scaler,
        ..worker("scaler", &["drafters"])
    };
    let actor = Actor::Scaler {
        name: "scaler".into(),
    };
    assert_eq!(
        authorize_scaler(&actor, Scope::Scaler, Some(&scaler), "drafters"),
        Ok(())
    );
    let other = authorize_scaler(&actor, Scope::Scaler, Some(&scaler), "unreal").unwrap_err();
    assert_eq!(other.rule, DenyRule::NotScaler);
    assert_eq!(other.rule.as_str(), "pool.not_scaler");
    // A disabled scaler, a scaler record that is not the actor's, and any
    // other actor are refused; the admin token is not.
    let disabled = Worker {
        status: WorkerStatus::Disabled,
        ..scaler.clone()
    };
    assert!(authorize_scaler(&actor, Scope::Scaler, Some(&disabled), "drafters").is_err());
    let someone = Actor::Scaler {
        name: "other".into(),
    };
    assert!(authorize_scaler(&someone, Scope::Scaler, Some(&scaler), "drafters").is_err());
    let agent_worker = worker("drafters", &["drafters"]);
    assert!(
        authorize_scaler(
            &agent(&agent_worker),
            Scope::Worker,
            Some(&agent_worker),
            "drafters"
        )
        .is_err()
    );
    assert!(authorize_scaler(&human(), Scope::Worker, None, "drafters").is_err());
    assert_eq!(
        authorize_scaler(&human(), Scope::Admin, None, "drafters"),
        Ok(())
    );
}
