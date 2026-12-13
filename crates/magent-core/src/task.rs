use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

use crate::actor::Actor;
use crate::ids::{TaskId, WorkerId};
use crate::selector::Selector;

/// Where a task is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// Waiting on deps. `task_unblocked` moves it to `Queued` once every dep
    /// is done; a cancelled dep leaves it here, and cancel still works.
    Blocked,
    Queued,
    Claimed,
    InProgress,
    AwaitingApproval,
    Done,
    Cancelled,
}

impl TaskState {
    pub const ALL: [TaskState; 7] = [
        TaskState::Blocked,
        TaskState::Queued,
        TaskState::Claimed,
        TaskState::InProgress,
        TaskState::AwaitingApproval,
        TaskState::Done,
        TaskState::Cancelled,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Blocked => "blocked",
            TaskState::Queued => "queued",
            TaskState::Claimed => "claimed",
            TaskState::InProgress => "in_progress",
            TaskState::AwaitingApproval => "awaiting_approval",
            TaskState::Done => "done",
            TaskState::Cancelled => "cancelled",
        }
    }

    /// A worker holds a live lease on the task.
    pub fn is_held(self) -> bool {
        matches!(self, TaskState::Claimed | TaskState::InProgress)
    }

    /// Not finished and still cancellable: blocked, queued, claimed or in
    /// progress. Cancelling a pipeline run cancels the open tasks below it.
    pub fn is_open(self) -> bool {
        matches!(
            self,
            TaskState::Blocked | TaskState::Queued | TaskState::Claimed | TaskState::InProgress
        )
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, TaskState::Done | TaskState::Cancelled)
    }
}

impl fmt::Display for TaskState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How much a task type may do without a human: L0 to L2 wait for approval
/// after submit; L4 is applied on submit (`result_applied`), and so is L3,
/// except the review sample, which waits like L2 (week 3, T2.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Autonomy {
    L0,
    L1,
    L2,
    L3,
    L4,
}

impl Autonomy {
    pub fn requires_approval(self) -> bool {
        self <= Autonomy::L2
    }
}

/// Where a task came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// The system that created it, such as `cli`, `github` or `pipeline`.
    pub system: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl Source {
    pub fn system(system: impl Into<String>) -> Self {
        Self {
            system: system.into(),
            external_id: None,
            url: None,
        }
    }
}

/// The projection of one task: the fold of its events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: TaskId,
    /// Names a file in `policies/`.
    pub task_type: String,
    pub title: String,
    /// Checked against the type's `input_schema` by the policy crate.
    pub inputs: Value,
    pub deps: Vec<TaskId>,
    pub parent: Option<TaskId>,
    pub state: TaskState,
    pub priority: i32,
    pub source: Source,
    pub idempotency_key: Option<String>,
    pub created_by: Actor,
    /// Set while claimed or in progress.
    pub holder: Option<WorkerId>,
    /// Number of events that changed this task; the first is version 1.
    pub version: u64,
    /// The result that awaits approval, or that was approved: who submitted
    /// it. Set by `result_submitted`, cleared by `result_rejected`. The
    /// approval gate refuses this actor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission: Option<Submission>,
    /// The latest rejection's feedback, for the next claimer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
    /// What the claiming worker's labels must meet (week 7, design decision
    /// 18): the type's `claim.requires` joined with what the creator added,
    /// as `task_created` recorded them. Empty for a task that requires
    /// nothing, and for every task created before week 7.
    #[serde(default, skip_serializing_if = "Selector::is_empty")]
    pub requires: Selector,
    /// Copilot mode (week 7, day 7): the person who asked for any matching
    /// worker to work this task as their copilot, and, once one claimed
    /// it, that worker. Set by `copilot_requested`; the worker by a copilot
    /// `task_claimed`; cleared when the request is cancelled or the claim
    /// ends. Absent from every task before day 7.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copilot: Option<Copilot>,
}

/// A person's request for a copilot on one task, and the worker that took
/// it (week 7, day 7). While `worker` is `None` the task is queued and held
/// for the request: only a worker claiming it in copilot mode may take it.
/// Once a worker has, the claim is the person's: the worker heartbeats and
/// chats, and only the person submits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Copilot {
    /// The person's id, as their actor names them.
    pub person: String,
    #[serde(with = "time::serde::rfc3339")]
    pub requested_at: OffsetDateTime,
    /// The worker working the task as the person's copilot; `None` while
    /// the request waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<WorkerId>,
}

impl Copilot {
    /// The request waits for a worker.
    pub fn is_waiting(&self) -> bool {
        self.worker.is_none()
    }
}

/// Who submitted a task's result, and from which worker at which version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    pub by: Actor,
    pub worker: WorkerId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_version: Option<String>,
}

/// The body of a create command, and the payload of `task_created`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewTask {
    pub task_type: String,
    pub title: String,
    #[serde(default)]
    pub inputs: Value,
    #[serde(default)]
    pub deps: Vec<TaskId>,
    #[serde(default)]
    pub parent: Option<TaskId>,
    #[serde(default)]
    pub priority: i32,
    pub source: Source,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// Requirements on the claiming worker's labels (week 7, design
    /// decision 18). In a create, what the creator adds to the type's
    /// `claim.requires`: it can only narrow who may claim. In `task_created`,
    /// the task's effective requirements, the policy's first. Absent when
    /// empty, so events before week 7 read the same.
    #[serde(default, skip_serializing_if = "Selector::is_empty")]
    pub requires: Selector,
}

/// The fields an update may change. Absent fields stay as they are.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
}

impl TaskPatch {
    pub fn is_empty(&self) -> bool {
        self.title.is_none() && self.inputs.is_none() && self.priority.is_none()
    }
}
