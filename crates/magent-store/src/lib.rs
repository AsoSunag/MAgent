//! SQLite event log, the `tasks` and `workers` projections and
//! `rebuild_projection()`.
//!
//! The event log is the only source of truth. It holds one stream per task,
//! one per worker, one per task type's policy and one per pool;
//! [`Store::append_worker`], [`Store::append_policy`] and
//! [`Store::append_pool`] are the worker, policy and pool streams'
//! [`Store::append`], and the `tokens` table (hashes only) follows their
//! `worker_token_rotated` events. [`Store::append`] writes new
//! events and the task's new projection row in one transaction, guarded by
//! `UNIQUE(task_id, version)`; [`Store::rebuild_projection`] folds the whole
//! log back into the `tasks` table with the same [`magent_core::apply`] the
//! live path uses, and [`Store::check_projection`] compares the two row by
//! row without writing.
//!
//! Depends only on `magent-core`: no policy, no HTTP.

/// A `SELECT` of every `tasks` column, in `TaskRow` order, then `$tail`.
macro_rules! select_tasks {
    ($tail:literal) => {
        concat!(
            "SELECT id, task_type, title, inputs, deps, parent, state, priority, source, ",
            "idempotency_key, created_by, holder, submission, feedback, version, requires, copilot, ",
            "copilot_waiting_ns FROM tasks ",
            $tail
        )
    };
}

/// A `SELECT` of every `events` column, in `EventRow` order, then `$tail`.
macro_rules! select_events {
    ($tail:literal) => {
        concat!(
            "SELECT seq, id, stream, stream_id, version, kind, schema, payload, actor, at ",
            "FROM events ",
            $tail
        )
    };
}

/// A `SELECT` of every `workers` column, in `WorkerRow` order, then `$tail`.
macro_rules! select_workers {
    ($tail:literal) => {
        concat!(
            "SELECT id, kind, owner, capabilities, version, status, revision, labels FROM workers ",
            $tail
        )
    };
}

/// A `SELECT` of every `policies` column, in `PolicyRow` order, then `$tail`.
macro_rules! select_policies {
    ($tail:literal) => {
        concat!(
            "SELECT task_type, autonomy, policy, revision FROM policies ",
            $tail
        )
    };
}

/// A `SELECT` of every `pools` column, in `PoolRow` order, then `$tail`.
macro_rules! select_pools {
    ($tail:literal) => {
        concat!("SELECT name, pool, revision FROM pools ", $tail)
    };
}

mod error;
mod join_codes;
mod messages;
mod policies;
mod pools;
mod replay;
mod rows;
mod sessions;
mod store;
mod traces;
mod transcripts;
mod workers;

pub use error::StoreError;
pub use messages::{ChatMessage, MAX_CHAT_BYTES, MAX_CHAT_MESSAGES, MAX_MESSAGE_BYTES};
pub use policies::AppendedPolicy;
pub use pools::AppendedPool;
pub use replay::{ProjectionDiff, Rebuilt};
pub use sessions::StoredSession;
pub use store::{
    Appended, ConcurrencyGuard, Guards, NewChild, NewEvent, QUEUE_WINDOW, SampleGuard, Store,
    run_cancelled,
};
pub use transcripts::{StoredTranscript, UploadGrant};
pub use workers::{AppendedWorker, StoredToken, TokenOwner, WORKER_DISABLED};
