use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{LeaseId, TaskId, TranscriptId, WorkerId};
use crate::task::{Autonomy, NewTask, TaskPatch};
use crate::worker::{Labels, NewWorker};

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
    /// Ask for any matching worker to work a queued task as the person's
    /// copilot (week 7, day 7). Only a person who may claim the task
    /// themselves; the task is held for the request until a worker claims
    /// it in copilot mode or the request is cancelled.
    RequestCopilot {
        id: TaskId,
    },
    /// Withdraw a copilot request no worker has taken yet: the person who
    /// made it, or an admin.
    CancelCopilotRequest {
        id: TaskId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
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
    /// Replace the worker's labels with these (week 7, design decision
    /// 18). An empty map removes them all. `reason` says why, for the
    /// worker's history: labels decide which tasks it may claim.
    ChangeLabels {
        worker: WorkerId,
        labels: Labels,
        reason: String,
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
    /// Add a task type to the board, built from the chore template (week 6,
    /// design decision 16). Policy commands act on the type's policy stream
    /// and only an admin person may issue them.
    CreateTaskType {
        #[serde(rename = "task_type")]
        new: NewTaskType,
        /// Why, for the type's history.
        reason: String,
        /// Where the person made the change: `cli`, `ui` or `mcp`.
        channel: String,
    },
    /// Move a task type to another rung of the ladder.
    SetRung {
        task_type: String,
        to: Autonomy,
        reason: String,
        channel: String,
        /// The policy's revision when the person read it. With one, a change
        /// based on a stale read is refused as a version conflict.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<u64>,
    },
    /// Set or clear a task type's `claim.max_concurrent` (week 7, day 6):
    /// how many of its tasks may be claimed at once, whoever claims them.
    /// `None` takes the limit away. Only an admin person may issue it.
    SetMaxConcurrent {
        task_type: String,
        max: Option<u32>,
        reason: String,
        channel: String,
        /// The policy's revision when the person read it. With one, a change
        /// based on a stale read is refused as a version conflict.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<u64>,
    },
    /// Change a pool (week 7, design decision 19). `changes` is a JSON
    /// merge patch (RFC 7396) over the pool as a pool file holds it, such
    /// as `{"scale": {"max": 5}}`; the pool's name cannot change. Only an
    /// admin person may issue it.
    ChangePool {
        pool: String,
        changes: Value,
        reason: String,
        /// Where the person made the change: `cli`, `ui` or `mcp`.
        channel: String,
        /// The pool's revision when the person read it. With one, a change
        /// based on a stale read is refused as a version conflict.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<u64>,
    },
    /// Make slot `slot` of a pool ready for an instance (week 7, design
    /// decision 19): its worker registered, or brought in line with the
    /// pool and enabled, and a one-time join code issued for the instance.
    /// Only the admin token or a scaler whose capabilities name the pool.
    StartSlot {
        pool: String,
        slot: u32,
    },
    /// Disable slot `slot`'s worker, which revokes its token and releases
    /// its claims: the scaler stopped its instance, or found it gone. A
    /// slot already disabled is left as it is.
    StopSlot {
        pool: String,
        slot: u32,
        reason: String,
    },
    /// Record a scale step: the instances running before, the size the
    /// scaler chose, and the demand it saw. Changes nothing else.
    RecordScale {
        pool: String,
        from: u32,
        to: u32,
        queued: u64,
        wanted: u32,
    },
    /// Tell the board what a pool's provider has room for (week 7, day 6):
    /// the instances of the pool it runs and how many more fit. The board
    /// keeps it in memory, as a fact about the machine, applies it as the
    /// pool's provider limit, and records `pool_capped` or `pool_uncapped`
    /// when the limit that binds the pool changes.
    ReportCapacity {
        pool: String,
        running: u32,
        fits: u32,
    },
}

/// A task type a person creates on the board (week 6, design decision 16):
/// what the form asks for. Everything else comes from the chore template:
/// people create it, a person or their copilot claims it, and another
/// person approves its results.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTaskType {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub autonomy: Autonomy,
    /// The JSON Schema of a task's inputs; an object with any properties if
    /// left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    /// The JSON Schema of a result. A type above L2 needs one, because its
    /// results apply without a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

/// Which task a claim is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum ClaimTarget {
    /// One named task.
    Task { id: TaskId },
    /// The highest-priority queued task of a type that the worker's labels
    /// match; the handler resolves it to one task before calling `decide`.
    Next { task_type: String },
    /// The same over several types at once (week 7), so a generic worker
    /// asks for any of its capabilities in one call: the highest-priority
    /// queued task of any of them that the worker's labels match.
    Any { task_types: Vec<String> },
    /// A person's copilot request on one task (week 7, day 7): an agent
    /// worker that accepts copilot requests takes it as that person's
    /// copilot. Matched on the worker's labels, not on its capabilities.
    Copilot { id: TaskId },
}

impl ClaimTarget {
    /// Whether a task of `task_type` is one this claim asked for. A claim of
    /// one named task asks for whatever type it has.
    pub fn names_type(&self, task_type: &str) -> bool {
        match self {
            ClaimTarget::Task { .. } | ClaimTarget::Copilot { .. } => true,
            ClaimTarget::Next { task_type: wanted } => wanted == task_type,
            ClaimTarget::Any { task_types } => task_types.iter().any(|t| t == task_type),
        }
    }

    /// Whether this is a claim of a person's copilot request.
    pub fn is_copilot(&self) -> bool {
        matches!(self, ClaimTarget::Copilot { .. })
    }

    /// The task types a claim of the next task asks for; empty for a claim
    /// of one named task.
    pub fn task_types(&self) -> &[String] {
        match self {
            ClaimTarget::Task { .. } | ClaimTarget::Copilot { .. } => &[],
            ClaimTarget::Next { task_type } => std::slice::from_ref(task_type),
            ClaimTarget::Any { task_types } => task_types,
        }
    }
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
            Command::RequestCopilot { .. } => "task.copilot_request",
            Command::CancelCopilotRequest { .. } => "task.copilot_cancel",
            Command::Heartbeat { .. } => "heartbeat",
            Command::Release { .. } => "release",
            Command::Submit { .. } => "submit",
            Command::ExpireLease { .. } => "lease.expire",
            Command::ExpireTranscript { .. } => "transcript.expire",
            Command::Approve { .. } => "task.approve",
            Command::Reject { .. } => "task.reject",
            Command::RegisterWorker(_) => "worker.register",
            Command::ChangeCapabilities { .. } => "worker.capabilities",
            Command::ChangeLabels { .. } => "worker.labels",
            Command::DisableWorker { .. } => "worker.disable",
            Command::EnableWorker { .. } => "worker.enable",
            Command::RotateToken { .. } => "worker.rotate_token",
            Command::CreateTaskType { .. } => "policy.create",
            Command::SetRung { .. } => "policy.set_rung",
            Command::SetMaxConcurrent { .. } => "policy.max_concurrent",
            Command::ChangePool { .. } => "pool.change",
            Command::StartSlot { .. } => "pool.slot_start",
            Command::StopSlot { .. } => "pool.slot_stop",
            Command::RecordScale { .. } => "pool.scale",
            Command::ReportCapacity { .. } => "pool.capacity",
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
            | Command::RequestCopilot { id }
            | Command::CancelCopilotRequest { id, .. }
            | Command::ExpireTranscript { id, .. } => Some(*id),
            Command::Claim {
                target: ClaimTarget::Task { id } | ClaimTarget::Copilot { id },
            } => Some(*id),
            Command::Create(_)
            | Command::Claim {
                target: ClaimTarget::Next { .. } | ClaimTarget::Any { .. },
            }
            | Command::Heartbeat { .. }
            | Command::Release { .. }
            | Command::Submit { .. }
            | Command::ExpireLease { .. } => None,
            Command::RegisterWorker(_)
            | Command::ChangeCapabilities { .. }
            | Command::ChangeLabels { .. }
            | Command::DisableWorker { .. }
            | Command::EnableWorker { .. }
            | Command::RotateToken { .. } => None,
            Command::CreateTaskType { .. }
            | Command::SetRung { .. }
            | Command::SetMaxConcurrent { .. }
            | Command::ChangePool { .. }
            | Command::StartSlot { .. }
            | Command::StopSlot { .. }
            | Command::RecordScale { .. }
            | Command::ReportCapacity { .. } => None,
        }
    }

    /// The worker a registry command acts on; `None` for task commands.
    pub fn worker_id(&self) -> Option<&WorkerId> {
        match self {
            Command::RegisterWorker(new) => Some(&new.id),
            Command::ChangeCapabilities { worker, .. }
            | Command::ChangeLabels { worker, .. }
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

    /// The task type a policy command acts on; `None` for the rest.
    pub fn policy_type(&self) -> Option<&str> {
        match self {
            Command::CreateTaskType { new, .. } => Some(&new.name),
            Command::SetRung { task_type, .. } | Command::SetMaxConcurrent { task_type, .. } => {
                Some(task_type)
            }
            _ => None,
        }
    }

    /// A policy command, on a task type's policy stream (week 6, design
    /// decision 16).
    pub fn is_policy(&self) -> bool {
        self.policy_type().is_some()
    }

    /// The pool a pool command acts on; `None` for the rest.
    pub fn pool_name(&self) -> Option<&str> {
        match self {
            Command::ChangePool { pool, .. }
            | Command::StartSlot { pool, .. }
            | Command::StopSlot { pool, .. }
            | Command::RecordScale { pool, .. }
            | Command::ReportCapacity { pool, .. } => Some(pool),
            _ => None,
        }
    }

    /// A scaler's command (week 7, design decision 19): start or stop a
    /// pool's slot, record a scale step, or report the provider's room. The only commands a scaler's
    /// token may issue, and only the admin token issues them besides.
    pub fn is_scaler(&self) -> bool {
        matches!(
            self,
            Command::StartSlot { .. }
                | Command::StopSlot { .. }
                | Command::RecordScale { .. }
                | Command::ReportCapacity { .. }
        )
    }

    /// A pool command, on a pool's stream (week 7, design decision 19).
    pub fn is_pool(&self) -> bool {
        self.pool_name().is_some()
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
