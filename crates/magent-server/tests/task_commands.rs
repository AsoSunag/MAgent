//! T4.1: the task commands through the handler. Idempotent create is new on
//! Day 4; the other rules (version check, frozen claimed tasks, input
//! checks) live in `decide` and `authorize` and are tested end to end over
//! HTTP in `http_api.rs`.

mod common;

use std::sync::Arc;

use common::{TYPE, register_workers, repo};
use magent_core::{
    Actor, ClaimTarget, Command, EventKind, NewTask, Source, Task, TaskPatch, TaskState, WorkerId,
};
use magent_server::{App, Config, FakeClock, Outcome, Principal, refusal_status};
use serde_json::json;
use tempfile::TempDir;
use time::OffsetDateTime;

async fn app() -> (App, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies: repo("policies"),
        pools: None,
    };
    let app = App::open(&config, clock).await.unwrap();
    register_workers(&app).await;
    (app, dir)
}

fn human() -> Actor {
    Actor::human("gautier")
}

fn agent() -> Actor {
    Actor::Agent {
        worker: WorkerId::from("release-notes-agent"),
        version: "0.1.0".to_owned(),
    }
}

fn keyed(key: &str, title: &str) -> Command {
    Command::Create(NewTask {
        requires: Default::default(),
        task_type: TYPE.to_owned(),
        title: title.to_owned(),
        inputs: json!({"range": "v1.2..v1.3"}),
        deps: vec![],
        parent: None,
        priority: 0,
        source: Source::system("github"),
        idempotency_key: Some(key.to_owned()),
    })
}

#[track_caller]
fn created(outcome: Outcome) -> Task {
    match outcome {
        Outcome::Accepted {
            task: Some(task), ..
        } => task,
        other => panic!("expected a new task, got {other:?}"),
    }
}

/// D4: a repeated idempotency key returns the task the first create made,
/// as it is now, and writes nothing.
#[tokio::test]
async fn a_repeated_key_returns_the_task_and_writes_nothing() {
    let (app, _dir) = app().await;
    let first = created(app.handle(human(), keyed("gh-42", "First")).await.unwrap());
    let comment = Command::Comment {
        id: first.id,
        body: "noted".to_owned(),
    };
    app.handle(human(), comment).await.unwrap();
    let events = app.store().events().await.unwrap().len();

    // A different title: the key alone identifies the request.
    match app.handle(human(), keyed("gh-42", "Second")).await.unwrap() {
        Outcome::Existing { task } => {
            assert_eq!(task.id, first.id);
            assert_eq!(task.title, "First");
            assert_eq!(task.version, 2, "the task as it is now");
        }
        other => panic!("expected the existing task, got {other:?}"),
    }
    assert_eq!(app.store().events().await.unwrap().len(), events);
    assert_eq!(app.store().tasks().await.unwrap().len(), 1);

    // Another key makes another task.
    let other = created(app.handle(human(), keyed("gh-43", "Other")).await.unwrap());
    assert_ne!(other.id, first.id);
}

/// The key is checked after the policy: an actor who may not create is
/// refused, and does not learn which task holds the key.
#[tokio::test]
async fn a_repeated_key_is_still_authorised() {
    let (app, _dir) = app().await;
    created(app.handle(human(), keyed("gh-42", "First")).await.unwrap());
    match app.handle(agent(), keyed("gh-42", "First")).await.unwrap() {
        Outcome::Refused { refusal, event } => {
            assert_eq!(refusal.rule(), "policy.actor_kind");
            assert_eq!(event.task_id, None);
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// Creates racing on one key make one task, and every caller gets it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_creates_with_one_key_make_one_task() {
    let (app, _dir) = app().await;
    let handles: Vec<_> = (0..10)
        .map(|n| {
            let app = app.clone();
            tokio::spawn(async move {
                app.handle(human(), keyed("gh-race", &format!("Racer {n}")))
                    .await
                    .unwrap()
            })
        })
        .collect();
    let mut ids = Vec::new();
    let mut new = 0;
    for handle in handles {
        match handle.await.unwrap() {
            Outcome::Accepted {
                task: Some(task), ..
            } => {
                new += 1;
                ids.push(task.id);
            }
            Outcome::Existing { task } => ids.push(task.id),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(new, 1, "exactly one create wins");
    ids.dedup();
    assert_eq!(ids.len(), 1, "every caller gets the same task");
    assert_eq!(app.store().tasks().await.unwrap().len(), 1);
    let created = app
        .store()
        .events()
        .await
        .unwrap()
        .into_iter()
        .filter(|e| matches!(e.kind, EventKind::TaskCreated { .. }))
        .count();
    assert_eq!(created, 1);
    assert!(app.store().check_projection().await.unwrap().is_empty());
}

/// D4: a claimed task is frozen: no update until it is released. Comments
/// still go through: they do not change the task's fields. A cancel ends
/// the claim (change C, after the comment here; see leases.rs).
#[tokio::test]
async fn a_claimed_task_takes_comments_but_no_changes() {
    let (app, _dir) = app().await;
    let task = created(app.handle(human(), keyed("k", "Frozen")).await.unwrap());
    let claim = Command::Claim {
        target: ClaimTarget::Task { id: task.id },
    };
    let held = created(app.handle(agent(), claim).await.unwrap());
    assert_eq!(held.state, TaskState::Claimed);

    let update = Command::Update {
        id: task.id,
        expected_version: held.version,
        patch: TaskPatch {
            priority: Some(5),
            ..TaskPatch::default()
        },
    };
    match app.handle(human(), update).await.unwrap() {
        Outcome::Refused { refusal, .. } => assert_eq!(refusal.rule(), "invalid_state"),
        other => panic!("{other:?}"),
    }
    let comment = Command::Comment {
        id: task.id,
        body: "how is it going?".to_owned(),
    };
    let after = created(app.handle(human(), comment).await.unwrap());
    assert_eq!(after.state, TaskState::Claimed);
    assert_eq!(after.priority, 0);
}

/// Change B (week 2): only the task's creator or an admin may update or
/// cancel it. Another person, or a connector, is refused with 403 and a
/// `command_rejected` on the task, even though the create rule lets their
/// kind create.
#[tokio::test]
async fn only_creator_or_admin_updates_and_cancels() {
    let (app, _dir) = app().await;
    let connector = Actor::Connector {
        name: "github".to_owned(),
    };
    let other_human = Actor::human("someone-else");
    let update = |task: &Task| Command::Update {
        id: task.id,
        expected_version: task.version,
        patch: TaskPatch {
            priority: Some(task.priority + 1),
            ..TaskPatch::default()
        },
    };
    let cancel = |task: &Task| Command::Cancel {
        id: task.id,
        reason: Some("not needed".to_owned()),
        expected_version: None,
    };

    // The creator updates, and so does the creator through a worker record.
    let mine = created(app.handle(human(), keyed("b-1", "Mine")).await.unwrap());
    let mine = created(app.handle(human(), update(&mine)).await.unwrap());
    let through_record = Actor::Human {
        id: "gautier".to_owned(),
        worker: Some(WorkerId::from("gautier")),
    };
    let mine = created(app.handle(through_record, update(&mine)).await.unwrap());
    assert_eq!(mine.priority, 2);

    // Others are refused, and the refusal is on the task's record.
    for actor in [other_human.clone(), connector.clone()] {
        for command in [update(&mine), cancel(&mine)] {
            match app.handle(actor.clone(), command).await.unwrap() {
                Outcome::Refused { refusal, event } => {
                    assert_eq!(refusal.rule(), "policy.not_creator");
                    assert_eq!(refusal_status(&refusal).as_u16(), 403);
                    assert_eq!(event.task_id, Some(mine.id));
                    assert_eq!(event.actor, actor);
                    assert!(matches!(event.kind, EventKind::CommandRejected { .. }));
                }
                other => panic!("{actor:?}: expected a refusal, got {other:?}"),
            }
        }
    }
    let unchanged = app.store().task(mine.id).await.unwrap().unwrap();
    assert_eq!(unchanged.version, mine.version);

    // An admin may change anyone's task.
    let mine = created(
        app.handle_as(Principal::admin(), update(&mine))
            .await
            .unwrap(),
    );
    assert_eq!(mine.priority, 3);
    let cancelled = created(
        app.handle_as(Principal::admin(), cancel(&mine))
            .await
            .unwrap(),
    );
    assert_eq!(cancelled.state, TaskState::Cancelled);

    // A connector's task is the connector's: it may cancel it, a person not.
    let theirs = created(
        app.handle(connector.clone(), keyed("b-2", "Theirs"))
            .await
            .unwrap(),
    );
    match app.handle(human(), cancel(&theirs)).await.unwrap() {
        Outcome::Refused { refusal, .. } => assert_eq!(refusal.rule(), "policy.not_creator"),
        other => panic!("{other:?}"),
    }
    let cancelled = created(app.handle(connector, cancel(&theirs)).await.unwrap());
    assert_eq!(cancelled.state, TaskState::Cancelled);
}

/// Week 4, T1.1 (D4): a cancel that names a version is refused once the task
/// has moved on, exactly as an update is: 409, `version_conflict`, a
/// `command_rejected` on the task, and the claim is kept. This is the
/// intake's race: it reads a queued task, a worker claims it, then the
/// intake's cancel arrives. A cancel with the current version, or with none,
/// still cancels.
#[tokio::test]
async fn stale_cancel_is_refused() {
    let (app, _dir) = app().await;
    let connector = Actor::Connector {
        name: "github".to_owned(),
    };
    let read = created(
        app.handle(connector.clone(), keyed("gh-7", "Raced"))
            .await
            .unwrap(),
    );
    assert_eq!(read.state, TaskState::Queued);

    // A worker claims between the intake's read and its cancel.
    let claim = Command::Claim {
        target: ClaimTarget::Task { id: read.id },
    };
    let held = created(app.handle(agent(), claim).await.unwrap());
    assert_eq!(held.state, TaskState::Claimed);
    assert!(held.version > read.version);

    let stale = Command::Cancel {
        id: read.id,
        reason: Some("issue closed".to_owned()),
        expected_version: Some(read.version),
    };
    match app.handle(connector.clone(), stale).await.unwrap() {
        Outcome::Refused { refusal, event } => {
            assert_eq!(refusal.rule(), "version_conflict");
            assert_eq!(refusal_status(&refusal).as_u16(), 409);
            assert_eq!(event.task_id, Some(read.id));
            assert!(matches!(event.kind, EventKind::CommandRejected { .. }));
        }
        other => panic!("expected a version conflict, got {other:?}"),
    }
    let kept = app.store().task(read.id).await.unwrap().unwrap();
    assert_eq!(kept.state, TaskState::Claimed);
    assert_eq!(kept.version, held.version);

    // With the version just read, the cancel goes through and ends the claim.
    let current = Command::Cancel {
        id: read.id,
        reason: Some("issue closed".to_owned()),
        expected_version: Some(kept.version),
    };
    let cancelled = created(app.handle(connector.clone(), current).await.unwrap());
    assert_eq!(cancelled.state, TaskState::Cancelled);

    // No version: the week 1 to 3 behaviour, whatever the version is.
    let other = created(
        app.handle(connector.clone(), keyed("gh-8", "Plain"))
            .await
            .unwrap(),
    );
    let comment = Command::Comment {
        id: other.id,
        body: "bumps the version".to_owned(),
    };
    app.handle(connector.clone(), comment).await.unwrap();
    let plain = Command::Cancel {
        id: other.id,
        reason: None,
        expected_version: None,
    };
    let cancelled = created(app.handle(connector, plain).await.unwrap());
    assert_eq!(cancelled.state, TaskState::Cancelled);
}
