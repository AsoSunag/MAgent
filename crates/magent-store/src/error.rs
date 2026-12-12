use magent_core::{ApplyError, LeaseId, TaskId, WorkerId};

/// Why a store call failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Another writer appended to the task after the caller read it. The
    /// caller re-reads the task and decides again.
    #[error("task {task} changed since it was read")]
    VersionConflict { task: TaskId },
    #[error("task {task} already exists")]
    TaskExists { task: TaskId },
    /// A task already uses this idempotency key; the caller returns it.
    #[error("idempotency key {key:?} is already used")]
    IdempotencyKeyTaken { key: String },
    #[error("task {task} already has a live lease")]
    LeaseTaken { task: TaskId },
    #[error("lease {lease} is not live")]
    NoSuchLease { lease: LeaseId },
    /// Another writer appended to the worker after the caller read it.
    #[error("worker {worker} changed since it was read")]
    WorkerConflict { worker: WorkerId },
    #[error("worker {worker} is already registered")]
    WorkerExists { worker: WorkerId },
    /// Another writer appended to the type's policy after the caller read
    /// it, or created it first.
    #[error("the policy of {task_type} changed since it was read")]
    PolicyConflict { task_type: String },
    /// Another writer appended to the pool's stream first (week 7).
    #[error("pool {pool} was changed concurrently")]
    PoolConflict { pool: String },
    /// A claim would pass its type's `claim.max_concurrent`: claims of the
    /// type landed since the caller counted them (week 7, day 6).
    #[error("{max} {task_type} task(s) are claimed already")]
    ConcurrencyCap { task_type: String, max: u32 },
    /// The token hash is already on record: the same secret twice.
    #[error("this token is already issued")]
    TokenTaken,
    /// The caller passed events that cannot follow the task they read.
    #[error("events do not apply to the task: {0}")]
    Apply(#[from] ApplyError),
    #[error("invalid append: {0}")]
    InvalidAppend(&'static str),
    /// The log itself does not fold: an event out of order or for the
    /// wrong task. Only a damaged database gives this.
    #[error("event {seq} does not fold: {source}")]
    Replay { seq: i64, source: ApplyError },
    /// A row that does not decode into the core types.
    #[error("corrupt {table} row: {reason}")]
    Corrupt { table: &'static str, reason: String },
    /// A read-only or non-migrating open found a database whose schema is
    /// behind this build: migrations it knows that the file has not had.
    /// Only `board serve` migrates (week 4, T1.3).
    #[error(
        "the database schema is behind this board (migrations {} not applied); \
         start `board serve` on it once to migrate it",
        list(.missing)
    )]
    SchemaBehind { missing: Vec<i64> },
    /// A migration was started on the file and failed (`success = 0` in
    /// `_sqlx_migrations`): `board serve` will not start on it either.
    #[error(
        "migration {version} failed on this database and is marked dirty; \
         restore it from a backup (or fix and remove that migration row) before starting `board serve`"
    )]
    SchemaDirty { version: i64 },
    /// A migration the file has had differs from this build's migration of
    /// the same version (its checksum changed): `board serve` refuses it too.
    #[error(
        "migration {version} on this database differs from this board's migration {version}; \
         it was changed after it was applied, and `board serve` will not start on it either"
    )]
    SchemaMismatch { version: i64 },
    /// The file has migrations this build does not know: a newer board
    /// wrote it.
    #[error(
        "the database was migrated by a newer board (migrations {} unknown to this one)",
        list(.unknown)
    )]
    SchemaAhead { unknown: Vec<i64> },
    #[error(transparent)]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

fn list(versions: &[i64]) -> String {
    versions
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

impl StoreError {
    pub(crate) fn corrupt(table: &'static str, reason: impl ToString) -> Self {
        StoreError::Corrupt {
            table,
            reason: reason.to_string(),
        }
    }
}

/// The constraint a unique violation names, such as `tasks.idempotency_key`
/// or `events.task_id, events.version`.
pub(crate) fn unique_violation(err: &sqlx::Error) -> Option<String> {
    let db = err.as_database_error()?;
    if !db.is_unique_violation() {
        return None;
    }
    let message = db.message();
    Some(
        message
            .strip_prefix("UNIQUE constraint failed: ")
            .unwrap_or(message)
            .to_owned(),
    )
}
