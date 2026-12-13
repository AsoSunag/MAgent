//! T2.1: the migrations run on a fresh file and leave the guards in place.
//! Week 2 T1.1: migration 0002 upgrades a week 1 database in place.

mod common;

use magent_store::Store;
use sqlx::{Connection, Row, SqliteConnection};

async fn raw(dir: &tempfile::TempDir) -> SqliteConnection {
    let url = format!("sqlite://{}", dir.path().join("board.db").display());
    SqliteConnection::connect(&url).await.unwrap()
}

/// The column lists of every unique index on `table`.
async fn unique_indexes(conn: &mut SqliteConnection, table: &str) -> Vec<Vec<String>> {
    let indexes = sqlx::query("SELECT name, \"unique\" FROM pragma_index_list(?)")
        .bind(table)
        .fetch_all(&mut *conn)
        .await
        .unwrap();
    let mut out = Vec::new();
    for index in indexes {
        if index.get::<i64, _>("unique") == 0 {
            continue;
        }
        let name: String = index.get("name");
        let columns = sqlx::query("SELECT name FROM pragma_index_info(?) ORDER BY seqno")
            .bind(&name)
            .fetch_all(&mut *conn)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.get::<String, _>("name"))
            .collect();
        out.push(columns);
    }
    out
}

#[tokio::test]
async fn migrations_run_on_a_fresh_file() {
    let (store, dir) = common::temp_store().await;
    store.close().await;
    let mut conn = raw(&dir).await;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
         AND name NOT LIKE '_sqlx%' ORDER BY name",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "events",
            "join_codes",
            "lease_messages",
            "leases",
            "policies",
            "pools",
            "sessions",
            "tasks",
            "tokens",
            "trace_contexts",
            "transcripts",
            "upload_tokens",
            "workers"
        ]
    );
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(mode, "wal");
}

#[tokio::test]
async fn reopening_a_migrated_file_is_a_no_op() {
    let (store, dir) = common::temp_store().await;
    store.close().await;
    let again = Store::open(dir.path().join("board.db")).await.unwrap();
    assert!(again.tasks().await.unwrap().is_empty());
}

#[tokio::test]
async fn the_unique_guards_exist() {
    let (store, dir) = common::temp_store().await;
    store.close().await;
    let mut conn = raw(&dir).await;
    let events = unique_indexes(&mut conn, "events").await;
    assert!(
        events.contains(&vec![
            "stream".to_owned(),
            "stream_id".to_owned(),
            "version".to_owned()
        ]),
        "events unique indexes: {events:?}"
    );
    let tasks = unique_indexes(&mut conn, "tasks").await;
    assert!(
        tasks.contains(&vec!["idempotency_key".to_owned()]),
        "tasks unique indexes: {tasks:?}"
    );
    let leases = unique_indexes(&mut conn, "leases").await;
    assert!(
        leases.contains(&vec!["task_id".to_owned()]),
        "leases unique indexes: {leases:?}"
    );
    let tokens = unique_indexes(&mut conn, "tokens").await;
    assert!(
        tokens.contains(&vec!["hash".to_owned()]),
        "tokens unique indexes: {tokens:?}"
    );
}

#[tokio::test]
async fn the_event_log_is_append_only() {
    let h = common::busy_board().await;
    h.store.close().await;
    let mut conn = raw(&h.dir).await;
    for sql in [
        "UPDATE events SET kind = 'task_cancelled' WHERE seq = 1",
        "DELETE FROM events WHERE seq = 1",
    ] {
        let err = sqlx::query(sql).execute(&mut conn).await.unwrap_err();
        assert!(err.to_string().contains("append-only"), "{sql} gave {err}");
    }
}

#[tokio::test]
async fn a_stream_event_needs_a_version_and_a_refusal_has_none() {
    let (store, dir) = common::temp_store().await;
    store.close().await;
    let mut conn = raw(&dir).await;
    let insert = "INSERT INTO events (id, stream, stream_id, version, kind, schema, payload, \
                  actor, at) VALUES (?, ?, ?, ?, ?, 1, '{}', '{}', '2026-12-08T09:00:00Z')";
    let ok = [
        ("ok1", "task", Some("T"), Some(1), "task_created"),
        ("ok2", "task", None, None, "command_rejected"),
        ("ok3", "worker", Some("W"), Some(1), "worker_registered"),
        ("ok4", "worker", Some("W"), None, "command_rejected"),
        ("ok5", "policy", Some("chore"), Some(1), "policy_created"),
        ("ok6", "policy", Some("chore"), None, "command_rejected"),
    ];
    let refused = [
        ("a", "task", Some("T"), None, "task_created"),
        ("b", "task", Some("T"), Some(2), "command_rejected"),
        ("c", "task", Some("T"), Some(0), "task_created"),
        ("d", "worker", None, None, "command_rejected"),
        ("e", "robot", Some("R"), Some(1), "task_created"),
        // The same stream version twice.
        ("f", "worker", Some("W"), Some(1), "worker_enabled"),
        ("g", "policy", None, None, "command_rejected"),
        ("h", "policy", Some("chore"), Some(1), "autonomy_changed"),
    ];
    for (id, stream, stream_id, version, kind) in ok.into_iter().chain(refused) {
        let result = sqlx::query(insert)
            .bind(id)
            .bind(stream)
            .bind(stream_id)
            .bind(version)
            .bind(kind)
            .execute(&mut conn)
            .await;
        assert_eq!(
            result.is_ok(),
            id.starts_with("ok"),
            "{kind} in {stream} {stream_id:?} at version {version:?}: {result:?}"
        );
    }
}

/// A week 1 `events` row: seq, id, task_id, version, kind, payload.
type Week1Event = (i64, String, Option<String>, Option<i64>, String, String);

/// A database written by the week 1 board (kept as a fixture): three tasks
/// through every task event, refusals with and without a task, a live lease
/// and the seeded dev worker.
fn week1_fixture() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/week1.sqlite")
}

#[tokio::test]
async fn the_0002_migration_upgrades_a_week_1_database_with_its_events_intact() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("board.db");
    std::fs::copy(week1_fixture(), &file).unwrap();

    // Read the week 1 log as it is stored, before any migration.
    let before: Vec<Week1Event> = {
        let url = format!("sqlite://{}", file.display());
        let mut conn = SqliteConnection::connect(&url).await.unwrap();
        let rows = sqlx::query_as(
            "SELECT seq, id, task_id, version, kind, payload FROM events ORDER BY seq",
        )
        .fetch_all(&mut conn)
        .await
        .unwrap();
        conn.close().await.unwrap();
        rows
    };
    assert_eq!(before.len(), 14, "the fixture holds 14 events");

    let store = Store::open(&file).await.unwrap();
    let log = store.log().await.unwrap();
    assert_eq!(log.len(), before.len());
    for (event, (seq, id, task_id, version, kind, payload)) in log.iter().zip(&before) {
        assert_eq!(event.seq, *seq);
        assert_eq!(event.id.to_string(), *id);
        assert_eq!(event.task_id.map(|t| t.to_string()), *task_id);
        assert_eq!(event.worker_id, None);
        assert_eq!(event.version.map(|v| v as i64), *version);
        assert_eq!(event.kind.name(), kind);
        assert_eq!(serde_json::to_value(&event.kind).unwrap(), {
            let v: serde_json::Value = serde_json::from_str(payload).unwrap();
            v
        });
    }
    // The projection still matches its log, the live lease survives, and
    // the seeded worker row is gone until the next start seeds it again.
    assert!(store.check_projection().await.unwrap().is_empty());
    assert_eq!(store.tasks().await.unwrap().len(), 3);
    let claimed = store
        .tasks()
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.state == magent_core::TaskState::Claimed)
        .unwrap();
    assert!(store.task_lease(claimed.id).await.unwrap().is_some());
    assert!(store.workers().await.unwrap().is_empty());

    // New events carry on from the old sequence.
    let next = magent_store::NewEvent {
        id: ulid::Ulid::from_parts(1_796_720_400_000, 1),
        at: common::T0,
        actor: common::human(),
        kind: magent_core::EventKind::CommentAdded {
            body: "after the upgrade".into(),
        },
    };
    let appended = store
        .append(Some(claimed.id), Some(&claimed), vec![next])
        .await
        .unwrap();
    assert_eq!(appended.events[0].seq, 15);
    assert_eq!(appended.events[0].version, Some(claimed.version + 1));

    // The guards hold on the migrated table.
    store.close().await;
    let mut conn = raw(&dir).await;
    for sql in [
        "UPDATE events SET kind = 'task_cancelled' WHERE seq = 1",
        "DELETE FROM events WHERE seq = 1",
    ] {
        let err = sqlx::query(sql).execute(&mut conn).await.unwrap_err();
        assert!(err.to_string().contains("append-only"), "{sql} gave {err}");
    }
}
