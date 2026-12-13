use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use ulid::Ulid;

use crate::actor::Actor;
use crate::command::Command;
use crate::ids::{LeaseId, TaskId, TokenId, TranscriptId, WorkerId};
use crate::metrics::Counts;
use crate::task::{Autonomy, NewTask, TaskPatch, TaskState};
use crate::worker::{Labels, NewWorker};

/// Payload schema version written into every new event.
pub const EVENT_SCHEMA_VERSION: u16 = 1;

/// One entry in the event log, the only source of truth.
///
/// The log holds four kinds of stream: one per task, one per worker, since
/// week 6 one per task type's policy, and since week 7 one per pool. A task
/// event names its task in `task_id`, a worker event its worker in
/// `worker_id`, a policy event its task type in `policy`, a pool event its
/// pool in `pool`; never more than one. `version` counts events
/// within that one stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Global order, assigned by the store on append.
    pub seq: i64,
    pub id: Ulid,
    /// The task stream; `None` for a worker event and for a rejected create.
    pub task_id: Option<TaskId>,
    /// The worker stream; `None` for every task event. Absent from week 1
    /// events, which read back as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<WorkerId>,
    /// The policy stream: the task type whose policy the event changes;
    /// `None` for every other event. Absent from events before week 6.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
    /// The pool stream: the pool the event changes (week 7, design decision
    /// 19); `None` for every other event. Absent from events before week 7.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// The stream's version after this event; `None` for `command_rejected`.
    pub version: Option<u64>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub actor: Actor,
    /// Payload schema version, starts at 1.
    pub schema: u16,
    pub kind: EventKind,
}

/// Which kind of stream an event belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stream {
    Task,
    Worker,
    /// One task type's policy (week 6, design decision 16).
    Policy,
    /// One pool of workers the scaler may start (week 7, design decision
    /// 19).
    Pool,
}

impl Stream {
    /// The name the store writes in its `stream` column.
    pub fn as_str(self) -> &'static str {
        match self {
            Stream::Task => "task",
            Stream::Worker => "worker",
            Stream::Policy => "policy",
            Stream::Pool => "pool",
        }
    }
}

/// What happened. `apply`, `apply_worker`, `apply_policy` and `apply_pool` match every
/// variant, so adding one without handling it fails to compile.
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
        /// The lease the cancel ended, when the task was claimed or in
        /// progress (change C). Its holder's next heartbeat, release or
        /// submit is answered 410 Gone. Absent from week 1 events.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lease: Option<LeaseId>,
    },
    CommentAdded {
        body: String,
    },
    /// Every dep of a blocked task is done: it joins the queue. Written by
    /// the board (actor System) in the transaction that finished its last
    /// dep, or that created it if its deps were done by then (week 3, T1.1).
    TaskUnblocked,
    TaskClaimed {
        worker: WorkerId,
        lease: LeaseId,
        #[serde(with = "time::serde::rfc3339")]
        expires_at: OffsetDateTime,
        /// The claiming worker's version, for per-version reports (D11).
        /// Absent from week 1 events.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_version: Option<String>,
        /// Copilot mode (week 7, day 7): the person whose request the
        /// worker took. The claim is that person's, with the worker
        /// attached: the worker heartbeats and chats, and only the person
        /// submits. Absent from every other claim.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        copilot: Option<String>,
    },
    /// A person asked for any matching worker to work the task as their
    /// copilot (week 7, day 7). The task stays queued, held for the
    /// request: only a worker claiming it in copilot mode may take it. The
    /// event's actor is the person.
    CopilotRequested,
    /// The request was withdrawn before a worker took it, by the person or
    /// an admin: the task is anyone's to claim again.
    CopilotRequestCancelled {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The first heartbeat on a lease. Later heartbeats write no event.
    TaskStarted {
        lease: LeaseId,
    },
    LeaseReleased {
        lease: LeaseId,
        /// Why the board, not the holder, released it, such as
        /// `worker_disabled`. Absent when the holder released it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    LeaseExpired {
        lease: LeaseId,
        #[serde(with = "time::serde::rfc3339::option")]
        last_heartbeat: Option<OffsetDateTime>,
    },
    /// A session transcript the holder confirmed on submit (D8), written
    /// just before `result_submitted`. The redacted file is in the board's
    /// data dir; the event names it and records what was uploaded.
    TranscriptAttached {
        transcript: TranscriptId,
        lease: LeaseId,
        /// The Claude Code session id, or the name given to a manual upload.
        session: String,
        bytes: u64,
        /// SHA-256 of the stored (redacted) file, hex.
        sha256: String,
        /// How many secrets the CLI redacted before the upload.
        redactions: u64,
    },
    ResultSubmitted {
        lease: LeaseId,
        result: Value,
        /// The type's autonomy at submit time, so replay does not depend on
        /// the policy files of the day.
        autonomy: Autonomy,
        /// The submitting worker's version, for per-version reports (D11).
        /// Absent from week 1 events.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_version: Option<String>,
        /// An L3 result the board held back for a person to review: the
        /// deterministic sample of `review.sample_every` (week 3, T2.3). It
        /// waits in `awaiting_approval` like an L2 result. Absent (false)
        /// from earlier events and from every other result.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        review: bool,
    },
    /// An L3 or L4 result took effect without review, in the submit's own
    /// transaction (week 3, T2.3). D11 counts it as applied without review.
    ResultApplied {
        /// The version of the worker whose result this was (D11).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_version: Option<String>,
    },
    /// A human accepted the result: the task is done.
    ResultApproved {
        /// The version of the worker whose result this was (D11).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_version: Option<String>,
    },
    /// A human sent the result back with feedback: the task is queued again.
    ResultRejected {
        feedback: String,
        /// The version of the worker whose result this was (D11).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_version: Option<String>,
    },
    /// An attached session transcript passed its type's
    /// `transcripts.retain_days`: the sweeper deleted the file, and this
    /// records the removal in the task's history (week 3, T2.4).
    TranscriptExpired {
        transcript: TranscriptId,
        /// When it was attached; the retention counts from here.
        #[serde(with = "time::serde::rfc3339")]
        attached_at: OffsetDateTime,
        retain_days: u32,
    },
    WorkerRegistered {
        worker: NewWorker,
    },
    /// The whole new list, not a difference.
    WorkerCapabilitiesChanged {
        capabilities: Vec<String>,
    },
    /// The whole new set of labels, not a difference, and why (week 7,
    /// design decision 18). The event's actor is who.
    WorkerLabelsChanged {
        labels: Labels,
        reason: String,
    },
    WorkerDisabled {
        reason: Option<String>,
    },
    WorkerEnabled,
    /// The worker reported a version other than the registry's.
    WorkerVersionChanged {
        from: String,
        to: String,
    },
    /// A new bearer token was issued for the worker, its first included;
    /// every earlier token of the worker stops working in the same
    /// transaction. Names the token by id: the secret is never logged.
    WorkerTokenRotated {
        token: TokenId,
    },
    /// A task type's policy joined the board (week 6, design decision 16):
    /// the whole policy, in the shape of a policy file, with every default
    /// filled in. A board seeds one per file in `policies/` that its log
    /// does not know yet; from then on the log, not the file, is the policy.
    PolicyCreated {
        policy: Value,
        /// The file a seed came from, such as `policies/chore.yaml`. Absent
        /// for a type a person created on the board.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        /// Why a person created the type; absent for a seed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// Where a person created it: `cli`, `ui` or `mcp`; absent for a
        /// seed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<String>,
    },
    /// A person moved the type to another rung of the ladder (design
    /// decision 16). Records why, through which channel (`cli`, `ui` or
    /// `mcp`), and the type's counts at that moment: the evidence the
    /// person had in front of them.
    AutonomyChanged {
        from: Autonomy,
        to: Autonomy,
        reason: String,
        channel: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence: Option<Counts>,
    },
    /// A person set or cleared the type's `claim.max_concurrent` (week 7,
    /// day 6): how many of its tasks may be claimed at once. `None` is no
    /// limit. Records why and through which channel.
    MaxConcurrentChanged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<u32>,
        reason: String,
        channel: String,
    },
    /// A pool joined the board (week 7, design decision 19): the whole
    /// pool, in the shape of a pool file with every default filled in. A
    /// board seeds one per file in `pools/` that its log does not know yet;
    /// from then on the log, not the file, is the pool.
    PoolCreated {
        pool: Value,
        /// The file a seed came from, such as `pools/drafters.yaml`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    /// An admin person changed a pool: the whole pool after the change, in
    /// the shape of a pool file, why, and through which channel (`cli`,
    /// `ui` or `mcp`). The event's actor is who.
    PoolChanged {
        pool: Value,
        reason: String,
        channel: String,
    },
    /// The scaler changed how many instances of a pool run (week 7, design
    /// decision 19): from how many, to how many, and the demand it saw. The
    /// event's actor is the scaler. It changes no pool, so like
    /// `command_rejected` it takes no version: a person's change based on a
    /// read of the pool is not made stale by a scale step.
    PoolScaled {
        from: u32,
        to: u32,
        /// The queued tasks the pool was the first choice for.
        queued: u64,
        /// The size that work wanted, held between the pool's `min` and
        /// `max`.
        wanted: u32,
    },
    /// A limit started holding a pool below what its queue asks for (week
    /// 7, day 6), or another limit took over: `limit` is the one that binds
    /// now (`max`, `max_concurrent`, `provider`, `budget` or `board`),
    /// `asked` what the queue asks for, `size` what every limit allows.
    /// Written once when it starts, not on every look, and like
    /// `pool_scaled` it takes no version.
    PoolCapped {
        limit: String,
        asked: u32,
        size: u32,
    },
    /// No limit holds the pool below what its queue asks for any more:
    /// `limit` is the one that did.
    PoolUncapped {
        limit: String,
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
            EventKind::TaskUnblocked => "task_unblocked",
            EventKind::TaskClaimed { .. } => "task_claimed",
            EventKind::CopilotRequested => "copilot_requested",
            EventKind::CopilotRequestCancelled { .. } => "copilot_request_cancelled",
            EventKind::TaskStarted { .. } => "task_started",
            EventKind::LeaseReleased { .. } => "lease_released",
            EventKind::LeaseExpired { .. } => "lease_expired",
            EventKind::TranscriptAttached { .. } => "transcript_attached",
            EventKind::ResultSubmitted { .. } => "result_submitted",
            EventKind::ResultApplied { .. } => "result_applied",
            EventKind::TranscriptExpired { .. } => "transcript_expired",
            EventKind::ResultApproved { .. } => "result_approved",
            EventKind::ResultRejected { .. } => "result_rejected",
            EventKind::WorkerRegistered { .. } => "worker_registered",
            EventKind::WorkerCapabilitiesChanged { .. } => "worker_capabilities_changed",
            EventKind::WorkerLabelsChanged { .. } => "worker_labels_changed",
            EventKind::WorkerDisabled { .. } => "worker_disabled",
            EventKind::WorkerEnabled => "worker_enabled",
            EventKind::WorkerVersionChanged { .. } => "worker_version_changed",
            EventKind::WorkerTokenRotated { .. } => "worker_token_rotated",
            EventKind::PolicyCreated { .. } => "policy_created",
            EventKind::AutonomyChanged { .. } => "autonomy_changed",
            EventKind::MaxConcurrentChanged { .. } => "max_concurrent_changed",
            EventKind::PoolCreated { .. } => "pool_created",
            EventKind::PoolChanged { .. } => "pool_changed",
            EventKind::PoolScaled { .. } => "pool_scaled",
            EventKind::PoolCapped { .. } => "pool_capped",
            EventKind::PoolUncapped { .. } => "pool_uncapped",
            EventKind::CommandRejected { .. } => "command_rejected",
        }
    }

    /// The stream the event belongs to; `None` for `command_rejected`,
    /// which may be written to either (or to none, for a refused create).
    pub fn stream(&self) -> Option<Stream> {
        match self {
            EventKind::TaskCreated { .. }
            | EventKind::TaskUpdated { .. }
            | EventKind::TaskCancelled { .. }
            | EventKind::CommentAdded { .. }
            | EventKind::TaskUnblocked
            | EventKind::TaskClaimed { .. }
            | EventKind::CopilotRequested
            | EventKind::CopilotRequestCancelled { .. }
            | EventKind::TaskStarted { .. }
            | EventKind::LeaseReleased { .. }
            | EventKind::LeaseExpired { .. }
            | EventKind::TranscriptAttached { .. }
            | EventKind::ResultSubmitted { .. }
            | EventKind::ResultApplied { .. }
            | EventKind::TranscriptExpired { .. }
            | EventKind::ResultApproved { .. }
            | EventKind::ResultRejected { .. } => Some(Stream::Task),
            EventKind::WorkerRegistered { .. }
            | EventKind::WorkerCapabilitiesChanged { .. }
            | EventKind::WorkerLabelsChanged { .. }
            | EventKind::WorkerDisabled { .. }
            | EventKind::WorkerEnabled
            | EventKind::WorkerVersionChanged { .. }
            | EventKind::WorkerTokenRotated { .. } => Some(Stream::Worker),
            EventKind::PolicyCreated { .. }
            | EventKind::AutonomyChanged { .. }
            | EventKind::MaxConcurrentChanged { .. } => Some(Stream::Policy),
            EventKind::PoolCreated { .. }
            | EventKind::PoolChanged { .. }
            | EventKind::PoolScaled { .. }
            | EventKind::PoolCapped { .. }
            | EventKind::PoolUncapped { .. } => Some(Stream::Pool),
            EventKind::CommandRejected { .. } => None,
        }
    }

    /// Every event but `command_rejected` and the scaler's records
    /// (`pool_scaled`, `pool_capped`, `pool_uncapped`) bumps its
    /// stream's version by one, `comment_added` included, so the version
    /// always equals the number of the stream's versioned events in the log.
    pub fn bumps_version(&self) -> bool {
        !matches!(
            self,
            EventKind::CommandRejected { .. }
                | EventKind::PoolScaled { .. }
                | EventKind::PoolCapped { .. }
                | EventKind::PoolUncapped { .. }
        )
    }
}

impl Event {
    /// The stream this event was written to: the worker stream if it names
    /// a worker, the policy stream if it names a policy, the pool stream if
    /// it names a pool, else the task stream (a rejected create names none).
    pub fn stream(&self) -> Stream {
        if self.worker_id.is_some() {
            Stream::Worker
        } else if self.policy.is_some() {
            Stream::Policy
        } else if self.pool.is_some() {
            Stream::Pool
        } else {
            Stream::Task
        }
    }
}
