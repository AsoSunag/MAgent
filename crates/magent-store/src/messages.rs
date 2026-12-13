//! Week 7, day 7: the chat of a copilot claim.
//!
//! A person and the worker working their task as its copilot talk through
//! the board, so neither needs to reach the other's machine. Messages are
//! operational state, like leases and waiting transcripts: nothing reads
//! them to decide a command, replay never sees them, and they are dropped
//! when the claim ends. The person may attach the chat to their submit as
//! the claim's transcript, which `transcript_attached` then records.

use magent_core::{LeaseId, TaskId};
use serde::Serialize;
use serde_json::Value;
use sqlx::FromRow;
use time::OffsetDateTime;

use crate::error::StoreError;
use crate::rows::{parse_id, time_to_text};
use crate::store::Store;

/// The longest message body the board keeps, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024;

/// The most messages one claim's chat holds.
pub const MAX_CHAT_MESSAGES: usize = 1000;

/// The most bytes one claim's chat holds: its bodies and proposals, as
/// stored. Kept well under the 64 MiB a transcript may be, since the chat
/// is kept as JSON lines, where escaping can make a body up to six times
/// longer (a control character becomes `\u0000`): 8 MiB stays under 48 MiB.
pub const MAX_CHAT_BYTES: usize = 8 * 1024 * 1024;

/// One message of a copilot claim's chat.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatMessage {
    /// Its place in the chat: later messages have larger numbers.
    pub seq: i64,
    pub lease: LeaseId,
    pub task: TaskId,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// `person` or `worker`.
    pub author: String,
    /// The person's id or the worker's.
    pub name: String,
    pub body: String,
    /// A result the worker proposes, which the person may submit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Value>,
}

#[derive(FromRow)]
struct MessageRow {
    seq: i64,
    lease_id: String,
    task_id: String,
    at: String,
    author: String,
    name: String,
    body: String,
    proposal: Option<String>,
}

impl TryFrom<MessageRow> for ChatMessage {
    type Error = StoreError;

    fn try_from(row: MessageRow) -> Result<Self, StoreError> {
        const T: &str = "lease_messages";
        let at = OffsetDateTime::parse(&row.at, &time::format_description::well_known::Rfc3339)
            .map_err(|e| StoreError::corrupt(T, format!("at {:?}: {e}", row.at)))?;
        let proposal = row
            .proposal
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|e| StoreError::corrupt(T, format!("proposal: {e}")))?;
        Ok(ChatMessage {
            seq: row.seq,
            lease: parse_id(T, &row.lease_id)?,
            task: parse_id(T, &row.task_id)?,
            at,
            author: row.author,
            name: row.name,
            body: row.body,
            proposal,
        })
    }
}

impl Store {
    /// Add a message to a claim's chat; answers it with its number.
    /// `None`, and nothing added, when the chat already holds
    /// [`MAX_CHAT_MESSAGES`] messages or the message would take it past
    /// [`MAX_CHAT_BYTES`]: the check and the insert are one statement, so
    /// two posts at once cannot both pass it.
    #[allow(clippy::too_many_arguments)]
    pub async fn add_message(
        &self,
        lease: LeaseId,
        task: TaskId,
        at: OffsetDateTime,
        author: &str,
        name: &str,
        body: &str,
        proposal: Option<&Value>,
    ) -> Result<Option<ChatMessage>, StoreError> {
        let proposal_text = proposal.map(Value::to_string);
        let size = body.len() + proposal_text.as_ref().map_or(0, String::len);
        let seq: Option<i64> = sqlx::query_scalar(
            "INSERT INTO lease_messages (lease_id, task_id, at, author, name, body, proposal) \
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7 \
             WHERE (SELECT COUNT(*) FROM lease_messages WHERE lease_id = ?1) < ?8 \
               AND (SELECT COALESCE(SUM(LENGTH(CAST(body AS BLOB)) \
                                        + COALESCE(LENGTH(CAST(proposal AS BLOB)), 0)), 0) \
                    FROM lease_messages WHERE lease_id = ?1) + ?9 <= ?10 \
             RETURNING seq",
        )
        .bind(lease.to_string())
        .bind(task.to_string())
        .bind(time_to_text(at)?)
        .bind(author)
        .bind(name)
        .bind(body)
        .bind(proposal_text)
        .bind(MAX_CHAT_MESSAGES as i64)
        .bind(size as i64)
        .bind(MAX_CHAT_BYTES as i64)
        .fetch_optional(self.write_pool())
        .await?;
        Ok(seq.map(|seq| ChatMessage {
            seq,
            lease,
            task,
            at,
            author: author.to_owned(),
            name: name.to_owned(),
            body: body.to_owned(),
            proposal: proposal.cloned(),
        }))
    }

    /// A claim's messages after `after`, oldest first, at most `limit`.
    pub async fn messages(
        &self,
        lease: LeaseId,
        after: i64,
        limit: i64,
    ) -> Result<Vec<ChatMessage>, StoreError> {
        sqlx::query_as::<_, MessageRow>(
            "SELECT seq, lease_id, task_id, at, author, name, body, proposal \
             FROM lease_messages WHERE lease_id = ? AND seq > ? ORDER BY seq LIMIT ?",
        )
        .bind(lease.to_string())
        .bind(after)
        .bind(limit)
        .fetch_all(self.read_pool())
        .await?
        .into_iter()
        .map(ChatMessage::try_from)
        .collect()
    }

    /// A claim ended: forget its chat. Returns how many messages went.
    pub async fn drop_lease_messages(&self, lease: LeaseId) -> Result<u64, StoreError> {
        let done = sqlx::query("DELETE FROM lease_messages WHERE lease_id = ?")
            .bind(lease.to_string())
            .execute(self.write_pool())
            .await?;
        Ok(done.rows_affected())
    }

    /// Forget the chats of claims that are no longer live: what a failed
    /// drop at the claim's end left behind. The sweeper runs it.
    pub async fn purge_ended_chats(&self) -> Result<u64, StoreError> {
        let done = sqlx::query(
            "DELETE FROM lease_messages WHERE lease_id NOT IN (SELECT lease_id FROM leases)",
        )
        .execute(self.write_pool())
        .await?;
        Ok(done.rows_affected())
    }
}
