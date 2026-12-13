//! T2.2: events and the projection are written together, or not at all.

mod common;

use common::{Harness, T0, agent, human, new_task};
use magent_core::{ClaimTarget, Command, EventKind, Rejection, TaskId, TaskPatch, TaskState};
use magent_store::{NewEvent, StoreError};
use time::Duration;

#[tokio::test]
async fn create_writes_one_event_and_the_projection_row() {
    let mut h = Harness::new().await;
    let id = h.create(new_task("Draft release notes for v1.3")).await;

    let task = h.store.task(id).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Queued);
    assert_eq!(task.version, 1);
    assert_eq!(task.created_by, human());

    let events = h.store.task_events(id).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].version, Some(1));
    assert_eq!(events[0].task_id, Some(id));
    assert_eq!(events[0].at, T0);
    assert!(matches!(events[0].kind, EventKind::TaskCreated { .. }));
}

#[tokio::test]
async fn append_returns_the_stored_events_with_seq_and_version() {
    let mut h = Harness::new().await;
    let id = h.create(new_task("one")).await;
    let ran = h
        .run(
            Command::Comment {
                id,
                body: "hi".into(),
            },
            human(),
        )
        .await
        .unwrap();
    let appended = ran.appended.unwrap();
    assert_eq!(appended.events.len(), 1);
    assert_eq!(appended.events[0].version, Some(2));
    assert_eq!(appended.task.as_ref().unwrap().version, 2);
    let stored = h.store.task_events(id).await.unwrap();
    assert_eq!(stored.last(), appended.events.last());
}

#[tokio::test]
async fn a_failed_append_leaves_neither_events_nor_projection() {
    // The second create's event goes in first, then its projection row
    // breaks UNIQUE(idempotency_key): the whole transaction rolls back.
    let mut h = Harness::new().await;
    let mut keyed = new_task("first");
    keyed.idempotency_key = Some("gh-issue-42".into());
    let first = h.create(keyed.clone()).await;
    let before = h.store.events().await.unwrap();

    keyed.title = "second".into();
    let err = h.run(Command::Create(keyed), human()).await.unwrap_err();
    assert!(
        matches!(&err, StoreError::IdempotencyKeyTaken { key } if key == "gh-issue-42"),
        "{err:?}"
    );
    assert_eq!(h.store.events().await.unwrap(), before);
    let tasks = h.store.tasks().await.unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].id, first);
    assert_eq!(
        h.store
            .task_by_idempotency_key("gh-issue-42")
            .await
            .unwrap()
            .map(|t| t.id),
        Some(first)
    );
}

#[tokio::test]
async fn a_stale_writer_is_refused_by_the_version_guard() {
    let mut h = Harness::new().await;
    let id = h.create(new_task("one")).await;
    let snapshot = h.store.task(id).await.unwrap().unwrap();
    let comment = |h: &mut Harness, body: &str| NewEvent {
        id: h.mint(),
        at: T0,
        actor: human(),
        kind: EventKind::CommentAdded { body: body.into() },
    };

    // Two writers both read version 1 and both decide a comment.
    let first = comment(&mut h, "first");
    let second = comment(&mut h, "second");
    h.store
        .append(Some(id), Some(&snapshot), vec![first])
        .await
        .unwrap();
    let err = h
        .store
        .append(Some(id), Some(&snapshot), vec![second])
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::VersionConflict { task } if task == id),
        "{err:?}"
    );

    let events = h.store.task_events(id).await.unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(h.store.task(id).await.unwrap().unwrap().version, 2);
}

#[tokio::test]
async fn concurrent_appends_on_one_version_let_exactly_one_through() {
    let mut h = Harness::new().await;
    let id = h.create(new_task("one")).await;
    let snapshot = h.store.task(id).await.unwrap().unwrap();
    let mut joins = Vec::new();
    for n in 0..20 {
        let store = h.store.clone();
        let snapshot = snapshot.clone();
        let event = NewEvent {
            id: h.mint(),
            at: T0,
            actor: human(),
            kind: EventKind::CommentAdded {
                body: format!("writer {n}"),
            },
        };
        joins.push(tokio::spawn(async move {
            store.append(Some(id), Some(&snapshot), vec![event]).await
        }));
    }
    let mut ok = 0;
    for join in joins {
        match join.await.unwrap() {
            Ok(_) => ok += 1,
            Err(StoreError::VersionConflict { .. }) => {}
            Err(other) => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(ok, 1);
    assert_eq!(h.store.task_events(id).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_refusal_writes_one_unversioned_event_and_leaves_the_task() {
    let mut h = Harness::new().await;
    let id = h.create(new_task("one")).await;
    let before = h.store.task(id).await.unwrap().unwrap();

    let ran = h
        .run(
            Command::Update {
                id,
                expected_version: 9,
                patch: TaskPatch {
                    title: Some("late".into()),
                    ..Default::default()
                },
            },
            human(),
        )
        .await
        .unwrap();
    assert_eq!(
        ran.rejected,
        Some(Rejection::VersionConflict {
            expected: 9,
            actual: 1
        })
    );
    let events = h.store.task_events(id).await.unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].version, None);
    assert_eq!(events[1].kind.name(), "command_rejected");
    assert_eq!(h.store.task(id).await.unwrap().unwrap(), before);
}

#[tokio::test]
async fn a_refusal_on_a_missing_task_has_no_task_id() {
    let mut h = Harness::new().await;
    let missing = TaskId(h.mint());
    let ran = h
        .run(
            Command::Cancel {
                id: missing,
                reason: None,
                expected_version: None,
            },
            human(),
        )
        .await
        .unwrap();
    assert_eq!(ran.rejected, Some(Rejection::TaskNotFound));
    let events = h.store.events().await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].task_id, None);
    assert!(h.store.tasks().await.unwrap().is_empty());
}

#[tokio::test]
async fn events_that_cannot_follow_the_task_are_refused_before_writing() {
    let mut h = Harness::new().await;
    let id = h.create(new_task("one")).await;
    let task = h.store.task(id).await.unwrap().unwrap();
    // A task_started on a queued task: apply refuses it.
    let event = NewEvent {
        id: h.mint(),
        at: T0,
        actor: agent("w"),
        kind: EventKind::TaskStarted {
            lease: magent_core::LeaseId(h.mint()),
        },
    };
    let err = h
        .store
        .append(Some(id), Some(&task), vec![event])
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Apply(_)), "{err:?}");
    assert_eq!(h.store.task_events(id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn bad_appends_are_refused() {
    let mut h = Harness::new().await;
    let id = h.create(new_task("one")).await;
    let task = h.store.task(id).await.unwrap().unwrap();
    let comment = NewEvent {
        id: h.mint(),
        at: T0,
        actor: human(),
        kind: EventKind::CommentAdded { body: "x".into() },
    };
    for (task_id, current, events) in [
        (Some(id), Some(&task), vec![]),
        (Some(TaskId(h.mint())), Some(&task), vec![comment.clone()]),
        (None, None, vec![comment.clone()]),
    ] {
        let err = h.store.append(task_id, current, events).await.unwrap_err();
        assert!(matches!(err, StoreError::InvalidAppend(_)), "{err:?}");
    }
}

#[tokio::test]
async fn the_leases_table_follows_the_lease_events() {
    let mut h = Harness::new().await;
    let worker = agent("release-notes-agent");
    let id = h.create(new_task("one")).await;
    assert_eq!(h.store.task_lease(id).await.unwrap(), None);

    h.run(
        Command::Claim {
            target: ClaimTarget::Task { id },
        },
        worker.clone(),
    )
    .await
    .unwrap();
    let live = h.store.task_lease(id).await.unwrap().unwrap();
    assert_eq!(live.worker.as_str(), "release-notes-agent");
    assert_eq!(live.expires_at, T0 + Duration::seconds(300));
    assert_eq!(live.last_heartbeat, None);
    assert_eq!(
        h.store.lease(live.lease).await.unwrap(),
        Some((id, live.clone()))
    );

    // A heartbeat moves the expiry; the first also writes task_started.
    h.advance(100);
    h.run(Command::Heartbeat { lease: live.lease }, worker.clone())
        .await
        .unwrap();
    let moved = h.store.task_lease(id).await.unwrap().unwrap();
    assert_eq!(moved.last_heartbeat, Some(T0 + Duration::seconds(100)));
    assert_eq!(moved.expires_at, T0 + Duration::seconds(400));
    assert_eq!(
        h.store.task(id).await.unwrap().unwrap().state,
        TaskState::InProgress
    );

    h.run(Command::Release { lease: live.lease }, worker)
        .await
        .unwrap();
    assert_eq!(h.store.task_lease(id).await.unwrap(), None);
    let err = h.store.touch_lease(live.lease, T0, T0).await.unwrap_err();
    assert!(matches!(err, StoreError::NoSuchLease { .. }), "{err:?}");
}

#[tokio::test]
async fn a_second_claim_from_the_same_read_is_refused() {
    let mut h = Harness::new().await;
    let id = h.create(new_task("one")).await;
    let task = h.store.task(id).await.unwrap().unwrap();
    let claim = |h: &mut Harness, worker: &str| NewEvent {
        id: h.mint(),
        at: T0,
        actor: agent(worker),
        kind: EventKind::TaskClaimed {
            worker: worker.into(),
            lease: magent_core::LeaseId(h.mint()),
            expires_at: T0 + Duration::seconds(300),
            worker_version: None,
            copilot: None,
        },
    };
    let a = claim(&mut h, "a");
    let b = claim(&mut h, "b");
    h.store
        .append(Some(id), Some(&task), vec![a])
        .await
        .unwrap();
    let err = h
        .store
        .append(Some(id), Some(&task), vec![b])
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::VersionConflict { .. }), "{err:?}");
    let live = h.store.task_lease(id).await.unwrap().unwrap();
    assert_eq!(live.worker.as_str(), "a");
}

#[tokio::test]
async fn next_queued_takes_the_highest_priority_then_the_oldest() {
    let mut h = Harness::new().await;
    let mut low = new_task("low");
    low.priority = 1;
    let mut high = new_task("high");
    high.priority = 9;
    let _low = h.create(low).await;
    let first_high = h.create(high.clone()).await;
    let _second_high = h.create(high).await;
    let mut other = new_task("other type");
    other.task_type = "triage".into();
    other.priority = 100;
    h.create(other).await;

    let next = h
        .store
        .next_queued(common::TASK_TYPE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.id, first_high);
    assert_eq!(h.store.next_queued("nothing").await.unwrap(), None);
}

/// Week 7: a full page of tasks the worker cannot take does not hide the
/// one behind it that it can.
#[tokio::test]
async fn next_queued_matching_looks_past_a_full_page_it_cannot_take() {
    let mut h = Harness::new().await;
    let gpu = magent_core::Selector::parse(["gpu=true"]).unwrap();
    for i in 0..magent_store::QUEUE_WINDOW {
        let mut task = new_task(&format!("gpu {i}"));
        task.requires = gpu.clone();
        h.create(task).await;
    }
    let plain = h.create(new_task("plain")).await;
    let types = [common::TASK_TYPE.to_string()];

    let next = h
        .store
        .next_queued_matching(&types, &magent_core::Labels::new())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.id, plain);
    let labels = magent_core::Labels::from([("gpu".to_string(), "false".to_string())]);
    let mut cpu_only = new_task("never");
    cpu_only.task_type = "triage".into();
    h.create(cpu_only).await;
    h.run(
        Command::Claim {
            target: ClaimTarget::Task { id: plain },
        },
        agent("a"),
    )
    .await
    .unwrap();
    assert_eq!(
        h.store.next_queued_matching(&types, &labels).await.unwrap(),
        None
    );
}

/// Change C: cancelling a claimed task deletes its lease row in the same
/// append, and the store can still say which cancel ended the lease.
#[tokio::test]
async fn a_cancel_ends_the_claim_with_the_task() {
    let mut h = Harness::new().await;
    let worker = agent("release-notes-agent");
    let id = h.create(new_task("one")).await;
    h.run(
        Command::Claim {
            target: ClaimTarget::Task { id },
        },
        worker,
    )
    .await
    .unwrap();
    let live = h.store.task_lease(id).await.unwrap().unwrap();
    assert_eq!(h.store.cancelled_lease(live.lease).await.unwrap(), None);

    let ran = h
        .run(
            Command::Cancel {
                id,
                reason: Some("not needed".into()),
                expected_version: None,
            },
            human(),
        )
        .await
        .unwrap();
    assert_eq!(
        ran.appended.unwrap().events[0].kind,
        EventKind::TaskCancelled {
            reason: Some("not needed".into()),
            lease: Some(live.lease),
        }
    );
    assert_eq!(h.store.task_lease(id).await.unwrap(), None);
    assert_eq!(h.store.lease(live.lease).await.unwrap(), None);
    assert_eq!(h.store.cancelled_lease(live.lease).await.unwrap(), Some(id));
    let task = h.store.task(id).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Cancelled);
    assert_eq!(task.holder, None);
    assert!(h.store.check_projection().await.unwrap().is_empty());
}

/// The approval gate's columns: the submission while a result awaits
/// review, the feedback once it is rejected, both as the log folds them.
#[tokio::test]
async fn the_projection_keeps_the_submission_and_the_feedback() {
    let mut h = Harness::new().await;
    let worker = agent("release-notes-agent");
    let id = h.create(new_task("one")).await;
    h.run(
        Command::Claim {
            target: ClaimTarget::Task { id },
        },
        worker.clone(),
    )
    .await
    .unwrap();
    let lease = h.store.task_lease(id).await.unwrap().unwrap().lease;
    h.run(
        Command::Submit {
            lease,
            result: serde_json::json!({ "markdown": "# v1.3" }),
            transcripts: Vec::new(),
        },
        worker.clone(),
    )
    .await
    .unwrap();
    let task = h.store.task(id).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::AwaitingApproval);
    let submission = task.submission.unwrap();
    assert_eq!(submission.by, worker);
    assert_eq!(submission.worker.as_str(), "release-notes-agent");

    h.run(
        Command::Reject {
            id,
            feedback: "Group the fixes by component".into(),
        },
        human(),
    )
    .await
    .unwrap();
    let task = h.store.task(id).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Queued);
    assert_eq!(task.submission, None);
    assert_eq!(
        task.feedback.as_deref(),
        Some("Group the fixes by component")
    );
    assert!(h.store.check_projection().await.unwrap().is_empty());
    let rebuilt = h.store.replay().await.unwrap();
    assert_eq!(rebuilt, vec![task]);
}
