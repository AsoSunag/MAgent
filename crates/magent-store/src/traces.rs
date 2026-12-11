//! Week 6, design decision 14: the trace context of a run and of each
//! claim, so a run is one trace. Operational state, like sessions and join
//! codes: nothing here is an event, replay ignores it, and it stays empty
//! while tracing is off. Each row is a W3C `traceparent`, ids only.

use magent_core::{LeaseId, TaskId};

use crate::error::StoreError;
use crate::store::Store;

/// The `lease_id` of a run's own row: the context that started its trace.
fn lease_key(lease: Option<LeaseId>) -> String {
    lease.map(|l| l.to_string()).unwrap_or_default()
}

impl Store {
    /// The `traceparent` kept for a root task (`lease` `None`) or for one
    /// of its claims.
    pub async fn trace_context(
        &self,
        task: TaskId,
        lease: Option<LeaseId>,
    ) -> Result<Option<String>, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT traceparent FROM trace_contexts WHERE task_id = ? AND lease_id = ?",
        )
        .bind(task.to_string())
        .bind(lease_key(lease))
        .fetch_optional(self.read_pool())
        .await?)
    }

    /// Keep a `traceparent` for a root task or a claim, unless one is kept
    /// already: the first wins, so two commands that race to start a run's
    /// trace agree on the one that was stored. Returns the one kept.
    pub async fn keep_trace_context(
        &self,
        task: TaskId,
        lease: Option<LeaseId>,
        traceparent: &str,
    ) -> Result<String, StoreError> {
        sqlx::query(
            "INSERT INTO trace_contexts (task_id, lease_id, traceparent) VALUES (?, ?, ?) \
             ON CONFLICT (task_id, lease_id) DO NOTHING",
        )
        .bind(task.to_string())
        .bind(lease_key(lease))
        .bind(traceparent)
        .execute(self.write_pool())
        .await?;
        Ok(self
            .trace_context(task, lease)
            .await?
            .unwrap_or_else(|| traceparent.to_owned()))
    }
}
