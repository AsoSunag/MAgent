//! MAgent domain model.
//!
//! Types for tasks, actors, commands and events, and the pure state machine:
//! [`decide`] turns a command into events (or a [`Rejection`]) and [`apply`]
//! folds one event into a task; [`apply_worker`], [`apply_policy`] and
//! [`apply_pool`] do the same for a worker's, a task type's policy and a
//! pool's stream, and [`metrics`] reads the ladder's rates from the log. Nothing
//! here does I/O: storage, policy and
//! HTTP live in other crates and call in.

mod actor;
mod command;
mod event;
mod history;
mod ids;
mod machine;
mod metrics;
mod policy;
mod pool;
mod selector;
mod spawn;
mod task;
mod worker;

pub use actor::{ADMIN_ID, Actor, ActorKind};
pub use command::{ClaimTarget, Command, NewTaskType};
pub use event::{EVENT_SCHEMA_VERSION, Event, EventKind, Stream};
pub use history::{ClaimOutcome, WorkerClaim, WorkerHistory, worker_history};
pub use ids::{LeaseId, TaskId, TokenId, TranscriptId, WorkerId};
pub use machine::{
    ApplyError, Ctx, LiveLease, Rejection, TypePolicy, UploadedTranscript, apply, apply_worker,
    decide, decide_worker,
};
pub use metrics::{Counts, Metrics, MetricsFold, MetricsRow, UNKNOWN_VERSION, metrics};
pub use policy::{PolicyRecord, apply_policy};
pub use pool::{PoolRecord, apply_pool};
pub use selector::{MAX_REQUIREMENTS, Requirement, Selector};
pub use spawn::{
    Child, MAX_STEP_LEN, PIPELINE_SOURCE, Plan, PlanStep, SpawnLimits, child_key, plan_children,
};
pub use task::{Autonomy, Copilot, NewTask, Source, Submission, Task, TaskPatch, TaskState};
pub use worker::{
    Labels, MAX_LABEL_LEN, MAX_LABELS, NewWorker, Worker, WorkerKind, WorkerStatus, check_labels,
    parse_label,
};
