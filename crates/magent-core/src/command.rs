use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{LeaseId, TaskId};
use crate::task::{NewTask, TaskPatch};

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
    Cancel {
        id: TaskId,
        #[serde(default)]
        reason: Option<String>,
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
    Submit {
        lease: LeaseId,
        result: Value,
    },
    /// Issued only by the lease sweeper, as the `System` actor.
    ExpireLease {
        lease: LeaseId,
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
        }
    }

    /// The task the command names directly, if any. Lease commands name a
    /// lease; the handler finds its task.
    pub fn task_id(&self) -> Option<TaskId> {
        match self {
            Command::Update { id, .. }
            | Command::Cancel { id, .. }
            | Command::Comment { id, .. } => Some(*id),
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
        }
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
