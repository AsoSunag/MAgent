//! T1.3: every allowed and refused transition of `decide` and `apply`.

mod common;

use common::*;
use magent_core::{
    Actor, ActorKind, ApplyError, Autonomy, ClaimTarget, Command, EventKind, Rejection, TaskPatch,
    TaskState, TranscriptId, UploadedTranscript, WorkerId, apply, decide,
};
use serde_json::json;
use time::Duration;

use TaskState::*;

/// The commands of the transition matrix, each issued by the actor that
/// would normally send it.
#[derive(Debug, Clone, Copy)]
enum Cmd {
    Update,
    Cancel,
    Comment,
    Claim,
    Heartbeat,
    Release,
    Submit,
    Expire,
    Approve,
    Reject,
}

const COMMANDS: [Cmd; 10] = [
    Cmd::Update,
    Cmd::Cancel,
    Cmd::Comment,
    Cmd::Claim,
    Cmd::Heartbeat,
    Cmd::Release,
    Cmd::Submit,
    Cmd::Expire,
    Cmd::Approve,
    Cmd::Reject,
];

/// The state a command leads to from `from`, or `None` when it is refused.
fn expected(cmd: Cmd, from: TaskState) -> Option<TaskState> {
    match (cmd, from) {
        (Cmd::Update, Blocked | Queued) => Some(from),
        // Change C: cancel also ends a claim.
        (Cmd::Cancel, Blocked | Queued | Claimed | InProgress) => Some(Cancelled),
        (Cmd::Comment, _) => Some(from),
        (Cmd::Claim, Queued) => Some(Claimed),
        (Cmd::Heartbeat, Claimed | InProgress) => Some(InProgress),
        (Cmd::Release, Claimed | InProgress) => Some(Queued),
        (Cmd::Submit, Claimed | InProgress) => Some(AwaitingApproval),
        (Cmd::Expire, Claimed | InProgress) => Some(Queued),
        (Cmd::Approve, AwaitingApproval) => Some(Done),
        (Cmd::Reject, AwaitingApproval) => Some(Queued),
        _ => None,
    }
}

fn issue(b: &mut common::Board, cmd: Cmd) -> Result<Vec<EventKind>, Rejection> {
    let id = b.id;
    let lease = b.lease_id();
    match cmd {
        Cmd::Update => b.run(
            Command::Update {
                id,
                expected_version: b.version(),
                patch: TaskPatch {
                    priority: Some(5),
                    ..TaskPatch::default()
                },
            },
            human(),
        ),
        Cmd::Cancel => b.run(
            Command::Cancel {
                id,
                reason: Some("not needed".into()),
                expected_version: None,
            },
            human(),
        ),
        Cmd::Comment => b.run(
            Command::Comment {
                id,
                body: "looks good".into(),
            },
            human(),
        ),
        Cmd::Claim => b.run(
            Command::Claim {
                target: ClaimTarget::Task { id },
            },
            agent(WORKER),
        ),
        Cmd::Heartbeat => b.run(Command::Heartbeat { lease }, agent(WORKER)),
        Cmd::Release => b.run(Command::Release { lease }, agent(WORKER)),
        Cmd::Submit => b.run(
            Command::Submit {
                lease,
                result: json!({ "markdown": "x" }),
                transcripts: Vec::new(),
            },
            agent(WORKER),
        ),
        Cmd::Expire => {
            let mut ctx = b.ctx(Actor::System);
            ctx.now = T0 + Duration::seconds(LEASE_SECONDS + 1);
            b.run_with(Command::ExpireLease { lease }, ctx)
        }
        Cmd::Approve => b.run(Command::Approve { id }, human()),
        Cmd::Reject => b.run(
            Command::Reject {
                id,
                feedback: "more detail".into(),
            },
            human(),
        ),
    }
}

#[test]
fn every_command_in_every_state() {
    for from in TaskState::ALL {
        for cmd in COMMANDS {
            let mut b = board_in(from);
            let before = b.task().clone();
            let events_before = b.events.len();
            let result = issue(&mut b, cmd);
            match expected(cmd, from) {
                Some(to) => {
                    let kinds = result.unwrap_or_else(|r| panic!("{cmd:?} from {from}: {r}"));
                    assert_eq!(b.state(), to, "{cmd:?} from {from}");
                    assert_eq!(b.version(), before.version + kinds.len() as u64);
                }
                None => {
                    let rejection = result.expect_err(&format!("{cmd:?} from {from} must fail"));
                    assert!(
                        matches!(rejection, Rejection::InvalidState { state, .. } if state == from),
                        "{cmd:?} from {from}: {rejection:?}"
                    );
                    assert_eq!(b.task(), &before, "a refusal leaves the task unchanged");
                    assert_eq!(b.events.len(), events_before + 1);
                    assert!(matches!(
                        b.events.last().unwrap().kind,
                        EventKind::CommandRejected { ref rule, .. } if rule == "invalid_state"
                    ));
                }
            }
        }
    }
}

// --- create ---

#[test]
fn create_queues_the_task_at_version_1() {
    let mut b = Board::new();
    let kinds = b.run(Command::Create(new_task()), human()).unwrap();
    assert_eq!(kinds.len(), 1);
    let task = b.task();
    assert_eq!(task.state, Queued);
    assert_eq!(task.version, 1);
    assert_eq!(task.id, b.id);
    assert_eq!(task.created_by, human());
    assert_eq!(task.title, "Draft release notes for v1.3");
    assert_eq!(task.holder, None);
}

#[test]
fn create_with_unmet_deps_is_blocked() {
    let mut b = Board::new();
    let mut ctx = b.ctx(human());
    ctx.deps_met = false;
    let mut new = new_task();
    new.deps = vec![task_id(7)];
    b.run_with(Command::Create(new), ctx).unwrap();
    assert_eq!(b.state(), Blocked);
    assert_eq!(b.task().deps, vec![task_id(7)]);
}

#[test]
fn create_with_deps_is_blocked_unless_the_caller_checked_them() {
    // `Ctx::new` starts with deps_met false: deps nobody checked block.
    let mut new = new_task();
    new.deps = vec![task_id(7)];
    let mut b = Board::new();
    b.run(Command::Create(new.clone()), human()).unwrap();
    assert_eq!(b.state(), Blocked);

    let mut b = Board::new();
    let mut ctx = b.ctx(human());
    ctx.deps_met = true;
    b.run_with(Command::Create(new), ctx).unwrap();
    assert_eq!(b.state(), Queued);
}

#[test]
fn create_without_deps_is_queued_whatever_deps_met_says() {
    let mut b = Board::new();
    let mut ctx = b.ctx(human());
    ctx.deps_met = false;
    b.run_with(Command::Create(new_task()), ctx).unwrap();
    assert_eq!(b.state(), Queued);
}

#[test]
fn create_on_an_existing_task_is_refused() {
    let b = board_in(Queued);
    let ctx = b.ctx(human());
    assert_eq!(
        decide(&Command::Create(new_task()), Some(b.task()), &ctx),
        Err(Rejection::AlreadyExists)
    );
}

#[test]
fn create_refuses_blank_fields() {
    let blanks: [fn(&mut magent_core::NewTask); 4] = [
        |t| t.title = "  ".into(),
        |t| t.task_type = String::new(),
        |t| t.source.system = String::new(),
        |t| t.idempotency_key = Some(" ".into()),
    ];
    for blank in blanks {
        let mut new = new_task();
        blank(&mut new);
        let mut b = Board::new();
        let err = b.run(Command::Create(new), human()).unwrap_err();
        assert_eq!(err.rule(), "invalid_input", "{err}");
        assert!(b.task.is_none());
        // The refusal is still logged, with no task id or version.
        let event = &b.events[0];
        assert_eq!((event.task_id, event.version), (None, None));
    }
}

// --- task lookup ---

#[test]
fn commands_on_a_missing_task_are_refused() {
    let ctx = Board::new().ctx(human());
    let cmds = [
        Command::Update {
            id: task_id(1),
            expected_version: 1,
            patch: TaskPatch::default(),
        },
        Command::Cancel {
            id: task_id(1),
            reason: None,
            expected_version: None,
        },
        Command::Comment {
            id: task_id(1),
            body: "hi".into(),
        },
        Command::Claim {
            target: ClaimTarget::Task { id: task_id(1) },
        },
        Command::Heartbeat { lease: lease_id(1) },
        Command::Release { lease: lease_id(1) },
        Command::Submit {
            lease: lease_id(1),
            result: json!({}),
            transcripts: Vec::new(),
        },
        Command::ExpireLease { lease: lease_id(1) },
    ];
    for cmd in cmds {
        assert_eq!(
            decide(&cmd, None, &ctx),
            Err(Rejection::TaskNotFound),
            "{}",
            cmd.name()
        );
    }
}

#[test]
fn a_command_naming_another_task_is_refused() {
    let b = board_in(Queued);
    let cmd = Command::Comment {
        id: task_id(2),
        body: "hi".into(),
    };
    assert_eq!(
        decide(&cmd, Some(b.task()), &b.ctx(human())),
        Err(Rejection::TaskNotFound)
    );
}

// --- update ---

#[test]
fn update_applies_the_patch() {
    let mut b = board_in(Queued);
    let patch = TaskPatch {
        title: Some("Draft release notes for v1.3.1".into()),
        inputs: Some(json!({ "range": "v1.2..v1.3.1" })),
        priority: Some(3),
    };
    b.run(
        Command::Update {
            id: b.id,
            expected_version: 1,
            patch,
        },
        human(),
    )
    .unwrap();
    let task = b.task();
    assert_eq!(task.title, "Draft release notes for v1.3.1");
    assert_eq!(task.inputs, json!({ "range": "v1.2..v1.3.1" }));
    assert_eq!(task.priority, 3);
    assert_eq!(task.version, 2);
}

#[test]
fn update_with_a_stale_version_is_refused() {
    let mut b = board_in(Queued);
    let id = b.id;
    b.run(
        Command::Comment {
            id,
            body: "bump".into(),
        },
        human(),
    )
    .unwrap();
    let patch = TaskPatch {
        priority: Some(1),
        ..TaskPatch::default()
    };
    let err = b
        .run(
            Command::Update {
                id,
                expected_version: 1,
                patch,
            },
            human(),
        )
        .unwrap_err();
    assert_eq!(
        err,
        Rejection::VersionConflict {
            expected: 1,
            actual: 2
        }
    );
    assert_eq!(b.task().priority, 0);
}

#[test]
fn update_refuses_an_empty_patch_or_blank_title() {
    let mut b = board_in(Queued);
    let id = b.id;
    let empty = TaskPatch::default();
    let blank = TaskPatch {
        title: Some(String::new()),
        ..TaskPatch::default()
    };
    for patch in [empty, blank] {
        let err = b
            .run(
                Command::Update {
                    id,
                    expected_version: 1,
                    patch,
                },
                human(),
            )
            .unwrap_err();
        assert_eq!(err.rule(), "invalid_input");
    }
}

#[test]
fn claimed_task_cannot_be_updated_but_can_be_cancelled() {
    for state in [Claimed, InProgress, AwaitingApproval, Done, Cancelled] {
        let mut b = board_in(state);
        let (id, version) = (b.id, b.version());
        let patch = TaskPatch {
            priority: Some(1),
            ..TaskPatch::default()
        };
        let update = b.run(
            Command::Update {
                id,
                expected_version: version,
                patch,
            },
            human(),
        );
        assert_eq!(
            update.unwrap_err().rule(),
            "invalid_state",
            "update in {state}"
        );
        // Change C: a claim no longer blocks a cancel; the event names the
        // lease it ends. Once a result is in, or the task is over, it does.
        let lease = b.lease.as_ref().map(|l| l.lease);
        let cancel = b.run(
            Command::Cancel {
                id,
                reason: None,
                expected_version: None,
            },
            human(),
        );
        match state {
            Claimed | InProgress => {
                assert!(lease.is_some());
                assert_eq!(
                    cancel.unwrap(),
                    vec![EventKind::TaskCancelled {
                        reason: None,
                        lease
                    }],
                    "cancel in {state}"
                );
                assert_eq!(b.state(), Cancelled);
                assert_eq!(b.task().holder, None, "the claim ends with the task");
            }
            _ => assert_eq!(
                cancel.unwrap_err().rule(),
                "invalid_state",
                "cancel in {state}"
            ),
        }
    }
}

// --- approval ---

#[test]
fn submission_is_recorded_for_the_approval_gate() {
    let b = board_in(AwaitingApproval);
    let submission = b.task().submission.as_ref().expect("submission recorded");
    assert_eq!(submission.by, agent(WORKER));
    assert_eq!(submission.worker, WorkerId::from(WORKER));
    assert_eq!(b.task().holder, None);
}

#[test]
fn approve_finishes_the_task_and_names_the_worker_version() {
    let mut b = board_in(AwaitingApproval);
    let mut task = b.task.take().unwrap();
    task.submission.as_mut().unwrap().worker_version = Some("1.4.0".into());
    b.task = Some(task);
    let kinds = b.run(Command::Approve { id: b.id }, human()).unwrap();
    assert_eq!(
        kinds,
        vec![EventKind::ResultApproved {
            worker_version: Some("1.4.0".into())
        }]
    );
    assert_eq!(b.state(), Done);
}

#[test]
fn reject_requeues_with_feedback_and_needs_it() {
    let mut b = board_in(AwaitingApproval);
    let id = b.id;
    let blank = b.run(
        Command::Reject {
            id,
            feedback: "  ".into(),
        },
        human(),
    );
    assert_eq!(blank.unwrap_err().rule(), "invalid_input");
    assert_eq!(b.state(), AwaitingApproval);

    b.run(
        Command::Reject {
            id,
            feedback: "Group the fixes by component".into(),
        },
        human(),
    )
    .unwrap();
    let task = b.task();
    assert_eq!(task.state, Queued);
    assert_eq!(
        task.feedback.as_deref(),
        Some("Group the fixes by component")
    );
    assert_eq!(task.submission, None);
    assert_eq!(task.holder, None);
}

// --- comment ---

#[test]
fn empty_comment_is_refused() {
    let mut b = board_in(Queued);
    let err = b
        .run(
            Command::Comment {
                id: b.id,
                body: " \n".into(),
            },
            human(),
        )
        .unwrap_err();
    assert_eq!(err.rule(), "invalid_input");
}

// --- claim ---

#[test]
fn claim_sets_holder_and_lease_expiry() {
    let mut b = board_in(Queued);
    let kinds = b
        .run(
            Command::Claim {
                target: ClaimTarget::Task { id: b.id },
            },
            agent(WORKER),
        )
        .unwrap();
    assert_eq!(
        kinds,
        vec![EventKind::TaskClaimed {
            worker: WorkerId::from(WORKER),
            lease: lease_id(1),
            expires_at: T0 + Duration::seconds(LEASE_SECONDS),
            worker_version: None,
            copilot: None,
        }]
    );
    assert_eq!(b.task().holder, Some(WorkerId::from(WORKER)));
}

#[test]
fn claim_next_resolved_to_a_task_of_that_type() {
    let mut b = board_in(Queued);
    let next = |t: &str| Command::Claim {
        target: ClaimTarget::Next {
            task_type: t.into(),
        },
    };
    let err = b.run(next("triage"), agent(WORKER)).unwrap_err();
    assert_eq!(err.rule(), "invalid_input");
    b.run(next("release-notes.draft"), agent(WORKER)).unwrap();
    assert_eq!(b.state(), Claimed);
}

#[test]
fn only_agents_can_claim() {
    for actor in [
        human(),
        Actor::System,
        Actor::Connector {
            name: "github".into(),
        },
    ] {
        let mut b = board_in(Queued);
        let kind = actor.kind();
        let err = b
            .run(
                Command::Claim {
                    target: ClaimTarget::Task { id: b.id },
                },
                actor,
            )
            .unwrap_err();
        assert_eq!(
            err,
            Rejection::ActorNotAllowed {
                command: "claim".into(),
                actor: kind
            }
        );
    }
}

#[test]
fn claim_needs_a_positive_lease() {
    let b = board_in(Queued);
    let mut ctx = b.ctx(agent(WORKER));
    ctx.policy.lease_seconds = 0;
    let cmd = Command::Claim {
        target: ClaimTarget::Task { id: b.id },
    };
    assert_eq!(
        decide(&cmd, Some(b.task()), &ctx).unwrap_err().rule(),
        "invalid_input"
    );
}

// --- heartbeat, release, submit ---

#[test]
fn first_heartbeat_starts_the_task_and_later_ones_write_nothing() {
    let mut b = board_in(Claimed);
    let lease = b.lease_id();
    assert_eq!(
        b.run(Command::Heartbeat { lease }, agent(WORKER)).unwrap(),
        vec![EventKind::TaskStarted { lease }]
    );
    assert_eq!((b.state(), b.version()), (InProgress, 3));
    b.now += Duration::seconds(60);
    assert_eq!(
        b.run(Command::Heartbeat { lease }, agent(WORKER)).unwrap(),
        vec![]
    );
    assert_eq!(b.version(), 3);
    // The heartbeat moved the lease on.
    assert_eq!(
        b.lease.as_ref().unwrap().expires_at,
        b.now + Duration::seconds(LEASE_SECONDS)
    );
}

#[test]
fn lease_commands_need_the_live_lease() {
    for state in [Claimed, InProgress] {
        let mut b = board_in(state);
        let wrong = lease_id(42);
        let cmds = [
            Command::Heartbeat { lease: wrong },
            Command::Release { lease: wrong },
            Command::Submit {
                lease: wrong,
                result: json!({}),
                transcripts: Vec::new(),
            },
        ];
        for cmd in cmds {
            let err = b.run(cmd, agent(WORKER)).unwrap_err();
            assert_eq!(err, Rejection::LeaseMismatch { lease: wrong });
        }
        assert_eq!(b.state(), state);
    }
}

#[test]
fn another_worker_cannot_use_the_lease() {
    let mut b = board_in(InProgress);
    let lease = b.lease_id();
    let err = b
        .run(Command::Release { lease }, agent("other-agent"))
        .unwrap_err();
    assert_eq!(err, Rejection::NotLeaseHolder);
    let err = b.run(Command::Release { lease }, human()).unwrap_err();
    assert_eq!(err.rule(), "actor_not_allowed");
    assert_eq!(b.task().holder, Some(WorkerId::from(WORKER)));
}

#[test]
fn an_expired_lease_cannot_be_used() {
    let mut b = board_in(InProgress);
    let lease = b.lease_id();
    let expiry = b.lease.as_ref().unwrap().expires_at;
    b.now = expiry + Duration::seconds(1);
    let err = b
        .run(Command::Heartbeat { lease }, agent(WORKER))
        .unwrap_err();
    assert_eq!(err, Rejection::LeaseExpired { lease });
    let err = b
        .run(
            Command::Submit {
                lease,
                result: json!({}),
                transcripts: Vec::new(),
            },
            agent(WORKER),
        )
        .unwrap_err();
    assert_eq!(err, Rejection::LeaseExpired { lease });
    // Exactly at the expiry time the lease still holds.
    b.now = expiry;
    b.run(Command::Heartbeat { lease }, agent(WORKER)).unwrap();
}

#[test]
fn release_returns_the_task_to_the_queue() {
    let mut b = board_in(InProgress);
    b.run(
        Command::Release {
            lease: b.lease_id(),
        },
        agent(WORKER),
    )
    .unwrap();
    assert_eq!((b.state(), b.task().holder.clone()), (Queued, None));
    // It can be claimed again, with a new lease.
    b.run(
        Command::Claim {
            target: ClaimTarget::Task { id: b.id },
        },
        agent(WORKER),
    )
    .unwrap();
    assert_eq!(b.lease_id(), lease_id(2));
}

#[test]
fn submit_waits_for_approval_up_to_l2_and_is_done_from_l3() {
    let cases = [
        (Autonomy::L0, AwaitingApproval),
        (Autonomy::L1, AwaitingApproval),
        (Autonomy::L2, AwaitingApproval),
        (Autonomy::L3, Done),
        (Autonomy::L4, Done),
    ];
    for (autonomy, state) in cases {
        let mut b = board_in(InProgress);
        let mut ctx = b.ctx(agent(WORKER));
        ctx.policy.autonomy = autonomy;
        let lease = b.lease_id();
        b.run_with(
            Command::Submit {
                lease,
                result: json!({ "markdown": "# v1.3" }),
                transcripts: Vec::new(),
            },
            ctx,
        )
        .unwrap();
        assert_eq!(b.state(), state, "{autonomy:?}");
        assert_eq!(b.task().holder, None);
        assert!(b.lease.is_none());
    }
}

// --- lease expiry ---

#[test]
fn expire_returns_the_task_to_the_queue_and_records_the_last_heartbeat() {
    let mut b = board_in(Claimed);
    let lease = b.lease_id();
    b.now = T0 + Duration::seconds(10);
    b.run(Command::Heartbeat { lease }, agent(WORKER)).unwrap();
    let mut ctx = b.ctx(Actor::System);
    ctx.now = b.lease.as_ref().unwrap().expires_at + Duration::seconds(1);
    let kinds = b.run_with(Command::ExpireLease { lease }, ctx).unwrap();
    assert_eq!(
        kinds,
        vec![EventKind::LeaseExpired {
            lease,
            last_heartbeat: Some(T0 + Duration::seconds(10))
        }]
    );
    assert_eq!((b.state(), b.task().holder.clone()), (Queued, None));
}

#[test]
fn only_the_system_expires_leases_and_only_after_expiry() {
    let mut b = board_in(Claimed);
    let lease = b.lease_id();
    let late = T0 + Duration::seconds(LEASE_SECONDS + 1);

    let mut ctx = b.ctx(agent(WORKER));
    ctx.now = late;
    let err = b.run_with(Command::ExpireLease { lease }, ctx).unwrap_err();
    assert_eq!(err.rule(), "actor_not_allowed");

    let err = b
        .run(Command::ExpireLease { lease }, Actor::System)
        .unwrap_err();
    assert_eq!(err, Rejection::LeaseNotExpired { lease });

    let mut ctx = b.ctx(Actor::System);
    ctx.now = late;
    let err = b
        .run_with(Command::ExpireLease { lease: lease_id(9) }, ctx)
        .unwrap_err();
    assert_eq!(err.rule(), "lease_mismatch");
    assert_eq!(b.state(), Claimed);
}

// --- versions and apply ---

#[test]
fn version_increments_per_event() {
    let mut b = board_in(Queued);
    let id = b.id;
    b.run(
        Command::Comment {
            id,
            body: "one".into(),
        },
        human(),
    )
    .unwrap();
    // Refused: no version bump.
    b.run(
        Command::Comment {
            id,
            body: String::new(),
        },
        human(),
    )
    .unwrap_err();
    b.run(
        Command::Claim {
            target: ClaimTarget::Task { id },
        },
        agent(WORKER),
    )
    .unwrap();
    let lease = b.lease_id();
    b.run(Command::Heartbeat { lease }, agent(WORKER)).unwrap();
    b.run(Command::Heartbeat { lease }, agent(WORKER)).unwrap(); // no event
    b.run(Command::Release { lease }, agent(WORKER)).unwrap();

    let bumping: Vec<_> = b.events.iter().filter(|e| e.kind.bumps_version()).collect();
    assert_eq!(b.version(), bumping.len() as u64);
    for (i, event) in bumping.iter().enumerate() {
        assert_eq!(event.version, Some(i as u64 + 1), "{}", event.kind.name());
    }
    let rejected: Vec<_> = b
        .events
        .iter()
        .filter(|e| !e.kind.bumps_version())
        .collect();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].version, None);
}

#[test]
fn replaying_the_events_gives_the_same_task() {
    let mut b = board_in(AwaitingApproval);
    b.run(
        Command::Comment {
            id: b.id,
            body: "reviewing".into(),
        },
        human(),
    )
    .unwrap();
    b.run(
        Command::Comment {
            id: b.id,
            body: String::new(),
        },
        human(),
    )
    .unwrap_err();
    // The plain fold of the real `apply` over the whole log, refusals included.
    let replayed = b.events.iter().try_fold(None, apply).unwrap();
    assert_eq!(replayed.as_ref(), b.task.as_ref());
}

#[test]
fn replay_folds_a_log_that_starts_with_a_refused_create() {
    let mut b = Board::new();
    let mut blank = new_task();
    blank.title = String::new();
    b.run(Command::Create(blank), human()).unwrap_err();
    b.run(
        Command::Comment {
            id: task_id(1),
            body: "on a missing task".into(),
        },
        human(),
    )
    .unwrap_err();
    b.run(Command::Create(new_task()), human()).unwrap();
    assert_eq!(b.events.len(), 3);
    assert_eq!(b.events[0].task_id, None);

    let replayed = b.events.iter().try_fold(None, apply).unwrap();
    assert_eq!(replayed.as_ref(), b.task.as_ref());
    assert_eq!(b.version(), 1);
}

#[test]
fn apply_checks_command_rejected_events() {
    let mut b = board_in(Queued);
    b.run(
        Command::Comment {
            id: b.id,
            body: String::new(),
        },
        human(),
    )
    .unwrap_err();
    let rejected = b.events.last().unwrap().clone();
    let task = b.task().clone();

    // No task: nothing to change.
    assert_eq!(apply(None, &rejected), Ok(None));
    // Its task: unchanged, version included.
    assert_eq!(apply(Some(task.clone()), &rejected), Ok(Some(task.clone())));

    let mut other = rejected.clone();
    other.task_id = Some(task_id(2));
    assert!(matches!(
        apply(Some(task.clone()), &other),
        Err(ApplyError::WrongTask { .. })
    ));

    let mut versioned = rejected;
    versioned.version = Some(2);
    assert_eq!(
        apply(Some(task), &versioned),
        Err(ApplyError::VersionGap {
            expected: None,
            found: Some(2)
        })
    );
}

#[test]
fn apply_refuses_events_that_cannot_follow_the_state() {
    // Take each event from a valid log and apply it to a task in a state it
    // cannot follow, at the right version so only the state check fails.
    let claimed_board = board_in(Claimed);
    let started_board = board_in(InProgress);
    let cancelled_board = board_in(Cancelled);
    let mut released_board = board_in(InProgress);
    released_board
        .run(
            Command::Release {
                lease: released_board.lease_id(),
            },
            agent(WORKER),
        )
        .unwrap();
    let updated = {
        let mut b = board_in(Queued);
        b.run(
            Command::Update {
                id: b.id,
                expected_version: 1,
                patch: TaskPatch {
                    priority: Some(1),
                    ..TaskPatch::default()
                },
            },
            human(),
        )
        .unwrap();
        b.events[1].clone()
    };
    let cases = [
        (claimed_board.events[1].clone(), Done),      // task_claimed
        (started_board.events[2].clone(), Queued),    // task_started
        (released_board.events[3].clone(), Queued),   // lease_released
        (cancelled_board.events[1].clone(), Claimed), // task_cancelled
        (updated, AwaitingApproval),                  // task_updated
    ];
    for (event, state) in cases {
        let mut task = board_in(Queued).task().clone();
        task.state = state;
        task.version = event.version.unwrap() - 1;
        assert_eq!(
            apply(Some(task), &event),
            Err(ApplyError::InvalidTransition {
                event: event.kind.name(),
                state
            }),
        );
    }
}

#[test]
fn claim_checks_actor_then_state_then_type() {
    let next = |t: &str| Command::Claim {
        target: ClaimTarget::Next {
            task_type: t.into(),
        },
    };
    // A human claiming a done task of the wrong type: the actor check wins.
    let mut b = board_in(Done);
    let err = b.run(next("triage"), human()).unwrap_err();
    assert_eq!(err.rule(), "actor_not_allowed");
    // An agent: the state check comes next.
    let err = b.run(next("triage"), agent(WORKER)).unwrap_err();
    assert_eq!(err.rule(), "invalid_state");
    // A queued task: only then the type.
    let mut b = board_in(Queued);
    let err = b.run(next("triage"), agent(WORKER)).unwrap_err();
    assert_eq!(err.rule(), "invalid_input");
}

#[test]
fn apply_refuses_a_corrupt_log() {
    let b = board_in(Claimed);
    let created = b.events[0].clone();
    let claimed = b.events[1].clone();
    let task = b.task().clone();

    assert_eq!(
        apply(None, &claimed),
        Err(ApplyError::NoTask {
            event: "task_claimed"
        })
    );
    assert_eq!(
        apply(Some(task.clone()), &created),
        Err(ApplyError::AlreadyExists)
    );

    let mut gap = claimed.clone();
    gap.version = Some(5);
    assert_eq!(
        apply(Some(task.clone()), &gap),
        Err(ApplyError::VersionGap {
            expected: Some(3),
            found: Some(5)
        })
    );

    let mut other = claimed.clone();
    other.task_id = Some(task_id(2));
    assert!(matches!(
        apply(Some(task.clone()), &other),
        Err(ApplyError::WrongTask { .. })
    ));

    let mut no_id = created.clone();
    no_id.task_id = None;
    assert_eq!(
        apply(None, &no_id),
        Err(ApplyError::MissingTaskId {
            event: "task_created"
        })
    );

    let mut late_create = created;
    late_create.version = Some(2);
    assert!(matches!(
        apply(None, &late_create),
        Err(ApplyError::VersionGap { .. })
    ));
}

#[test]
fn rejection_rules_are_stable() {
    let lease = lease_id(1);
    let rules = [
        (Rejection::TaskNotFound, "task_not_found"),
        (Rejection::AlreadyExists, "already_exists"),
        (
            Rejection::VersionConflict {
                expected: 1,
                actual: 2,
            },
            "version_conflict",
        ),
        (
            Rejection::InvalidState {
                command: "claim".into(),
                state: Done,
            },
            "invalid_state",
        ),
        (
            Rejection::InvalidInput { reason: "x".into() },
            "invalid_input",
        ),
        (
            Rejection::ActorNotAllowed {
                command: "claim".into(),
                actor: ActorKind::Human,
            },
            "actor_not_allowed",
        ),
        (Rejection::LeaseMismatch { lease }, "lease_mismatch"),
        (Rejection::NotLeaseHolder, "not_lease_holder"),
        (Rejection::LeaseExpired { lease }, "lease_expired"),
        (Rejection::LeaseNotExpired { lease }, "lease_not_expired"),
    ];
    for (rejection, rule) in rules {
        assert_eq!(rejection.rule(), rule);
        // The serialised tag matches the rule name.
        assert_eq!(serde_json::to_value(&rejection).unwrap()["rule"], rule);
    }
}

fn uploaded(n: u128, session: &str) -> UploadedTranscript {
    UploadedTranscript {
        id: TranscriptId(ulid(500 + n)),
        session: session.into(),
        bytes: 100 + n as u64,
        sha256: "ab".repeat(32),
        redactions: n as u64,
    }
}

/// D8: a submit attaches the confirmed transcripts, each before the result,
/// and refuses one that was not uploaded on the lease or is listed twice.
#[test]
fn submit_attaches_confirmed_transcripts() {
    let mut b = board_in(InProgress);
    let lease = b.lease_id();
    let mut ctx = b.ctx(agent(WORKER));
    ctx.transcripts = vec![uploaded(1, "s1"), uploaded(2, "s2")];
    let submit = |transcripts: Vec<TranscriptId>| Command::Submit {
        lease,
        result: json!({ "markdown": "# v1.3" }),
        transcripts,
    };

    let unknown = TranscriptId(ulid(999));
    let err = decide(&submit(vec![unknown]), Some(b.task()), &ctx).unwrap_err();
    assert_eq!(err.rule(), "invalid_input");
    let one = uploaded(1, "s1").id;
    let err = decide(&submit(vec![one, one]), Some(b.task()), &ctx).unwrap_err();
    assert_eq!(err.rule(), "invalid_input");

    let version = b.version();
    let kinds = b.run_with(submit(vec![uploaded(2, "s2").id]), ctx).unwrap();
    let names: Vec<&str> = kinds.iter().map(EventKind::name).collect();
    assert_eq!(names, ["transcript_attached", "result_submitted"]);
    assert!(matches!(
        &kinds[0],
        EventKind::TranscriptAttached { session, bytes: 102, redactions: 2, lease: l, .. }
            if session == "s2" && *l == lease
    ));
    assert_eq!(b.state(), AwaitingApproval);
    assert_eq!(b.version(), version + 2);
}

/// A transcript rides on a live claim only: the log refuses one after it.
#[test]
fn transcript_attached_applies_only_while_claimed() {
    let b = board_in(AwaitingApproval);
    let mut event = b.events.last().unwrap().clone();
    event.version = Some(b.version() + 1);
    event.kind = EventKind::TranscriptAttached {
        transcript: TranscriptId(ulid(501)),
        lease: lease_id(1),
        session: "s1".into(),
        bytes: 1,
        sha256: String::new(),
        redactions: 0,
    };
    let err = apply(Some(b.task().clone()), &event).unwrap_err();
    assert!(
        matches!(err, ApplyError::InvalidTransition { .. }),
        "{err:?}"
    );
}
