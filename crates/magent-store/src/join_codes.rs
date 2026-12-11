//! Week 6, design decision 17: one-time join codes for workers on other
//! machines. Operational state, like tokens and sessions: only the hash of
//! a code is kept, and nothing here is an event. The token a join issues is
//! a `worker_token_rotated` on the worker's stream, as a rotate's is.

use magent_core::{Event, WorkerId};
use time::OffsetDateTime;

use crate::error::StoreError;
use crate::rows::{EventRow, time_to_ns, time_to_text};
use crate::store::Store;

impl Store {
    /// Keep a new join code for a worker, by its hash. Any code still
    /// waiting for the same worker is replaced, so only the newest invite
    /// works, and codes that expired by `now` are deleted in the same
    /// transaction.
    pub async fn open_join_code(
        &self,
        hash: &str,
        worker: &WorkerId,
        now: OffsetDateTime,
        expires_at: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let mut tx = self.write_pool().begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM join_codes WHERE expires_at_ns <= ? OR worker_id = ?")
            .bind(time_to_ns(now)?)
            .bind(worker.as_str())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO join_codes (hash, worker_id, created_at, expires_at_ns) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(hash)
        .bind(worker.as_str())
        .bind(time_to_text(now)?)
        .bind(time_to_ns(expires_at)?)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Use the join code with this hash: delete it and return its worker,
    /// if it was live at `now`. One statement deletes and reads, so of two
    /// joins with the same code only one gets the worker; an expired code
    /// is deleted too, and gives nothing.
    pub async fn take_join_code(
        &self,
        hash: &str,
        now: OffsetDateTime,
    ) -> Result<Option<WorkerId>, StoreError> {
        let row: Option<(String, i64)> = sqlx::query_as(
            "DELETE FROM join_codes WHERE hash = ? RETURNING worker_id, expires_at_ns",
        )
        .bind(hash)
        .fetch_optional(self.write_pool())
        .await?;
        let now = time_to_ns(now)?;
        Ok(row
            .filter(|(_, expires)| *expires > now)
            .map(|(worker, _)| WorkerId(worker)))
    }

    /// How many join codes the table holds, live or not yet swept. For
    /// tests that check a used code is gone.
    pub async fn join_code_count(&self) -> Result<i64, StoreError> {
        let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM join_codes")
            .fetch_one(self.read_pool())
            .await?;
        Ok(count)
    }
}

impl Store {
    /// The task events behind a worker's history (`GET /workers/{id}/tasks`):
    /// every accepted event of each task the worker ever claimed, in append
    /// order. Refusals are left out; they change no claim.
    pub async fn worker_task_events(&self, worker: &WorkerId) -> Result<Vec<Event>, StoreError> {
        sqlx::query_as::<_, EventRow>(select_events!(
            "WHERE stream = 'task' AND version IS NOT NULL AND stream_id IN ( \
               SELECT stream_id FROM events WHERE stream = 'task' \
               AND kind = 'task_claimed' AND json_extract(payload, '$.worker') = ?) \
             ORDER BY seq"
        ))
        .bind(worker.as_str())
        .fetch_all(self.read_pool())
        .await?
        .into_iter()
        .map(Event::try_from)
        .collect()
    }
}
