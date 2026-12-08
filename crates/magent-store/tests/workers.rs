//! Week 2, T1.1 and T1.2: worker streams in the log, the workers
//! projection, and the tokens table.

mod common;

use common::{Harness, new_worker};
use magent_core::{ApplyError, EventKind, Stream, WorkerId, WorkerKind, WorkerStatus};
use magent_store::{StoreError, TokenOwner};

const AGENT: &str = "release-notes-agent";

fn hash(c: char) -> String {
    c.to_string().repeat(64)
}

#[tokio::test]
async fn a_registration_is_an_event_and_a_row() {
    let mut h = Harness::new().await;
    let worker = h
        .register(new_worker(
            AGENT,
            WorkerKind::Agent,
            &["release-notes.draft"],
        ))
        .await;
    assert_eq!(worker.status, WorkerStatus::Active);
    assert_eq!(worker.revision, 1);
    assert_eq!(
        h.store.worker(&worker.id).await.unwrap(),
        Some(worker.clone())
    );

    let events = h.store.worker_events(&worker.id).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].stream(), Stream::Worker);
    assert_eq!(events[0].worker_id, Some(worker.id.clone()));
    assert_eq!(events[0].task_id, None);
    assert_eq!(events[0].version, Some(1));

    // The task log is unchanged; the whole log has the registration.
    assert!(h.store.events().await.unwrap().is_empty());
    assert_eq!(h.store.log().await.unwrap(), events);
}

#[tokio::test]
async fn a_worker_registers_once() {
    let mut h = Harness::new().await;
    let new = new_worker(AGENT, WorkerKind::Agent, &[]);
    h.register(new.clone()).await;
    // Decided against a stale read (no worker), the second registration
    // loses on the stream's version.
    let event_id = h.mint();
    let err = h
        .store
        .append_worker(
            &new.id,
            None,
            vec![magent_store::NewEvent {
                id: event_id,
                at: h.now,
                actor: magent_core::Actor::System,
                kind: EventKind::WorkerRegistered {
                    worker: new.clone(),
                },
            }],
            None,
            || unreachable!("no disable, no lease to release"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::WorkerConflict { ref worker } if *worker == new.id),
        "{err:?}"
    );
    // Against the current worker, it does not fold at all.
    let err = h
        .worker_events(
            AGENT,
            vec![EventKind::WorkerRegistered { worker: new }],
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Apply(ApplyError::WorkerExists)),
        "{err:?}"
    );
    assert_eq!(h.store.log().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_stale_worker_append_writes_nothing() {
    let mut h = Harness::new().await;
    let before = h.register(new_worker(AGENT, WorkerKind::Agent, &[])).await;
    h.worker_events(
        AGENT,
        vec![EventKind::WorkerDisabled { reason: None }],
        None,
    )
    .await
    .unwrap();
    let event_id = h.mint();
    let err = h
        .store
        .append_worker(
            &before.id,
            Some(&before),
            vec![magent_store::NewEvent {
                id: event_id,
                at: h.now,
                actor: magent_core::Actor::System,
                kind: EventKind::WorkerCapabilitiesChanged {
                    capabilities: vec!["x".into()],
                },
            }],
            None,
            || unreachable!("no disable, no lease to release"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::WorkerConflict { .. }), "{err:?}");
    let now = h.store.worker(&before.id).await.unwrap().unwrap();
    assert_eq!(now.status, WorkerStatus::Disabled);
    assert!(now.capabilities.is_empty());
}

#[tokio::test]
async fn worker_events_follow_the_workers_rules() {
    let mut h = Harness::new().await;
    // No events for a worker that is not registered.
    let err = h
        .worker_events(AGENT, vec![EventKind::WorkerEnabled], None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Apply(ApplyError::NoWorker { .. })),
        "{err:?}"
    );

    h.register(new_worker(AGENT, WorkerKind::Agent, &[])).await;
    for (kind, what) in [
        (EventKind::WorkerEnabled, "already active"),
        (
            EventKind::WorkerVersionChanged {
                from: "9.9.9".into(),
                to: "1.0.0".into(),
            },
            "version on record",
        ),
    ] {
        let err = h.worker_events(AGENT, vec![kind], None).await.unwrap_err();
        assert!(err.to_string().contains(what), "{what}: {err}");
    }
    // A task event cannot go into a worker stream.
    let err = h
        .worker_events(
            AGENT,
            vec![EventKind::CommentAdded { body: "x".into() }],
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Apply(ApplyError::WrongStream { .. })),
        "{err:?}"
    );
    assert_eq!(
        h.store.log().await.unwrap().len(),
        1,
        "nothing else written"
    );
}

#[tokio::test]
async fn a_rotation_issues_a_token_and_revokes_the_last() {
    let mut h = Harness::new().await;
    h.register(new_worker(AGENT, WorkerKind::Agent, &[])).await;
    let id = WorkerId::from(AGENT);

    let first = h.rotate(AGENT, &hash('a')).await;
    let stored = h.store.token(&hash('a')).await.unwrap().unwrap();
    assert_eq!(stored.id, first);
    assert_eq!(stored.owner, TokenOwner::Worker(id.clone()));

    let second = h.rotate(AGENT, &hash('b')).await;
    assert_eq!(h.store.token(&hash('a')).await.unwrap(), None, "revoked");
    assert_eq!(h.store.token(&hash('b')).await.unwrap().unwrap().id, second);
    assert_eq!(h.store.worker(&id).await.unwrap().unwrap().revision, 3);

    // The log names the token, never its hash.
    let log = serde_json::to_string(&h.store.log().await.unwrap()).unwrap();
    assert!(log.contains(&second.to_string()));
    assert!(!log.contains(&hash('b')));
}

#[tokio::test]
async fn a_token_hash_goes_with_exactly_one_rotation() {
    let mut h = Harness::new().await;
    h.register(new_worker(AGENT, WorkerKind::Agent, &[])).await;
    let token = magent_core::TokenId(h.mint());
    let rotate = || EventKind::WorkerTokenRotated { token };

    for (kinds, hash) in [
        (vec![rotate()], None),
        (
            vec![EventKind::WorkerDisabled { reason: None }],
            Some(hash('a')),
        ),
        (vec![rotate(), rotate()], Some(hash('a'))),
    ] {
        let err = h
            .worker_events(AGENT, kinds, hash.as_deref())
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::InvalidAppend(_)), "{err:?}");
    }
    // The same secret cannot be issued twice, to anyone.
    h.rotate(AGENT, &hash('a')).await;
    h.register(new_worker("other", WorkerKind::Agent, &[]))
        .await;
    let token = magent_core::TokenId(h.mint());
    let err = h
        .worker_events(
            "other",
            vec![EventKind::WorkerTokenRotated { token }],
            Some(&hash('a')),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::TokenTaken), "{err:?}");
}

#[tokio::test]
async fn the_admin_token_is_stored_once() {
    let mut h = Harness::new().await;
    let first = magent_core::TokenId(h.mint());
    assert!(
        h.store
            .bootstrap_admin_token(first, &hash('a'), h.now)
            .await
            .unwrap()
    );
    let second = magent_core::TokenId(h.mint());
    assert!(
        !h.store
            .bootstrap_admin_token(second, &hash('b'), h.now)
            .await
            .unwrap()
    );

    let stored = h.store.token(&hash('a')).await.unwrap().unwrap();
    assert_eq!(stored.id, first);
    assert_eq!(stored.owner, TokenOwner::Admin);
    assert_eq!(h.store.token(&hash('b')).await.unwrap(), None);
    // No event: the admin role has no stream.
    assert!(h.store.log().await.unwrap().is_empty());
}

/// Week 2 T2.2: disabling a worker revokes its tokens and, in the same
/// transaction, releases every lease it holds as System; another worker's
/// lease is left alone.
#[tokio::test]
async fn a_disable_revokes_tokens_and_releases_leases() {
    let mut h = Harness::new().await;
    h.register(new_worker(AGENT, WorkerKind::Agent, &["notes"]))
        .await;
    h.register(new_worker("other-agent", WorkerKind::Agent, &["notes"]))
        .await;
    h.rotate(AGENT, &hash('a')).await;
    let held = [
        h.create(common::new_task("one")).await,
        h.create(common::new_task("two")).await,
    ];
    let kept = h.create(common::new_task("three")).await;
    for (task, worker) in [(held[0], AGENT), (held[1], AGENT), (kept, "other-agent")] {
        let claim = magent_core::Command::Claim {
            target: magent_core::ClaimTarget::Task { id: task },
        };
        let ran = h.run(claim, common::agent(worker)).await.unwrap();
        assert!(ran.rejected.is_none(), "{:?}", ran.rejected);
    }

    let appended = h
        .worker_events(
            AGENT,
            vec![EventKind::WorkerDisabled {
                reason: Some("retired".into()),
            }],
            None,
        )
        .await
        .unwrap();
    assert_eq!(appended.worker.unwrap().status, WorkerStatus::Disabled);
    assert_eq!(h.store.token(&hash('a')).await.unwrap(), None, "revoked");

    let mut released: Vec<_> = appended
        .released
        .iter()
        .map(|e| e.task_id.unwrap())
        .collect();
    released.sort();
    let mut want = held.to_vec();
    want.sort();
    assert_eq!(released, want);
    for event in &appended.released {
        assert_eq!(event.actor, magent_core::Actor::System);
        assert!(matches!(
            &event.kind,
            EventKind::LeaseReleased { reason: Some(r), .. } if r == magent_store::WORKER_DISABLED
        ));
        assert_eq!(event.at, h.now);
        assert!(event.id > appended.events[0].id, "ids follow the disable's");
        assert_eq!(event.version, Some(3), "created, claimed, released");
    }
    for task in held {
        let task = h.store.task(task).await.unwrap().unwrap();
        assert_eq!(task.state, magent_core::TaskState::Queued);
        assert_eq!(task.holder, None);
        assert_eq!(h.store.task_lease(task.id).await.unwrap(), None);
    }
    let kept = h.store.task(kept).await.unwrap().unwrap();
    assert_eq!(kept.holder, Some(WorkerId::from("other-agent")));
    assert!(h.store.task_lease(kept.id).await.unwrap().is_some());

    // The log replays to the same projection.
    assert!(h.store.check_projection().await.unwrap().is_empty());

    // A disable with nothing held releases nothing.
    h.worker_events(AGENT, vec![EventKind::WorkerEnabled], None)
        .await
        .unwrap();
    let again = h
        .worker_events(
            AGENT,
            vec![EventKind::WorkerDisabled { reason: None }],
            None,
        )
        .await
        .unwrap();
    assert!(again.released.is_empty());
}
