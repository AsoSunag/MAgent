//! T6.1: upload tokens and uploaded session transcripts (D8).
//!
//! Both are operational state, like leases: the event log records only the
//! transcripts a submit confirmed (`transcript_attached`, which marks the
//! row attached in the append's transaction). The files themselves are the
//! server's to write and delete; the store keeps their paths.

use magent_core::{LeaseId, TaskId, TranscriptId, UploadedTranscript, WorkerId};
use serde::Serialize;
use sqlx::FromRow;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::error::StoreError;
use crate::rows::{parse_id, time_from_ns, time_to_ns, time_to_text};
use crate::store::Store;

/// What an upload token lets its holder do: upload transcripts for this one
/// claim, until `expires_at` or the lease ends, whichever comes first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadGrant {
    pub lease: LeaseId,
    pub task: TaskId,
    pub worker: WorkerId,
    pub expires_at: OffsetDateTime,
}

/// An uploaded transcript, as the transcripts table holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StoredTranscript {
    pub id: TranscriptId,
    pub task: TaskId,
    pub lease: LeaseId,
    pub session: String,
    /// The file, relative to the board's data dir.
    #[serde(skip)]
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
    pub redactions: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub uploaded_at: OffsetDateTime,
    /// Set by the submit that confirmed it; `None` while it waits.
    #[serde(with = "time::serde::rfc3339::option")]
    pub attached_at: Option<OffsetDateTime>,
}

impl StoredTranscript {
    /// What `decide` needs to attach it.
    pub fn uploaded(&self) -> UploadedTranscript {
        UploadedTranscript {
            id: self.id,
            session: self.session.clone(),
            bytes: self.bytes,
            sha256: self.sha256.clone(),
            redactions: self.redactions,
        }
    }
}

#[derive(FromRow)]
struct GrantRow {
    lease_id: String,
    task_id: String,
    worker_id: String,
    expires_at_ns: i64,
}

#[derive(FromRow)]
struct TranscriptRow {
    id: String,
    task_id: String,
    lease_id: String,
    session_id: String,
    path: String,
    bytes: i64,
    sha256: String,
    redactions: i64,
    uploaded_at: String,
    attached_at: Option<String>,
}

const T: &str = "transcripts";

fn text_to_time(text: &str) -> Result<OffsetDateTime, StoreError> {
    OffsetDateTime::parse(text, &Rfc3339).map_err(|e| StoreError::corrupt(T, e))
}

fn count(n: u64) -> Result<i64, StoreError> {
    i64::try_from(n).map_err(|_| StoreError::InvalidAppend("count does not fit in i64"))
}

fn uncount(n: i64) -> Result<u64, StoreError> {
    u64::try_from(n).map_err(|_| StoreError::corrupt(T, format!("negative count {n}")))
}

impl TryFrom<TranscriptRow> for StoredTranscript {
    type Error = StoreError;

    fn try_from(row: TranscriptRow) -> Result<Self, StoreError> {
        Ok(StoredTranscript {
            id: parse_id(T, &row.id)?,
            task: parse_id(T, &row.task_id)?,
            lease: parse_id(T, &row.lease_id)?,
            session: row.session_id,
            path: row.path,
            bytes: uncount(row.bytes)?,
            sha256: row.sha256,
            redactions: uncount(row.redactions)?,
            uploaded_at: text_to_time(&row.uploaded_at)?,
            attached_at: row.attached_at.as_deref().map(text_to_time).transpose()?,
        })
    }
}

macro_rules! select_transcripts {
    ($tail:literal) => {
        concat!(
            "SELECT id, task_id, lease_id, session_id, path, bytes, sha256, redactions, ",
            "uploaded_at, attached_at FROM transcripts ",
            $tail
        )
    };
}

impl Store {
    /// Keep the hash of a new upload token for one claim.
    pub async fn issue_upload_token(
        &self,
        hash: &str,
        grant: &UploadGrant,
        at: OffsetDateTime,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO upload_tokens (hash, lease_id, task_id, worker_id, created_at, \
             expires_at_ns) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(hash)
        .bind(grant.lease.to_string())
        .bind(grant.task.to_string())
        .bind(grant.worker.as_str())
        .bind(time_to_text(at)?)
        .bind(time_to_ns(grant.expires_at)?)
        .execute(self.write_pool())
        .await
        .map_err(|err| match crate::error::unique_violation(&err) {
            Some(_) => StoreError::TokenTaken,
            None => err.into(),
        })?;
        Ok(())
    }

    /// The claim an upload token was issued for, by the token's hash; `None`
    /// if no such token exists (any more).
    pub async fn upload_grant(&self, hash: &str) -> Result<Option<UploadGrant>, StoreError> {
        let row = sqlx::query_as::<_, GrantRow>(
            "SELECT lease_id, task_id, worker_id, expires_at_ns FROM upload_tokens WHERE hash = ?",
        )
        .bind(hash)
        .fetch_optional(self.read_pool())
        .await?;
        row.map(|row| {
            Ok(UploadGrant {
                lease: parse_id("upload_tokens", &row.lease_id)?,
                task: parse_id("upload_tokens", &row.task_id)?,
                worker: WorkerId(row.worker_id),
                expires_at: time_from_ns(row.expires_at_ns)?,
            })
        })
        .transpose()
    }

    /// Record an uploaded transcript. A waiting upload of the same session
    /// on the same lease is replaced: its row goes, and its path is returned
    /// for the caller to delete the file.
    pub async fn put_transcript(
        &self,
        transcript: &StoredTranscript,
    ) -> Result<Option<String>, StoreError> {
        let mut tx = self.write_pool().begin_with("BEGIN IMMEDIATE").await?;
        let replaced: Option<String> = sqlx::query_scalar(
            "DELETE FROM transcripts WHERE lease_id = ? AND session_id = ? \
             AND attached_at IS NULL RETURNING path",
        )
        .bind(transcript.lease.to_string())
        .bind(&transcript.session)
        .fetch_optional(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO transcripts (id, task_id, lease_id, session_id, path, bytes, sha256, \
             redactions, uploaded_at, attached_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL)",
        )
        .bind(transcript.id.to_string())
        .bind(transcript.task.to_string())
        .bind(transcript.lease.to_string())
        .bind(&transcript.session)
        .bind(&transcript.path)
        .bind(count(transcript.bytes)?)
        .bind(&transcript.sha256)
        .bind(count(transcript.redactions)?)
        .bind(time_to_text(transcript.uploaded_at)?)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(replaced)
    }

    /// The transcripts uploaded on a lease, attached or waiting, oldest
    /// first.
    pub async fn lease_transcripts(
        &self,
        lease: LeaseId,
    ) -> Result<Vec<StoredTranscript>, StoreError> {
        sqlx::query_as::<_, TranscriptRow>(select_transcripts!("WHERE lease_id = ? ORDER BY id"))
            .bind(lease.to_string())
            .fetch_all(self.read_pool())
            .await?
            .into_iter()
            .map(StoredTranscript::try_from)
            .collect()
    }

    /// The transcripts attached to a task, oldest first.
    pub async fn task_transcripts(
        &self,
        task: TaskId,
    ) -> Result<Vec<StoredTranscript>, StoreError> {
        sqlx::query_as::<_, TranscriptRow>(select_transcripts!(
            "WHERE task_id = ? AND attached_at IS NOT NULL ORDER BY id"
        ))
        .bind(task.to_string())
        .fetch_all(self.read_pool())
        .await?
        .into_iter()
        .map(StoredTranscript::try_from)
        .collect()
    }

    /// One transcript by id.
    pub async fn transcript(
        &self,
        id: TranscriptId,
    ) -> Result<Option<StoredTranscript>, StoreError> {
        sqlx::query_as::<_, TranscriptRow>(select_transcripts!("WHERE id = ?"))
            .bind(id.to_string())
            .fetch_optional(self.read_pool())
            .await?
            .map(StoredTranscript::try_from)
            .transpose()
    }

    /// Every attached transcript with its task's type, oldest first: the
    /// sweeper checks each against its type's retention (T2.4).
    pub async fn attached_transcripts(
        &self,
    ) -> Result<Vec<(StoredTranscript, String)>, StoreError> {
        #[derive(FromRow)]
        struct Row {
            #[sqlx(flatten)]
            transcript: TranscriptRow,
            task_type: String,
        }
        sqlx::query_as::<_, Row>(
            "SELECT tr.id, tr.task_id, tr.lease_id, tr.session_id, tr.path, tr.bytes, \
             tr.sha256, tr.redactions, tr.uploaded_at, tr.attached_at, t.task_type \
             FROM transcripts tr JOIN tasks t ON t.id = tr.task_id \
             WHERE tr.attached_at IS NOT NULL ORDER BY tr.id",
        )
        .fetch_all(self.read_pool())
        .await?
        .into_iter()
        .map(|row| Ok((StoredTranscript::try_from(row.transcript)?, row.task_type)))
        .collect()
    }

    /// A lease ended: forget every transcript still waiting on it. Returns
    /// their paths, for the caller to delete the files. The lease's upload
    /// token is kept until it expires, so a late upload learns that the
    /// claim ended rather than that the token is unknown.
    pub async fn drop_lease_uploads(&self, lease: LeaseId) -> Result<Vec<String>, StoreError> {
        let paths: Vec<String> = sqlx::query_scalar(
            "DELETE FROM transcripts WHERE lease_id = ? AND attached_at IS NULL RETURNING path",
        )
        .bind(lease.to_string())
        .fetch_all(self.write_pool())
        .await?;
        Ok(paths)
    }

    /// Forget upload tokens that expired before `at`.
    pub async fn purge_upload_tokens(&self, at: OffsetDateTime) -> Result<u64, StoreError> {
        let done = sqlx::query("DELETE FROM upload_tokens WHERE expires_at_ns < ?")
            .bind(time_to_ns(at)?)
            .execute(self.write_pool())
            .await?;
        Ok(done.rows_affected())
    }
}
