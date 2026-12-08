//! T2.1: the migrations run on a fresh file and leave the guards in place.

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
    assert_eq!(tables, ["events", "leases", "tasks", "workers"]);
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
        events.contains(&vec!["task_id".to_owned(), "version".to_owned()]),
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
async fn a_task_event_needs_a_version_and_a_refusal_has_none() {
    let (store, dir) = common::temp_store().await;
    store.close().await;
    let mut conn = raw(&dir).await;
    let insert = "INSERT INTO events (id, task_id, version, kind, schema, payload, actor, at) \
                  VALUES (?, 'T', ?, ?, 1, '{}', '{}', '2026-12-08T09:00:00Z')";
    for (id, version, kind) in [
        ("a", None, "task_created"),
        ("b", Some(1), "command_rejected"),
        ("c", Some(0), "task_created"),
    ] {
        let result = sqlx::query(insert)
            .bind(id)
            .bind(version)
            .bind(kind)
            .execute(&mut conn)
            .await;
        assert!(
            result.is_err(),
            "{kind} with version {version:?} was accepted"
        );
    }
}
