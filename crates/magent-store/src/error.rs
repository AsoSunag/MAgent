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
    #[error(transparent)]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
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
