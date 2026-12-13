//! Week 7, day 7: copilot mode in the state machine. A person asks for a
//! copilot; the task is held for the request; an agent takes it in copilot
//! mode, the claim being the person's; the worker keeps the lease, and only
//! the person submits.

mod common;

use common::*;
use magent_core::{
    Actor, ClaimTarget, Command, EventKind, Labels, Rejection, Selector, TaskState, WorkerId,
};
use serde_json::json;

const UNREAL: &str = "unreal-1";

fn unreal() -> Actor {
    agent(UNREAL)
}

fn other_person() -> Actor {
    Actor::human("camille")
}

fn copilot_claim(b: &Board) -> Command {
    Command::Claim {
        target: ClaimTarget::Copilot { id: b.id },
    }
}

/// A queued task requiring `app.unreal`, with gautier's request on it.
fn requested() -> Board {
    let mut b = Board::new();
    let mut new = new_task();
    new.requires = Selector::parse(["app.unreal"]).unwrap();
    b.run(Command::Create(new), human()).unwrap();
    let kinds = b
        .run(Command::RequestCopilot { id: b.id }, human())
        .unwrap();
    assert_eq!(kinds, vec![EventKind::CopilotRequested]);
    b
}

fn unreal_labels() -> Labels {
    [("app.unreal".to_owned(), "5.5".to_owned())]
        .into_iter()
        .collect()
}

/// `requested`, then taken by the unreal worker.
fn working() -> Board {
    let mut b = requested();
    let mut ctx = b.ctx(unreal());
    ctx.labels = unreal_labels();
    let claim = copilot_claim(&b);
    b.run_with(claim, ctx).unwrap();
    b
}

#[test]
fn a_request_holds_the_task_for_a_copilot_claim() {
    let mut b = requested();
    assert_eq!(b.state(), TaskState::Queued);
    let request = b.task().copilot.clone().unwrap();
    assert_eq!(request.person, "gautier");
    assert_eq!(request.requested_at, T0);
    assert!(request.is_waiting());

    // No one takes it from the queue, the person included, and no second
    // request is made.
    let id = b.id;
    let at_the_cli = Actor::Human {
        id: "gautier".into(),
        worker: Some(WorkerId::from("gautier-cli")),
    };
    for actor in [agent(WORKER), at_the_cli] {
        let mut ctx = b.ctx(actor);
        ctx.labels = unreal_labels();
        let err = b
            .run_with(
                Command::Claim {
                    target: ClaimTarget::Task { id },
                },
                ctx,
            )
            .unwrap_err();
        assert_eq!(
            err,
            Rejection::CopilotHeld {
                person: "gautier".into()
            }
        );
    }
    let err = b
        .run(Command::RequestCopilot { id }, other_person())
        .unwrap_err();
    assert_eq!(err.rule(), "claim.copilot_requested");
    assert_eq!(b.state(), TaskState::Queued);
}

#[test]
fn only_a_person_asks_and_only_while_the_task_is_queued() {
    let mut b = Board::new();
    b.run(Command::Create(new_task()), human()).unwrap();
    let id = b.id;
    let err = b
        .run(Command::RequestCopilot { id }, agent(WORKER))
        .unwrap_err();
    assert_eq!(err.rule(), "actor_not_allowed");

    let mut b = board_in(TaskState::Claimed);
    let err = b
        .run(Command::RequestCopilot { id: b.id }, human())
        .unwrap_err();
    assert_eq!(err.rule(), "invalid_state");
}

#[test]
fn an_agent_whose_labels_match_takes_the_request_as_the_persons_copilot() {
    let mut b = requested();
    // Labels are checked as for any claim.
    let err = b.run(copilot_claim(&b), unreal()).unwrap_err();
    assert_eq!(err.rule(), "claim.requirements");
    // Only an agent takes a request.
    let mut ctx = b.ctx(human());
    ctx.labels = unreal_labels();
    let err = b.run_with(copilot_claim(&b), ctx).unwrap_err();
    assert_eq!(err.rule(), "actor_not_allowed");

    let mut ctx = b.ctx(unreal());
    ctx.labels = unreal_labels();
    ctx.worker_version = Some("1.4.0".into());
    let kinds = b.run_with(copilot_claim(&b), ctx).unwrap();
    let [
        EventKind::TaskClaimed {
            worker, copilot, ..
        },
    ] = kinds.as_slice()
    else {
        panic!("{kinds:?}");
    };
    assert_eq!(
        (worker.as_str(), copilot.as_deref()),
        (UNREAL, Some("gautier"))
    );
    assert_eq!(b.state(), TaskState::Claimed);
    assert_eq!(b.task().holder, Some(WorkerId::from(UNREAL)));
    let copilot = b.task().copilot.clone().unwrap();
    assert_eq!(copilot.worker, Some(WorkerId::from(UNREAL)));
    assert_eq!(copilot.person, "gautier");
}

#[test]
fn a_copilot_claim_needs_a_waiting_request() {
    let mut b = Board::new();
    b.run(Command::Create(new_task()), human()).unwrap();
    let err = b.run(copilot_claim(&b), unreal()).unwrap_err();
    assert_eq!(err, Rejection::NoCopilotRequest);
    assert_eq!(err.rule(), "copilot.no_request");
    // Nor can a request taken by one worker be taken again.
    let mut b = working();
    let err = b.run(copilot_claim(&b), agent("unreal-2")).unwrap_err();
    assert_eq!(err.rule(), "invalid_state");
}

#[test]
fn the_worker_keeps_the_lease_and_only_the_person_submits() {
    let mut b = working();
    let lease = b.lease_id();
    // The worker heartbeats: the first starts the task.
    let kinds = b.run(Command::Heartbeat { lease }, unreal()).unwrap();
    assert_eq!(kinds, vec![EventKind::TaskStarted { lease }]);

    // The worker's own submit is refused: it proposes in the chat.
    let submit = Command::Submit {
        lease,
        result: json!({ "ok": true }),
        transcripts: vec![],
    };
    let err = b.run(submit.clone(), unreal()).unwrap_err();
    assert_eq!(
        err,
        Rejection::CopilotPersonSubmits {
            person: "gautier".into()
        }
    );
    assert_eq!(err.rule(), "copilot.person_submits");
    // So is anyone else's.
    let err = b.run(submit.clone(), other_person()).unwrap_err();
    assert_eq!(err.rule(), "copilot.person_submits");

    // The person submits, with no worker of their own, at the worker's
    // version as the handler reads it.
    let mut ctx = b.ctx(human());
    ctx.worker_version = Some("1.4.0".into());
    b.run_with(submit, ctx).unwrap();
    assert_eq!(b.state(), TaskState::AwaitingApproval);
    let submission = b.task().submission.clone().unwrap();
    assert_eq!(submission.by, human());
    assert_eq!(submission.worker, WorkerId::from(UNREAL));
    assert_eq!(submission.worker_version.as_deref(), Some("1.4.0"));
    assert_eq!(b.task().copilot, None, "the session ended with the claim");
}

#[test]
fn a_person_submit_on_an_expired_copilot_lease_is_refused() {
    let mut b = working();
    let lease = b.lease_id();
    b.now += time::Duration::seconds(LEASE_SECONDS + 1);
    let err = b
        .run(
            Command::Submit {
                lease,
                result: json!({}),
                transcripts: vec![],
            },
            human(),
        )
        .unwrap_err();
    assert_eq!(err.rule(), "lease_expired");
}

#[test]
fn either_party_ends_the_session_and_the_task_is_anyones_again() {
    for ender in [human(), unreal()] {
        let mut b = working();
        let lease = b.lease_id();
        // Someone else cannot.
        let err = b
            .run(Command::Release { lease }, other_person())
            .unwrap_err();
        assert_eq!(err.rule(), "actor_not_allowed");
        b.run(Command::Release { lease }, ender.clone()).unwrap();
        assert_eq!(b.state(), TaskState::Queued);
        assert_eq!(b.task().copilot, None, "{ender:?}");
        // Back in the queue for anyone, in any mode.
        let id = b.id;
        let mut ctx = b.ctx(agent(WORKER));
        ctx.labels = unreal_labels();
        b.run_with(
            Command::Claim {
                target: ClaimTarget::Task { id },
            },
            ctx,
        )
        .unwrap();
    }
}

#[test]
fn a_cancelled_request_or_task_lets_the_request_go() {
    let mut b = requested();
    let id = b.id;
    let kinds = b
        .run(
            Command::CancelCopilotRequest {
                id,
                reason: Some("I'll do it myself".into()),
            },
            human(),
        )
        .unwrap();
    assert_eq!(
        kinds,
        vec![EventKind::CopilotRequestCancelled {
            reason: Some("I'll do it myself".into())
        }]
    );
    assert_eq!(b.task().copilot, None);
    let err = b
        .run(Command::CancelCopilotRequest { id, reason: None }, human())
        .unwrap_err();
    assert_eq!(err.rule(), "copilot.no_request");
    // A taken request is not cancelled: the session is ended by a release.
    let mut b = working();
    let err = b
        .run(
            Command::CancelCopilotRequest {
                id: b.id,
                reason: None,
            },
            human(),
        )
        .unwrap_err();
    assert_eq!(err.rule(), "invalid_state");

    // Cancelling the task takes the request with it.
    let mut b = requested();
    b.run(
        Command::Cancel {
            id: b.id,
            reason: None,
            expected_version: None,
        },
        human(),
    )
    .unwrap();
    assert_eq!(b.state(), TaskState::Cancelled);
    assert_eq!(b.task().copilot, None);
}
