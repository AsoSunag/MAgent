//! Week 4, T1.3: `board metrics` and `board replay` never migrate.
//!
//! `metrics` and `replay --check` open the file read-only; `replay
//! --rebuild` writes the projection but leaves migrating to `board serve`.
//! On a current file the read-only commands leave every byte as it was; on
//! a file whose schema is behind, all three refuse, name `board serve`, and
//! still leave it as it was.

use std::path::{Path, PathBuf};
use std::process::{Command as Process, Output};

use magent_core::{Actor, Command, Ctx, LeaseId, NewTask, Source, TaskId, TypePolicy, decide};
use magent_store::{NewEvent, Store};
use serde_json::json;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use time::macros::datetime;
use ulid::Ulid;

const BOARD: &str = env!("CARGO_BIN_EXE_board");

fn board(args: &[&str]) -> Output {
    Process::new(BOARD).args(args).output().unwrap()
}

/// The database file's bytes, with its WAL folded in: a read that wrote
/// anything, to the file or the WAL, shows up as a difference.
fn contents(db: &Path) -> Vec<u8> {
    let mut bytes = std::fs::read(db).unwrap();
    let wal = PathBuf::from(format!("{}-wal", db.display()));
    if let Ok(wal) = std::fs::read(&wal) {
        bytes.extend(wal);
    }
    bytes
}

/// A board with one task, written as the server writes it, then closed.
async fn current_board(db: &Path) {
    let store = Store::open(db).await.unwrap();
    let now = datetime!(2026-12-09 09:00 UTC);
    let actor = Actor::human("gautier");
    let id = TaskId(Ulid::from_parts(1_796_806_800_000, 1));
    let new = NewTask {
        requires: Default::default(),
        task_type: "release-notes.draft".into(),
        title: "Notes".into(),
        inputs: json!({}),
        deps: vec![],
        parent: None,
        priority: 0,
        source: Source::system("cli"),
        idempotency_key: None,
    };
    let policy = TypePolicy {
        requires: magent_core::Selector::EMPTY,
        max_concurrent: None,
        lease_seconds: 300,
        autonomy: magent_core::Autonomy::L2,
    };
    let ctx = Ctx::new(
        actor.clone(),
        now,
        LeaseId(Ulid::from_parts(1_796_806_800_000, 2)),
        policy,
    );
    let kinds = decide(&Command::Create(new), None, &ctx).unwrap();
    let events = kinds
        .into_iter()
        .enumerate()
        .map(|(n, kind)| NewEvent {
            id: Ulid::from_parts(1_796_806_800_000, 10 + n as u128),
            at: now,
            actor: actor.clone(),
            kind,
        })
        .collect();
    store.append(Some(id), None, events).await.unwrap();
    store.close().await;
}

/// A board left at an older schema: every migration but the newest.
async fn old_board(db: &Path, migrations: &Path) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../magent-store/migrations");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "sql"))
        .collect();
    files.sort();
    files.pop();
    std::fs::create_dir_all(migrations).unwrap();
    for file in &files {
        std::fs::copy(file, migrations.join(file.file_name().unwrap())).unwrap();
    }
    let options = SqliteConnectOptions::new()
        .filename(db)
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    Migrator::new(migrations)
        .await
        .unwrap()
        .run(&pool)
        .await
        .unwrap();
    pool.close().await;
}

#[tokio::test]
async fn read_only_commands_leave_the_file_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("board.sqlite");
    current_board(&db).await;
    let path = db.to_str().unwrap();

    let before = contents(&db);
    for args in [
        &["metrics", "--db", path][..],
        &["metrics", "--db", path, "--json"],
        &["replay", "--db", path, "--check"],
        &["policy", "export", "--db", path, "--dir", "-"],
    ] {
        let out = board(args);
        assert!(
            out.status.success(),
            "board {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(contents(&db), before, "board {args:?} changed the file");
    }

    // A file whose schema is behind is refused by all three, untouched.
    let old = dir.path().join("old.sqlite");
    old_board(&old, &dir.path().join("old-migrations")).await;
    let old_path = old.to_str().unwrap();
    let before = contents(&old);
    for args in [
        &["metrics", "--db", old_path][..],
        &["replay", "--db", old_path, "--check"],
        &["replay", "--db", old_path, "--rebuild"],
        &["policy", "export", "--db", old_path, "--dir", "-"],
    ] {
        let out = board(args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "board {args:?} accepted an old file");
        assert!(
            stderr.contains("schema is behind") && stderr.contains("board serve"),
            "board {args:?}: {stderr}"
        );
        assert_eq!(
            contents(&old),
            before,
            "board {args:?} changed the old file"
        );
    }

    // A migration that failed is named as such, not as one to run.
    let dirty = dir.path().join("dirty.sqlite");
    std::fs::copy(&old, &dirty).unwrap();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&dirty))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (9999, 'broken', 0, x'00', 0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    let out = board(&["metrics", "--db", dirty.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("migration 9999 failed"), "{stderr}");

    // Once the server's open has migrated it, the same commands work.
    Store::open(&old).await.unwrap().close().await;
    for args in [
        &["metrics", "--db", old_path][..],
        &["replay", "--db", old_path, "--check"],
        &["replay", "--db", old_path, "--rebuild"],
    ] {
        let out = board(args);
        assert!(
            out.status.success(),
            "board {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // A migration changed after it was applied is refused as `board serve`
    // refuses it, not read as current.
    let edited = dir.path().join("edited.sqlite");
    std::fs::copy(&old, &edited).unwrap();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&edited))
        .await
        .unwrap();
    sqlx::query("UPDATE _sqlx_migrations SET checksum = x'00' WHERE version = 1")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let edited_path = edited.to_str().unwrap();
    let before = contents(&edited);
    for args in [
        &["metrics", "--db", edited_path][..],
        &["replay", "--db", edited_path, "--rebuild"],
    ] {
        let out = board(args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "board {args:?} accepted an edited migration"
        );
        assert!(
            stderr.contains("migration 1 on this database differs"),
            "board {args:?}: {stderr}"
        );
        assert_eq!(contents(&edited), before, "board {args:?} changed the file");
    }
    assert!(Store::open(&edited).await.is_err());
}
