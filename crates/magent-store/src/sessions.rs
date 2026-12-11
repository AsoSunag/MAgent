//! Week 6, design decision 13: web UI sign-in sessions. Operational state,
//! like tokens: only the hash of a session's secret is kept, and nothing
//! here is an event.

use magent_core::{TokenId, WorkerId};
use time::OffsetDateTime;

use crate::error::StoreError;
use crate::rows::{parse_id, time_from_ns, time_to_ns, time_to_text};
use crate::store::Store;

/// A live session: the token it acts through, and until when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSession {
    pub token: TokenId,
    pub worker: WorkerId,
    pub expires_at: OffsetDateTime,
}

impl Store {
    /// Keep a new session, by the hash of its secret. Sessions that expired
    /// by `now` are deleted in the same transaction, so the table holds
    /// only live ones and those not yet swept.
    pub async fn open_session(
        &self,
        hash: &str,
        token: TokenId,
        worker: &WorkerId,
        now: OffsetDateTime,
        expires_at: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let mut tx = self.write_pool().begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM sessions WHERE expires_at_ns <= ?")
            .bind(time_to_ns(now)?)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO sessions (hash, token_id, worker_id, created_at, expires_at_ns) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(hash)
        .bind(token.to_string())
        .bind(worker.as_str())
        .bind(time_to_text(now)?)
        .bind(time_to_ns(expires_at)?)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The session with this hash, if it is live at `now` and the token it
    /// was opened with is still live: a rotated or revoked token ends it.
    pub async fn session(
        &self,
        hash: &str,
        now: OffsetDateTime,
    ) -> Result<Option<StoredSession>, StoreError> {
        let row: Option<(String, String, i64)> = sqlx::query_as(
            "SELECT s.token_id, s.worker_id, s.expires_at_ns FROM sessions s \
             JOIN tokens t ON t.id = s.token_id AND t.revoked_at IS NULL \
             WHERE s.hash = ? AND s.expires_at_ns > ?",
        )
        .bind(hash)
        .bind(time_to_ns(now)?)
        .fetch_optional(self.read_pool())
        .await?;
        row.map(|(token, worker, expires)| {
            Ok(StoredSession {
                token: parse_id("sessions", &token)?,
                worker: WorkerId(worker),
                expires_at: time_from_ns(expires)?,
            })
        })
        .transpose()
    }

    /// End a session. Returns whether there was one.
    pub async fn close_session(&self, hash: &str) -> Result<bool, StoreError> {
        let done = sqlx::query("DELETE FROM sessions WHERE hash = ?")
            .bind(hash)
            .execute(self.write_pool())
            .await?;
        Ok(done.rows_affected() > 0)
    }
}
