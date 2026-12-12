//! T2.3: replaying the log rebuilds the tasks table exactly, and every task
//! event bumps its task's version by one. Week 2: the same for the workers
//! table and the worker streams.

mod common;

use std::collections::BTreeMap;

use common::{Harness, agent, busy_board, busy_registry, human, new_task};
use magent_core::{Actor, Autonomy, ClaimTarget, Command, LeaseId, TaskId, TaskPatch};
use magent_store::{ProjectionDiff, Store, StoreError};
use proptest::prelude::*;
use serde_json::json;
use sqlx::{Connection, Row, SqliteConnection};
use ulid::Ulid;

/// Every row of `tasks`, every column as SQLite stores it.
async fn raw_rows(store_dir: &tempfile::TempDir) -> Vec<Vec<Option<String>>> {
    let url = format!("sqlite://{}", store_dir.path().join("board.db").display());
    let mut conn = SqliteConnection::connect(&url).await.unwrap();
    let rows = sqlx::query(
        "SELECT id, task_type, title, inputs, deps, parent, state, CAST(priority AS TEXT), \
         source, idempotency_key, created_by, holder, CAST(version AS TEXT) \
         FROM tasks ORDER BY id",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    rows.iter()
        .map(|row| (0..13).map(|i| row.get::<Option<String>, _>(i)).collect())
        .collect()
}

async fn tamper(store_dir: &tempfile::TempDir, sql: &str) {
    let url = format!("sqlite://{}", store_dir.path().join("board.db").display());
    let mut conn = SqliteConnection::connect(&url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(&mut conn)
        .await
        .unwrap();
}

/// The SOW's D1 checks, on whatever the store holds now.
async fn assert_replay_is_exact(h: &Harness) {
    let live = h.store.tasks().await.unwrap();
    let rows_before = raw_rows(&h.dir).await;

    assert_eq!(
        h.store.check_projection().await.unwrap(),
        ProjectionDiff::default()
    );
    assert_eq!(h.store.replay().await.unwrap(), live);

    let written = h.store.rebuild_projection().await.unwrap();
    assert_eq!(written.tasks, live.len());
    assert_eq!(raw_rows(&h.dir).await, rows_before, "rebuilt rows differ");
    assert_eq!(h.store.tasks().await.unwrap(), live);
}

/// Each task's version is the number of its task events, and those events
/// carry versions 1, 2, 3 ... in log order; refusals carry none.
async fn assert_versions_count_events(store: &Store) {
    let mut per_task: BTreeMap<TaskId, Vec<Option<u64>>> = BTreeMap::new();
    for event in store.events().await.unwrap() {
        if let Some(id) = event.task_id {
            per_task.entry(id).or_default().push(event.version);
        } else {
            assert_eq!(event.version, None, "an event with no task has a version");
        }
    }
    let tasks = store.tasks().await.unwrap();
    for task in &tasks {
        let versions: Vec<u64> = per_task[&task.id].iter().flatten().copied().collect();
        let expected: Vec<u64> = (1..=task.version).collect();
        assert_eq!(versions, expected, "task {}", task.id);
    }
    // Every versioned event belongs to a task in the table.
    for (id, versions) in &per_task {
        if versions.iter().any(Option::is_some) {
            assert!(
                tasks.iter().any(|t| t.id == *id),
                "events for missing task {id}"
            );
        }
    }
}

#[tokio::test]
async fn replay_rebuilds_tasks_exactly() {
    let h = busy_board().await;
    assert_eq!(h.store.tasks().await.unwrap().len(), 3);
    assert_replay_is_exact(&h).await;
}

#[tokio::test]
async fn version_increments_per_event() {
    let h = busy_board().await;
    assert_versions_count_events(&h.store).await;
    // Spot-check one task by hand: create, comment, claim, expire, claim,
    // started (first heartbeat; the second writes nothing), submit.
    let tasks = h.store.tasks().await.unwrap();
    let a = &tasks[0];
    let kinds: Vec<&str> = h
        .store
        .task_events(a.id)
        .await
        .unwrap()
        .iter()
        .filter(|e| e.version.is_some())
        .map(|e| e.kind.name())
        .collect();
    assert_eq!(
        kinds,
        [
            "task_created",
            "comment_added",
            "task_claimed",
            "lease_expired",
            "task_claimed",
            "task_started",
            "result_submitted"
        ]
    );
    assert_eq!(a.version, 7);
}

#[tokio::test]
async fn check_projection_finds_each_kind_of_drift_and_rebuild_repairs_it() {
    let h = busy_board().await;
    let tasks = h.store.tasks().await.unwrap();
    let (a, b) = (tasks[0].id, tasks[1].id);

    tamper(
        &h.dir,
        &format!("UPDATE tasks SET priority = 99 WHERE id = '{a}'"),
    )
    .await;
    tamper(&h.dir, &format!("DELETE FROM tasks WHERE id = '{b}'")).await;
    let ghost = tasks[2].clone();
    let ghost_id = TaskId(Ulid::from_parts(1_796_720_400_000, 99_999));
    tamper(
        &h.dir,
        &format!(
            "INSERT INTO tasks (id, task_type, title, inputs, deps, parent, state, priority, \
             source, idempotency_key, created_by, holder, version) \
             SELECT '{ghost_id}', task_type, title, inputs, deps, parent, state, priority, \
             source, NULL, created_by, holder, version FROM tasks WHERE id = '{}'",
            ghost.id
        ),
    )
    .await;

    let diff = h.store.check_projection().await.unwrap();
    assert_eq!(
        diff,
        ProjectionDiff {
            missing: vec![b],
            extra: vec![ghost_id],
            changed: vec![a],
            ..ProjectionDiff::default()
        }
    );
    assert!(!diff.is_empty());

    assert_eq!(h.store.rebuild_projection().await.unwrap().tasks, 3);
    assert!(h.store.check_projection().await.unwrap().is_empty());
    assert_eq!(h.store.tasks().await.unwrap(), tasks);
}

#[tokio::test]
async fn a_damaged_log_fails_replay_instead_of_folding_wrong() {
    let h = busy_board().await;
    // Drop the append-only trigger to simulate damage done outside the app.
    tamper(&h.dir, "DROP TRIGGER events_no_delete").await;
    tamper(
        &h.dir,
        "DELETE FROM events WHERE seq = (SELECT MIN(seq) FROM events WHERE kind = 'task_claimed')",
    )
    .await;
    let err = h.store.replay().await.unwrap_err();
    assert!(matches!(err, StoreError::Replay { .. }), "{err:?}");
    let err = h.store.rebuild_projection().await.unwrap_err();
    assert!(matches!(err, StoreError::Replay { .. }), "{err:?}");
    // The failed rebuild rolled back: the projection is still there.
    assert_eq!(h.store.tasks().await.unwrap().len(), 3);
}

// --- property test: random command sequences ---

/// One step of a random session. Slots name tasks by creation order, so
/// shrinking keeps the sequence meaningful.
#[derive(Debug, Clone)]
enum Op {
    Create {
        priority: i32,
        key: Option<u8>,
        dep: Option<u8>,
        empty_title: bool,
    },
    Update {
        slot: u8,
        stale: bool,
        priority: i32,
    },
    Cancel {
        slot: u8,
    },
    Comment {
        slot: u8,
        empty: bool,
    },
    Claim {
        slot: u8,
        who: u8,
    },
    ClaimNext {
        who: u8,
    },
    Heartbeat {
        slot: u8,
        who: u8,
    },
    Release {
        slot: u8,
        who: u8,
    },
    Submit {
        slot: u8,
        who: u8,
        autonomous: bool,
    },
    Expire {
        slot: u8,
    },
    Advance {
        seconds: u16,
    },
}

fn op() -> impl Strategy<Value = Op> {
    let slot = 0u8..4;
    let who = 0u8..3;
    prop_oneof![
        3 => (-2i32..3, proptest::option::of(0u8..2), proptest::option::of(0u8..4), proptest::bool::weighted(0.05))
            .prop_map(|(priority, key, dep, empty_title)| Op::Create { priority, key, dep, empty_title }),
        1 => (slot.clone(), proptest::bool::weighted(0.3), -2i32..3)
            .prop_map(|(slot, stale, priority)| Op::Update { slot, stale, priority }),
        1 => slot.clone().prop_map(|slot| Op::Cancel { slot }),
        1 => (slot.clone(), proptest::bool::weighted(0.1)).prop_map(|(slot, empty)| Op::Comment { slot, empty }),
        2 => (slot.clone(), who.clone()).prop_map(|(slot, who)| Op::Claim { slot, who }),
        1 => who.clone().prop_map(|who| Op::ClaimNext { who }),
        2 => (slot.clone(), who.clone()).prop_map(|(slot, who)| Op::Heartbeat { slot, who }),
        1 => (slot.clone(), who.clone()).prop_map(|(slot, who)| Op::Release { slot, who }),
        1 => (slot.clone(), who.clone(), any::<bool>())
            .prop_map(|(slot, who, autonomous)| Op::Submit { slot, who, autonomous }),
        1 => slot.prop_map(|slot| Op::Expire { slot }),
        1 => (0u16..700).prop_map(|seconds| Op::Advance { seconds }),
    ]
}

fn actor(who: u8) -> Actor {
    match who {
        0 => human(),
        1 => agent("worker-a"),
        _ => agent("worker-b"),
    }
}

struct Session {
    h: Harness,
    /// Task ids by creation order.
    slots: Vec<TaskId>,
    /// The last lease seen on each task, live or not, so stale leases get
    /// used too.
    leases: BTreeMap<TaskId, LeaseId>,
}

impl Session {
    fn task(&self, slot: u8) -> TaskId {
        self.slots
            .get(usize::from(slot))
            .copied()
            .unwrap_or(TaskId(Ulid::from_parts(1, u128::from(slot))))
    }

    async fn lease(&mut self, slot: u8) -> LeaseId {
        let id = self.task(slot);
        if let Some(live) = self.h.store.task_lease(id).await.unwrap() {
            self.leases.insert(id, live.lease);
        }
        self.leases
            .get(&id)
            .copied()
            .unwrap_or(LeaseId(Ulid::from_parts(2, u128::from(slot))))
    }

    async fn step(&mut self, op: Op) {
        let (cmd, actor) = match op {
            Op::Create {
                priority,
                key,
                dep,
                empty_title,
            } => {
                let mut new = new_task(if empty_title { "  " } else { "task" });
                new.priority = priority;
                new.idempotency_key = key.map(|k| format!("key-{k}"));
                new.deps = dep.map(|d| self.task(d)).into_iter().collect();
                (Command::Create(new), human())
            }
            Op::Update {
                slot,
                stale,
                priority,
            } => {
                let id = self.task(slot);
                let version = self
                    .h
                    .store
                    .task(id)
                    .await
                    .unwrap()
                    .map_or(1, |t| t.version);
                let patch = TaskPatch {
                    priority: Some(priority),
                    inputs: Some(json!({ "p": priority })),
                    ..Default::default()
                };
                let expected_version = if stale {
                    version.saturating_sub(1)
                } else {
                    version
                };
                (
                    Command::Update {
                        id,
                        expected_version,
                        patch,
                    },
                    human(),
                )
            }
            Op::Cancel { slot } => (
                Command::Cancel {
                    id: self.task(slot),
                    reason: None,
                    expected_version: None,
                },
                human(),
            ),
            Op::Comment { slot, empty } => (
                Command::Comment {
                    id: self.task(slot),
                    body: if empty { " ".into() } else { "note".into() },
                },
                human(),
            ),
            Op::Claim { slot, who } => (
                Command::Claim {
                    target: ClaimTarget::Task {
                        id: self.task(slot),
                    },
                },
                actor(who),
            ),
            Op::ClaimNext { who } => (
                Command::Claim {
                    target: ClaimTarget::Next {
                        task_type: common::TASK_TYPE.into(),
                    },
                },
                actor(who),
            ),
            Op::Heartbeat { slot, who } => (
                Command::Heartbeat {
                    lease: self.lease(slot).await,
                },
                actor(who),
            ),
            Op::Release { slot, who } => (
                Command::Release {
                    lease: self.lease(slot).await,
                },
                actor(who),
            ),
            Op::Submit {
                slot,
                who,
                autonomous,
            } => {
                self.h.policy.autonomy = if autonomous {
                    Autonomy::L4
                } else {
                    Autonomy::L2
                };
                (
                    Command::Submit {
                        lease: self.lease(slot).await,
                        result: json!({ "ok": true }),
                        transcripts: Vec::new(),
                    },
                    actor(who),
                )
            }
            Op::Expire { slot } => (
                Command::ExpireLease {
                    lease: self.lease(slot).await,
                },
                Actor::System,
            ),
            Op::Advance { seconds } => {
                self.h.advance(i64::from(seconds));
                return;
            }
        };
        let is_create = matches!(cmd, Command::Create(_));
        match self.h.run(cmd, actor).await {
            Ok(ran) => {
                if is_create && ran.rejected.is_none() {
                    self.slots.push(ran.task.unwrap());
                }
            }
            // A repeated idempotency key: Day 4 returns the existing task.
            // Here it only has to leave nothing behind, which the checks
            // after the session prove.
            Err(StoreError::IdempotencyKeyTaken { .. }) => {}
            Err(other) => panic!("store error: {other:?}"),
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn random_sessions_replay_exactly(ops in proptest::collection::vec(op(), 1..40)) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut session = Session {
                h: Harness::new().await,
                slots: Vec::new(),
                leases: BTreeMap::new(),
            };
            for op in ops {
                session.step(op).await;
            }
            assert_versions_count_events(&session.h.store).await;
            assert_replay_is_exact(&session.h).await;
            session.h.store.close().await;
        });
    }
}

/// Every row of `workers`, every column as SQLite stores it.
async fn raw_worker_rows(store_dir: &tempfile::TempDir) -> Vec<Vec<String>> {
    let url = format!("sqlite://{}", store_dir.path().join("board.db").display());
    let mut conn = SqliteConnection::connect(&url).await.unwrap();
    let rows = sqlx::query(
        "SELECT id, kind, owner, capabilities, version, status, CAST(revision AS TEXT), \
         labels FROM workers ORDER BY id",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    rows.iter()
        .map(|row| (0..8).map(|i| row.get::<String, _>(i)).collect())
        .collect()
}

/// T1.1 (D1 and D5): the workers table is exactly the fold of the worker
/// streams, rebuilt with the tasks table, and a damaged row is found.
#[tokio::test]
async fn replay_rebuilds_workers_exactly() {
    let mut h = busy_board().await;
    busy_registry(&mut h).await;
    // Task streams and worker streams share the log but not their folds.
    assert_replay_is_exact(&h).await;

    let live = h.store.workers().await.unwrap();
    assert_eq!(live.len(), 3);
    let agent = &live[2];
    assert_eq!(agent.id.as_str(), "release-notes-agent");
    assert_eq!(agent.version, "0.2.0");
    assert_eq!(
        agent.capabilities,
        ["release-notes.draft", "changelog.draft"]
    );
    assert_eq!(
        agent.labels,
        magent_core::Labels::from([
            ("model".to_owned(), "opus".to_owned()),
            ("net".to_owned(), "internal".to_owned()),
        ])
    );
    assert_eq!(agent.status, magent_core::WorkerStatus::Active);
    assert_eq!(agent.revision, 8, "one revision per worker event");
    assert_eq!(h.store.replay_workers().await.unwrap(), live);

    let rows_before = raw_worker_rows(&h.dir).await;
    let rebuilt = h.store.rebuild_projection().await.unwrap();
    assert_eq!(rebuilt.workers, 3);
    assert_eq!(
        raw_worker_rows(&h.dir).await,
        rows_before,
        "rebuilt rows differ"
    );

    // Damage the table four ways; the check names each worker.
    tamper(
        &h.dir,
        "UPDATE workers SET labels = '{\"gpu\":\"true\"}' WHERE id = 'release-notes-agent'",
    )
    .await;
    tamper(
        &h.dir,
        "UPDATE workers SET status = 'active' WHERE id = 'gautier'",
    )
    .await;
    tamper(&h.dir, "DELETE FROM workers WHERE id = 'github'").await;
    tamper(
        &h.dir,
        "INSERT INTO workers SELECT 'ghost', kind, owner, capabilities, version, status, \
         revision, labels FROM workers WHERE id = 'gautier'",
    )
    .await;
    let diff = h.store.check_projection().await.unwrap();
    assert_eq!(
        diff,
        ProjectionDiff {
            missing_workers: vec!["github".into()],
            extra_workers: vec!["ghost".into()],
            changed_workers: vec!["gautier".into(), "release-notes-agent".into()],
            ..ProjectionDiff::default()
        }
    );
    h.store.rebuild_projection().await.unwrap();
    assert!(h.store.check_projection().await.unwrap().is_empty());
    assert_eq!(raw_worker_rows(&h.dir).await, rows_before);
}
