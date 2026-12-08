//! T4.1: the task commands through the handler. Idempotent create is new on
//! Day 4; the other rules (version check, frozen claimed tasks, input
//! checks) live in `decide` and `authorize` and are tested end to end over
//! HTTP in `http_api.rs`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use magent_core::{
    Actor, ClaimTarget, Command, EventKind, NewTask, Source, Task, TaskPatch, TaskState, WorkerId,
};
use magent_server::{App, Config, FakeClock, Outcome};
use serde_json::json;
use tempfile::TempDir;
use time::OffsetDateTime;

const TYPE: &str = "release-notes.draft";

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

async fn app() -> (App, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let config = Config {
        database: dir.path().join("board.sqlite"),
        policies: repo("policies"),
        workers: Some(repo("fixtures/workers.dev.yaml")),
        tokens: Some(repo("fixtures/tokens.dev.yaml")),
    };
    (App::open(&config, clock).await.unwrap(), dir)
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

/// D4: a claimed task is frozen: no update or cancel until it is released.
/// Comments still go through: they do not change the task's fields.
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
    let cancel = Command::Cancel {
        id: task.id,
        reason: None,
    };
    for command in [update, cancel] {
        match app.handle(human(), command).await.unwrap() {
            Outcome::Refused { refusal, .. } => assert_eq!(refusal.rule(), "invalid_state"),
            other => panic!("{other:?}"),
        }
    }
    let comment = Command::Comment {
        id: task.id,
        body: "how is it going?".to_owned(),
    };
    let after = created(app.handle(human(), comment).await.unwrap());
    assert_eq!(after.state, TaskState::Claimed);
    assert_eq!(after.priority, 0);
}
