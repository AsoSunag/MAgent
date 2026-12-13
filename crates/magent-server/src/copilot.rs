//! Week 7, day 7: copilot mode.
//!
//! A person asks for any matching worker to work a task as their copilot
//! (`copilot_requested`); a worker that accepts copilot requests claims it
//! in copilot mode, and the claim is the person's with that worker
//! attached. Here: the chat between the two, through the board, so neither
//! needs to reach the other's machine; the chat kept as the claim's
//! transcript when the person attaches it to their submit; and where a
//! waiting request stands.
//!
//! The chat is operational state, like leases: no command reads it and no
//! event records a message. Only the claim's two parties read or write it,
//! and only while the claim is live; it is dropped when the claim ends.

use std::time::Duration;

use magent_core::{Actor, Copilot, LeaseId, LiveLease, Task, TaskId, TranscriptId, WorkerId};
use magent_store::{ChatMessage, MAX_CHAT_BYTES, MAX_CHAT_MESSAGES, MAX_MESSAGE_BYTES, StoreError};
use serde::Serialize;
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::app::{App, HandleError, Principal};
use crate::redact::Redactor;
use crate::transcripts::MAX_TRANSCRIPT_BYTES;

/// The longest a read of the chat waits for a new message.
pub const MAX_CHAT_WAIT: Duration = Duration::from_secs(25);

/// The most messages one read answers with.
pub const CHAT_PAGE: i64 = 200;

/// The session name a chat attached as a transcript carries.
pub const CHAT_SESSION: &str = "copilot-chat";

/// Why a chat route refused. Not a command, so nothing is logged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatRefusal {
    /// The claim is no longer live: 409.
    LeaseEnded(LeaseId),
    /// The claim's task was cancelled: 410.
    LeaseCancelled(LeaseId),
    /// The claim is not in copilot mode: 409.
    NotCopilot(LeaseId),
    /// The caller is neither the person nor the worker of the claim: 403.
    NotParty(String),
    /// A malformed message: 400.
    Invalid(String),
    /// A proposal that fails the type's output schema: 400.
    Proposal(String),
    /// The chat holds as many messages or bytes as a chat may: 409.
    ChatFull(String),
}

impl ChatRefusal {
    pub fn rule(&self) -> &'static str {
        match self {
            ChatRefusal::LeaseEnded(_) => "lease_mismatch",
            ChatRefusal::LeaseCancelled(_) => "lease_cancelled",
            ChatRefusal::NotCopilot(_) => "copilot.not_copilot",
            ChatRefusal::NotParty(_) => "copilot.not_party",
            ChatRefusal::Invalid(_) => "invalid_input",
            ChatRefusal::Proposal(_) => "policy.output_schema",
            ChatRefusal::ChatFull(_) => "copilot.chat_full",
        }
    }

    pub fn reason(&self) -> String {
        match self {
            ChatRefusal::LeaseEnded(lease) => format!("lease {lease} is not live"),
            ChatRefusal::LeaseCancelled(lease) => {
                format!("lease {lease} ended: its task was cancelled")
            }
            ChatRefusal::NotCopilot(lease) => {
                format!("lease {lease} is not a copilot claim: it has no chat")
            }
            ChatRefusal::NotParty(reason)
            | ChatRefusal::Invalid(reason)
            | ChatRefusal::Proposal(reason)
            | ChatRefusal::ChatFull(reason) => reason.clone(),
        }
    }
}

/// Who is speaking in a copilot claim's chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Party {
    /// The person whose claim it is.
    Person,
    /// The worker working it as their copilot.
    Worker,
}

impl Party {
    pub fn as_str(self) -> &'static str {
        match self {
            Party::Person => "person",
            Party::Worker => "worker",
        }
    }
}

/// A copilot claim, as one of its parties sees it.
struct Chat {
    task: Task,
    copilot: Copilot,
    party: Party,
}

/// Where a copilot request stands (`GET /tasks/{id}/copilot`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CopilotStatus {
    /// The person who asked.
    pub person: String,
    #[serde(with = "time::serde::rfc3339")]
    pub requested_at: OffsetDateTime,
    /// `waiting` for a worker, or `working` once one claimed it.
    pub state: &'static str,
    /// The worker working the task as the person's copilot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker: Option<WorkerId>,
    /// The claim, once a worker took the request: shown to the person and
    /// to admins only, for the chat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease: Option<LeaseId>,
    /// Requests with the same requirements made earlier and still waiting:
    /// they are taken first.
    pub ahead: usize,
    /// The active agents whose labels meet the task's requirements. Whether
    /// each accepts copilot requests is up to its runtime: it says so when
    /// it asks for work.
    pub workers: Vec<WorkerId>,
    /// The pools whose workers' labels meet them, the scaler's first choice
    /// first.
    pub pools: Vec<String>,
    /// The limit that holds the first-choice pool below what its queue
    /// asks for, if one does, such as `provider` or `max`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capped_by: Option<String>,
    /// No active agent and no pool could take the request: it would wait
    /// forever.
    pub unmatched: bool,
}

impl App {
    /// The live copilot claim `lease`, if `principal` is one of its two
    /// parties: the person (in the UI, at the CLI or through any of their
    /// worker records) or the agent holding the lease. A claim whose lease
    /// has expired is ended here already, before the sweeper records it, as
    /// the submit's own check would find it.
    async fn chat(
        &self,
        principal: &Principal,
        lease: LeaseId,
    ) -> Result<Result<(Chat, LiveLease), ChatRefusal>, StoreError> {
        let Some((task_id, live)) = self.store().lease(lease).await? else {
            return Ok(Err(match self.store().cancelled_lease(lease).await? {
                Some(_) => ChatRefusal::LeaseCancelled(lease),
                None => ChatRefusal::LeaseEnded(lease),
            }));
        };
        if self.now() > live.expires_at {
            return Ok(Err(ChatRefusal::LeaseEnded(lease)));
        }
        let Some(task) = self.store().task(task_id).await? else {
            return Ok(Err(ChatRefusal::LeaseEnded(lease)));
        };
        let Some(copilot) = task
            .copilot
            .clone()
            .filter(|c| c.worker.as_ref() == Some(&live.worker))
        else {
            return Ok(Err(ChatRefusal::NotCopilot(lease)));
        };
        let party = match &principal.actor {
            Actor::Agent { worker, .. } if *worker == live.worker => Party::Worker,
            Actor::Human { id, .. } if *id == copilot.person => Party::Person,
            _ => {
                return Ok(Err(ChatRefusal::NotParty(format!(
                    "only {} and the worker {} read and write this chat",
                    copilot.person, live.worker
                ))));
            }
        };
        Ok(Ok((
            Chat {
                task,
                copilot,
                party,
            },
            live,
        )))
    }

    /// Add a message to a copilot claim's chat, from the person or the
    /// worker. Only the worker proposes a result, which must meet the
    /// type's output schema, since the person may submit it as it is.
    pub async fn post_message(
        &self,
        principal: &Principal,
        lease: LeaseId,
        body: &str,
        proposal: Option<Value>,
    ) -> Result<Result<ChatMessage, ChatRefusal>, StoreError> {
        let (chat, _) = match self.chat(principal, lease).await? {
            Ok(chat) => chat,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if body.trim().is_empty() {
            return Ok(Err(ChatRefusal::Invalid("the message is empty".into())));
        }
        if body.len() > MAX_MESSAGE_BYTES {
            return Ok(Err(ChatRefusal::Invalid(format!(
                "a message is at most {MAX_MESSAGE_BYTES} bytes"
            ))));
        }
        if let Some(proposal) = &proposal {
            if chat.party != Party::Worker {
                return Ok(Err(ChatRefusal::Invalid(
                    "only the worker proposes a result; the person submits it".into(),
                )));
            }
            let policies = self.policies();
            if let Some(schema) = policies
                .get(&chat.task.task_type)
                .and_then(|policy| policy.output_schema())
                && let Err(reason) = schema.check(proposal)
            {
                return Ok(Err(ChatRefusal::Proposal(format!(
                    "the proposal does not match the {} output_schema: {reason}",
                    chat.task.task_type
                ))));
            }
        }
        let name = match chat.party {
            Party::Person => chat.copilot.person.clone(),
            Party::Worker => chat
                .copilot
                .worker
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
        };
        let Some(message) = self
            .store()
            .add_message(
                lease,
                chat.task.id,
                self.now(),
                chat.party.as_str(),
                &name,
                body,
                proposal.as_ref(),
            )
            .await?
        else {
            return Ok(Err(ChatRefusal::ChatFull(format!(
                "the chat is full: a chat holds at most {MAX_CHAT_MESSAGES} messages \
                 and {MAX_CHAT_BYTES} bytes"
            ))));
        };
        self.chat_signal().notify_waiters();
        Ok(Ok(message))
    }

    /// The messages of a copilot claim's chat after `after`, oldest first.
    /// With none yet, waits up to `wait` (at most [`MAX_CHAT_WAIT`]) for
    /// one, so a reader follows the chat without polling hard. A claim that
    /// ends while it waits is answered as ended.
    pub async fn read_messages(
        &self,
        principal: &Principal,
        lease: LeaseId,
        after: i64,
        wait: Duration,
    ) -> Result<Result<Vec<ChatMessage>, ChatRefusal>, StoreError> {
        let deadline = tokio::time::Instant::now() + wait.min(MAX_CHAT_WAIT);
        loop {
            // Listen before reading, so a message that lands in between
            // still wakes this reader.
            let notified = self.chat_signal().notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Err(refusal) = self.chat(principal, lease).await? {
                return Ok(Err(refusal));
            }
            let messages = self.store().messages(lease, after, CHAT_PAGE).await?;
            if !messages.is_empty() || tokio::time::Instant::now() >= deadline {
                return Ok(Ok(messages));
            }
            // A timeout reads once more, then answers what it finds.
            let _ = tokio::time::timeout_at(deadline, notified).await;
        }
    }

    /// Keep a copilot claim's chat as a transcript waiting on the claim,
    /// for the person's submit to attach (design decision 10): JSON lines,
    /// one message a line, redacted by the board with the CLI's passes.
    /// Only the person attaches it. `None` when the chat is empty.
    pub async fn chat_transcript(
        &self,
        principal: &Principal,
        lease: LeaseId,
    ) -> Result<Result<Option<TranscriptId>, ChatRefusal>, HandleError> {
        let (chat, _) = match self.chat(principal, lease).await? {
            Ok(chat) => chat,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if chat.party != Party::Person {
            return Ok(Err(ChatRefusal::NotParty(format!(
                "only {} attaches the chat to their submit",
                chat.copilot.person
            ))));
        }
        let mut lines = String::new();
        let mut after = 0;
        loop {
            let page = self.store().messages(lease, after, CHAT_PAGE).await?;
            let Some(last) = page.last() else {
                break;
            };
            after = last.seq;
            for message in &page {
                let mut line = json!({
                    "type": "copilot_message",
                    "seq": message.seq,
                    "at": message
                        .at
                        .format(&time::format_description::well_known::Rfc3339)
                        .unwrap_or_default(),
                    "author": message.author,
                    "name": message.name,
                    "body": message.body,
                });
                if let Some(proposal) = &message.proposal {
                    line["proposal"] = proposal.clone();
                }
                lines.push_str(&line.to_string());
                lines.push('\n');
            }
        }
        if lines.is_empty() {
            return Ok(Ok(None));
        }
        let redacted = Redactor::from_process_env().redact(&lines);
        // The chat's own limits keep it well under this; a transcript past
        // it is refused rather than stored.
        if redacted.text.len() > MAX_TRANSCRIPT_BYTES {
            return Ok(Err(ChatRefusal::ChatFull(format!(
                "the chat comes to {} bytes as a transcript, more than the \
                 {MAX_TRANSCRIPT_BYTES} a transcript may be",
                redacted.text.len()
            ))));
        }
        let stored = self
            .store_transcript(
                chat.task.id,
                lease,
                CHAT_SESSION,
                redacted.total() as u64,
                redacted.text.as_bytes(),
                self.now(),
            )
            .await?;
        Ok(Ok(Some(stored.id)))
    }

    /// The oldest copilot request still waiting that `labels` meet: what a
    /// worker accepting copilot requests takes next. A request whose type
    /// has as many claims as its `claim.max_concurrent` allows is passed
    /// over, as the plain queue passes over that type.
    pub async fn next_copilot_request(
        &self,
        labels: &magent_core::Labels,
    ) -> Result<Option<TaskId>, StoreError> {
        let policies = self.policies();
        let mut full = Vec::new();
        for task_type in policies.task_types() {
            if self.at_concurrency_limit(&policies, task_type).await? {
                full.push(task_type.to_owned());
            }
        }
        Ok(self
            .store()
            .next_copilot_request(labels, &full)
            .await?
            .map(|task| task.id))
    }

    /// Where the task's copilot request stands, if it has one. `lease` is
    /// filled only for `reader`s who may chat: the person, or an admin.
    pub async fn copilot_status(
        &self,
        task: &Task,
        reader: &Principal,
    ) -> Result<Option<CopilotStatus>, StoreError> {
        let Some(copilot) = task.copilot.clone() else {
            return Ok(None);
        };
        let waiting = copilot.is_waiting();
        let ahead = if waiting {
            usize::try_from(self.store().copilot_ahead(task.id).await?).unwrap_or(usize::MAX)
        } else {
            0
        };
        // People poll this while they wait: the demand is shared between
        // them until the board moves (`cached_demand`).
        let demand = self.cached_demand().await?;
        let group = demand
            .groups
            .iter()
            .find(|g| g.copilot && g.task_type == task.task_type && g.requires == task.requires);
        let (workers, pools) = group.map_or((Vec::new(), Vec::new()), |g| {
            (g.workers.clone(), g.pools.clone())
        });
        let capped_by = pools.first().and_then(|first| {
            demand
                .pools
                .iter()
                .find(|p| p.pool == *first)
                .and_then(|p| p.capped_by.clone())
        });
        let sees_lease = reader.scope == magent_policy::Scope::Admin
            || matches!(&reader.actor, Actor::Human { id, .. } if *id == copilot.person);
        let lease = match (&copilot.worker, sees_lease) {
            (Some(_), true) => self.store().task_lease(task.id).await?.map(|l| l.lease),
            _ => None,
        };
        Ok(Some(CopilotStatus {
            person: copilot.person,
            requested_at: copilot.requested_at,
            state: if waiting { "waiting" } else { "working" },
            worker: copilot.worker,
            lease,
            ahead,
            unmatched: waiting && workers.is_empty() && pools.is_empty(),
            workers,
            pools,
            capped_by,
        }))
    }
}
