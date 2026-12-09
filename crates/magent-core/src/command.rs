use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{LeaseId, TaskId, TranscriptId, WorkerId};
use crate::task::{NewTask, TaskPatch};
use crate::worker::NewWorker;

/// Something an actor asks the board to do. [`crate::decide`] answers it with
/// events or a [`crate::Rejection`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    Create(NewTask),
    /// Optimistic concurrency: `expected_version` must equal the task's
    /// current version. Every task event bumps the version, comments
    /// included, so an update based on a read taken before a comment gets a
    /// version conflict and must re-read. This is deliberate: the version
    /// counts the task's events, which replay checks.
    Update {
        id: TaskId,
        expected_version: u64,
        patch: TaskPatch,
    },
    /// `expected_version` is optional (week 4, T1.1): with one, a cancel
    /// based on a stale read is refused as a version conflict, exactly as an
    /// update is, so a claim that lands between a caller's read and its
    /// cancel is kept. Without one, the cancel applies to whatever version
    /// the task is at, as it did in weeks 1 to 3.
    Cancel {
        id: TaskId,
        #[serde(default)]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_version: Option<u64>,
    },
    Comment {
        id: TaskId,
        body: String,
    },
    Claim {
        target: ClaimTarget,
    },
    Heartbeat {
        lease: LeaseId,
    },
    Release {
        lease: LeaseId,
    },
    /// Submit the result. `transcripts` are the session transcripts the
    /// holder confirmed, out of those uploaded on this lease (D8): each
    /// writes `transcript_attached` before `result_submitted`, and the
    /// rest are dropped. Absent from week 1 commands.
    Submit {
        lease: LeaseId,
        result: Value,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        transcripts: Vec<TranscriptId>,
    },
    /// Issued only by the lease sweeper, as the `System` actor.
    ExpireLease {
        lease: LeaseId,
    },
    /// Issued only by the sweeper, as the `System` actor: delete an
    /// attached transcript past its type's retention (week 3, T2.4).
    ExpireTranscript {
        id: TaskId,
        transcript: TranscriptId,
    },
    /// Accept a result that awaits approval: the task is done. Only the
    /// type's `approve` rule may, and never the submitter.
    Approve {
        id: TaskId,
    },
    /// Send a result back: the task returns to the queue with the feedback
    /// on it, for the next claimer.
    Reject {
        id: TaskId,
        feedback: String,
    },
    /// Register a worker and issue its first token. Registry commands act on
    /// a worker's stream and need the admin scope.
    RegisterWorker(NewWorker),
    /// Replace the worker's capabilities with this list.
    ChangeCapabilities {
        worker: WorkerId,
        capabilities: Vec<String>,
    },
    /// Revoke the worker's token and release its claims.
    DisableWorker {
        worker: WorkerId,
        #[serde(default)]
        reason: Option<String>,
    },
    /// Let a disabled worker work again. Its old token stays revoked: rotate
    /// to get a new one.
    EnableWorker {
        worker: WorkerId,
    },
    /// Issue a new token and revoke the current one.
    RotateToken {
        worker: WorkerId,
    },
}

/// Which task a claim is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum ClaimTarget {
    /// One named task.
    Task { id: TaskId },
    /// The highest-priority queued task of a type; the handler resolves it to
    /// one task before calling `decide`.
    Next { task_type: String },
}

impl Command {
    /// The name policies and `command_rejected` events use.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Create(_) => "task.create",
            Command::Update { .. } => "task.update",
            Command::Cancel { .. } => "task.cancel",
            Command::Comment { .. } => "task.comment",
            Command::Claim { .. } => "claim",
            Command::Heartbeat { .. } => "heartbeat",
            Command::Release { .. } => "release",
            Command::Submit { .. } => "submit",
            Command::ExpireLease { .. } => "lease.expire",
            Command::ExpireTranscript { .. } => "transcript.expire",
            Command::Approve { .. } => "task.approve",
            Command::Reject { .. } => "task.reject",
            Command::RegisterWorker(_) => "worker.register",
            Command::ChangeCapabilities { .. } => "worker.capabilities",
            Command::DisableWorker { .. } => "worker.disable",
            Command::EnableWorker { .. } => "worker.enable",
            Command::RotateToken { .. } => "worker.rotate_token",
        }
    }

    /// The task the command names directly, if any. Lease commands name a
    /// lease; the handler finds its task.
    pub fn task_id(&self) -> Option<TaskId> {
        match self {
            Command::Update { id, .. }
            | Command::Cancel { id, .. }
            | Command::Comment { id, .. }
            | Command::Approve { id }
            | Command::Reject { id, .. }
            | Command::ExpireTranscript { id, .. } => Some(*id),
            Command::Claim {
                target: ClaimTarget::Task { id },
            } => Some(*id),
            Command::Create(_)
            | Command::Claim {
                target: ClaimTarget::Next { .. },
            }
            | Command::Heartbeat { .. }
            | Command::Release { .. }
            | Command::Submit { .. }
            | Command::ExpireLease { .. } => None,
            Command::RegisterWorker(_)
            | Command::ChangeCapabilities { .. }
            | Command::DisableWorker { .. }
            | Command::EnableWorker { .. }
            | Command::RotateToken { .. } => None,
        }
    }

    /// The worker a registry command acts on; `None` for task commands.
    pub fn worker_id(&self) -> Option<&WorkerId> {
        match self {
            Command::RegisterWorker(new) => Some(&new.id),
            Command::ChangeCapabilities { worker, .. }
            | Command::DisableWorker { worker, .. }
            | Command::EnableWorker { worker }
            | Command::RotateToken { worker } => Some(worker),
            _ => None,
        }
    }

    /// A registry command, on a worker's stream.
    pub fn is_registry(&self) -> bool {
        self.worker_id().is_some()
    }

    /// The lease a lease command acts on.
    pub fn lease(&self) -> Option<LeaseId> {
        match self {
            Command::Heartbeat { lease }
            | Command::Release { lease }
            | Command::Submit { lease, .. }
            | Command::ExpireLease { lease } => Some(*lease),
            _ => None,
        }
    }
}
