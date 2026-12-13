//! Week 2, T6.1 to T6.3: session transcripts (D8).
//!
//! A person's claim also issues an upload token scoped to that one claim
//! (`mgu_` and 32 random bytes, kept as a hash). The CLI redacts a Claude
//! Code session transcript and uploads it with that token, and only that
//! token, while the claim is live; the file goes under the data dir, linked
//! to the task and the claim. Nothing is logged at upload: the submit lists
//! the transcripts its holder confirmed, each of which writes
//! `transcript_attached`, and every other upload of the claim is deleted
//! when the claim ends, however it ends.

use std::path::Path;

use magent_core::{Actor, ActorKind, Event, EventKind, LeaseId, Task, TaskId, TranscriptId};
use magent_policy::{DenyRule, check_transcript_read};
use magent_store::{StoreError, StoredTranscript, UploadGrant};
use serde::Serialize;
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};
use ulid::Ulid;

use crate::app::{App, HandleError, Principal};
use crate::tokens::{NewToken, hash_token};

/// Every upload token starts with this, so redaction (and a scanner) can
/// spot one; board tokens start with [`crate::TOKEN_PREFIX`].
pub const UPLOAD_TOKEN_PREFIX: &str = "mgu_";

/// The longest an upload token lives, even if its claim lasts longer.
pub const UPLOAD_TOKEN_HOURS: i64 = 12;

/// The largest transcript the board accepts, in bytes.
pub const MAX_TRANSCRIPT_BYTES: usize = 64 * 1024 * 1024;

/// The upload token a person's claim answers with, shown once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UploadToken {
    pub token: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

/// Why an upload, or a read of a claim's uploads, was refused. Not a
/// command, so nothing is logged: the board's state does not change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadRefusal {
    /// No token, an unknown one, or an expired upload token: 401.
    Unauthorized(String),
    /// A token that is not this claim's upload token, or a caller who does
    /// not hold the claim: 403.
    Forbidden(String),
    /// The claim is no longer live: 409.
    LeaseEnded(LeaseId),
    /// The claim's task was cancelled: 410.
    LeaseCancelled(LeaseId),
    /// A malformed session name or transcript: 400.
    Invalid(String),
    /// No such transcript, or not attached to a task: 404.
    NotFound(String),
    /// The type's `transcripts.read` rule does not let the caller read the
    /// task's transcripts: 403 (week 3, T2.4).
    NotReader(String),
}

impl UploadRefusal {
    pub fn rule(&self) -> &'static str {
        match self {
            UploadRefusal::Unauthorized(_) => "unauthorized",
            UploadRefusal::Forbidden(_) => "upload_scope",
            UploadRefusal::LeaseEnded(_) => "lease_mismatch",
            UploadRefusal::LeaseCancelled(_) => "lease_cancelled",
            UploadRefusal::Invalid(_) => "invalid_input",
            UploadRefusal::NotFound(_) => "transcript_not_found",
            UploadRefusal::NotReader(_) => DenyRule::TranscriptReader.as_str(),
        }
    }

    pub fn reason(&self) -> String {
        match self {
            UploadRefusal::Unauthorized(r)
            | UploadRefusal::Forbidden(r)
            | UploadRefusal::Invalid(r)
            | UploadRefusal::NotFound(r)
            | UploadRefusal::NotReader(r) => r.clone(),
            UploadRefusal::LeaseEnded(lease) => format!("lease {lease} is not live"),
            UploadRefusal::LeaseCancelled(lease) => {
                format!("lease {lease} ended: its task was cancelled")
            }
        }
    }
}

/// A session name: the Claude Code session id, or a name for a manual
/// upload. It is never part of a path, but it is shown and logged.
fn valid_session(session: &str) -> bool {
    !session.is_empty()
        && session.len() <= 128
        && session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
        out
    })
}

impl App {
    /// Issue the upload token for a person's new claim. Only a human actor's
    /// claim gets one (a person at the CLI, or their copilot): agents have
    /// no Claude Code session to keep. `None` if the lease is not live.
    pub async fn issue_upload_token(
        &self,
        kind: ActorKind,
        lease: LeaseId,
    ) -> Result<Option<UploadToken>, StoreError> {
        if kind != ActorKind::Human {
            return Ok(None);
        }
        let Some((task, live)) = self.store().lease(lease).await? else {
            return Ok(None);
        };
        let now = self.now();
        let token = NewToken::generate_with(UPLOAD_TOKEN_PREFIX);
        let grant = UploadGrant {
            lease,
            task,
            worker: live.worker,
            expires_at: now + Duration::hours(UPLOAD_TOKEN_HOURS),
        };
        self.store()
            .issue_upload_token(&token.hash, &grant, now)
            .await?;
        Ok(Some(UploadToken {
            token: token.secret,
            expires_at: grant.expires_at,
        }))
    }

    /// The claim's live lease, or why it is not live.
    async fn live_claim(
        &self,
        lease: LeaseId,
    ) -> Result<Result<TaskId, UploadRefusal>, StoreError> {
        if let Some((task, _)) = self.store().lease(lease).await? {
            return Ok(Ok(task));
        }
        Ok(Err(match self.store().cancelled_lease(lease).await? {
            Some(_) => UploadRefusal::LeaseCancelled(lease),
            None => UploadRefusal::LeaseEnded(lease),
        }))
    }

    /// Store one redacted transcript for the claim `lease`, with that
    /// claim's upload token. A second upload of the same session replaces
    /// the first while the claim is live.
    pub async fn upload_transcript(
        &self,
        token: Option<&str>,
        lease: LeaseId,
        session: &str,
        redactions: u64,
        body: &[u8],
    ) -> Result<Result<StoredTranscript, UploadRefusal>, HandleError> {
        let Some(token) = token.filter(|t| !t.is_empty()) else {
            return Ok(Err(UploadRefusal::Unauthorized(
                "the claim's upload token is required".into(),
            )));
        };
        let Some(grant) = self.store().upload_grant(&hash_token(token)).await? else {
            // A board token is real but the wrong kind: say so.
            return Ok(Err(match self.authenticate(token).await? {
                Some(_) => UploadRefusal::Forbidden(
                    "a transcript upload needs the claim's upload token, not a board token".into(),
                ),
                None => UploadRefusal::Unauthorized("unknown upload token".into()),
            }));
        };
        if grant.lease != lease {
            return Ok(Err(UploadRefusal::Forbidden(
                "this upload token is for another claim".into(),
            )));
        }
        let now = self.now();
        if now > grant.expires_at {
            return Ok(Err(UploadRefusal::Unauthorized(
                "the upload token has expired".into(),
            )));
        }
        let task = match self.live_claim(lease).await? {
            Ok(task) => task,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if !valid_session(session) {
            return Ok(Err(UploadRefusal::Invalid(
                "session is 1 to 128 letters, digits, dots, dashes or underscores".into(),
            )));
        }
        if body.is_empty() {
            return Ok(Err(UploadRefusal::Invalid(
                "the transcript is empty".into(),
            )));
        }
        if std::str::from_utf8(body).is_err() {
            return Ok(Err(UploadRefusal::Invalid(
                "the transcript is not UTF-8 text".into(),
            )));
        }

        Ok(Ok(self
            .store_transcript(task, lease, session, redactions, body, now)
            .await?))
    }

    /// Keep one redacted transcript waiting on the claim `lease`, for its
    /// submit to attach: the file under the data dir, and its row. A waiting
    /// transcript of the same session on the claim is replaced.
    pub(crate) async fn store_transcript(
        &self,
        task: TaskId,
        lease: LeaseId,
        session: &str,
        redactions: u64,
        body: &[u8],
        now: OffsetDateTime,
    ) -> Result<StoredTranscript, HandleError> {
        let id = TranscriptId(Ulid::generate());
        let path = format!("transcripts/{task}/{lease}/{id}.jsonl");
        let sha256 = hex(&Sha256::digest(body));
        write_file(&self.data_dir().join(&path), body).map_err(|err| {
            tracing::error!(error = %err, path, "could not write a transcript");
            HandleError::Io(err)
        })?;
        let stored = StoredTranscript {
            id,
            task,
            lease,
            session: session.to_owned(),
            path,
            bytes: body.len() as u64,
            sha256,
            redactions,
            uploaded_at: now,
            attached_at: None,
        };
        match self.store().put_transcript(&stored).await {
            Ok(replaced) => {
                if let Some(old) = replaced {
                    self.delete_file(&old);
                }
                Ok(stored)
            }
            Err(err) => {
                self.delete_file(&stored.path);
                Err(err.into())
            }
        }
    }

    /// The transcripts uploaded on a live claim, for its holder to confirm
    /// on submit. Only the claim's own worker, or the admin, may list them.
    pub async fn claim_transcripts(
        &self,
        principal: &Principal,
        lease: LeaseId,
    ) -> Result<Result<Vec<StoredTranscript>, UploadRefusal>, StoreError> {
        let Some((_, live)) = self.store().lease(lease).await? else {
            return Ok(self.live_claim(lease).await?.map(|_| Vec::new()));
        };
        let admin = principal.scope == magent_policy::Scope::Admin;
        if !admin && principal.actor.worker() != Some(&live.worker) {
            return Ok(Err(UploadRefusal::Forbidden(
                "only the claim's holder lists its uploads".into(),
            )));
        }
        Ok(Ok(self.store().lease_transcripts(lease).await?))
    }

    /// May this caller read the task's transcripts (T2.4)? See
    /// [`check_transcript_read`]: admins, the creator, a submitter, and
    /// whoever the type's `transcripts.read` rule allows; never an agent or
    /// a connector. A task whose type has no policy is readable by admins
    /// only.
    pub async fn may_read_transcripts(
        &self,
        principal: &Principal,
        task: &Task,
    ) -> Result<Result<(), UploadRefusal>, StoreError> {
        if principal.scope == magent_policy::Scope::Admin {
            return Ok(Ok(()));
        }
        let policies = self.policies();
        let Some(policy) = policies.get(&task.task_type) else {
            return Ok(Err(UploadRefusal::NotReader(format!(
                "no policy for task type {:?}",
                task.task_type
            ))));
        };
        let worker = match principal.actor.worker() {
            Some(id) => self.store().worker(id).await?,
            None => None,
        };
        let submitters: Vec<Actor> = self
            .store()
            .task_events(task.id)
            .await?
            .into_iter()
            .filter(|e| matches!(e.kind, EventKind::TranscriptAttached { .. }))
            .map(|e| e.actor)
            .collect();
        Ok(check_transcript_read(
            &principal.actor,
            principal.scope,
            task,
            policy,
            worker.as_ref(),
            &submitters,
        )
        .map_err(|denial| UploadRefusal::NotReader(denial.reason)))
    }

    /// The transcripts attached to a task, for a reader it allows.
    pub async fn task_transcripts(
        &self,
        principal: &Principal,
        id: TaskId,
    ) -> Result<Result<Vec<StoredTranscript>, UploadRefusal>, StoreError> {
        let Some(task) = self.store().task(id).await? else {
            return Ok(Err(UploadRefusal::NotFound(format!("task {id} not found"))));
        };
        if let Err(refusal) = self.may_read_transcripts(principal, &task).await? {
            return Ok(Err(refusal));
        }
        Ok(Ok(self.store().task_transcripts(id).await?))
    }

    /// An attached transcript and its file, for a reader its task allows.
    pub async fn attached_transcript(
        &self,
        principal: &Principal,
        id: TranscriptId,
    ) -> Result<Result<(StoredTranscript, Vec<u8>), UploadRefusal>, HandleError> {
        let not_found = || UploadRefusal::NotFound(format!("transcript {id} not found"));
        let Some(stored) = self.store().transcript(id).await? else {
            return Ok(Err(not_found()));
        };
        if stored.attached_at.is_none() {
            return Ok(Err(not_found()));
        }
        let Some(task) = self.store().task(stored.task).await? else {
            return Ok(Err(not_found()));
        };
        if let Err(refusal) = self.may_read_transcripts(principal, &task).await? {
            return Ok(Err(refusal));
        }
        let bytes = std::fs::read(self.data_dir().join(&stored.path)).map_err(HandleError::Io)?;
        Ok(Ok((stored, bytes)))
    }

    /// After an append: every lease the events ended drops its upload token
    /// and the transcripts still waiting on it. The command already landed,
    /// so a failure here is logged, not returned.
    pub(crate) async fn lease_ended(&self, events: &[Event]) {
        for event in events {
            let lease = match &event.kind {
                EventKind::LeaseReleased { lease, .. }
                | EventKind::LeaseExpired { lease, .. }
                | EventKind::ResultSubmitted { lease, .. }
                | EventKind::TaskCancelled {
                    lease: Some(lease), ..
                } => *lease,
                _ => continue,
            };
            match self.store().drop_lease_uploads(lease).await {
                Ok(paths) => paths.iter().for_each(|p| self.delete_file(p)),
                Err(err) => {
                    tracing::warn!(error = %err, %lease, "could not drop a claim's uploads");
                }
            }
            // Week 7, day 7: a copilot claim's chat ends with it; what the
            // person attached is kept as the claim's transcript. The
            // sweeper drops what a failure here leaves.
            if let Err(err) = self.store().drop_lease_messages(lease).await {
                tracing::warn!(error = %err, %lease, "could not drop a claim's chat");
            }
            // Readers waiting on the chat learn that the claim ended.
            self.chat_signal().notify_waiters();
        }
    }

    pub(crate) fn delete_file(&self, path: &str) {
        let full = self.data_dir().join(path);
        if let Err(err) = std::fs::remove_file(&full)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(error = %err, path = %full.display(), "could not delete a transcript");
        }
    }
}

/// Write the whole file under a temporary name, then rename it, so a
/// reader never sees half a transcript.
fn write_file(path: &Path, body: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let partial = path.with_extension("partial");
    std::fs::write(&partial, body)?;
    std::fs::rename(&partial, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_names_are_plain() {
        assert!(valid_session("4f0c2b1e-9a7d-4c11-8f3e-1d2c3b4a5f60"));
        assert!(valid_session("manual.notes_1"));
        assert!(!valid_session(""));
        assert!(!valid_session("../etc/passwd"));
        assert!(!valid_session(&"a".repeat(129)));
    }
}
