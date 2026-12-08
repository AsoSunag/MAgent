//! SQLite event log, the `tasks` projection and `rebuild_projection()`.
//!
//! The event log is the only source of truth. [`Store::append`] writes new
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
            "idempotency_key, created_by, holder, version FROM tasks ",
            $tail
        )
    };
}

mod error;
mod replay;
mod rows;
mod store;

pub use error::StoreError;
pub use replay::ProjectionDiff;
pub use store::{Appended, NewEvent, Store};
