use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use ulid::Ulid;

use crate::actor::Actor;
use crate::command::Command;
use crate::ids::{LeaseId, TaskId, WorkerId};
use crate::task::{Autonomy, NewTask, TaskPatch, TaskState};

/// Payload schema version written into every new event.
pub const EVENT_SCHEMA_VERSION: u16 = 1;

/// One entry in the event log, the only source of truth.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Global order, assigned by the store on append.
    pub seq: i64,
    pub id: Ulid,
    /// `None` only for a rejected create.
    pub task_id: Option<TaskId>,
    /// The task's version after this event; `None` for `command_rejected`.
    pub version: Option<u64>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub actor: Actor,
    /// Payload schema version, starts at 1.
    pub schema: u16,
    pub kind: EventKind,
}

/// What happened. `apply` matches every variant, so adding one without
/// handling it fails to compile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    TaskCreated {
        task: NewTask,
        /// `queued`, or `blocked` when the create found unmet deps.
        state: TaskState,
    },
    TaskUpdated {
        patch: TaskPatch,
    },
    TaskCancelled {
        reason: Option<String>,
    },
    CommentAdded {
        body: String,
    },
    TaskClaimed {
        worker: WorkerId,
        lease: LeaseId,
        #[serde(with = "time::serde::rfc3339")]
        expires_at: OffsetDateTime,
    },
    /// The first heartbeat on a lease. Later heartbeats write no event.
    TaskStarted {
        lease: LeaseId,
    },
    LeaseReleased {
        lease: LeaseId,
    },
    LeaseExpired {
        lease: LeaseId,
        #[serde(with = "time::serde::rfc3339::option")]
        last_heartbeat: Option<OffsetDateTime>,
    },
    ResultSubmitted {
        lease: LeaseId,
        result: Value,
        /// The type's autonomy at submit time, so replay does not depend on
        /// the policy files of the day.
        autonomy: Autonomy,
    },
    CommandRejected {
        command: Command,
        rule: String,
        reason: String,
    },
}

impl EventKind {
    pub fn name(&self) -> &'static str {
        match self {
            EventKind::TaskCreated { .. } => "task_created",
            EventKind::TaskUpdated { .. } => "task_updated",
            EventKind::TaskCancelled { .. } => "task_cancelled",
            EventKind::CommentAdded { .. } => "comment_added",
            EventKind::TaskClaimed { .. } => "task_claimed",
            EventKind::TaskStarted { .. } => "task_started",
            EventKind::LeaseReleased { .. } => "lease_released",
            EventKind::LeaseExpired { .. } => "lease_expired",
            EventKind::ResultSubmitted { .. } => "result_submitted",
            EventKind::CommandRejected { .. } => "command_rejected",
        }
    }

    /// Every event but `command_rejected` bumps the task's version by one,
    /// `comment_added` included, so the version always equals the number of
    /// task events in the log.
    pub fn bumps_version(&self) -> bool {
        !matches!(self, EventKind::CommandRejected { .. })
    }
}
