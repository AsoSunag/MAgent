//! MAgent domain model.
//!
//! Types for tasks, actors, commands and events, and the pure state machine:
//! [`decide`] turns a command into events (or a [`Rejection`]) and [`apply`]
//! folds one event into a task. Nothing here does I/O: storage, policy and
//! HTTP live in other crates and call in.

mod actor;
mod command;
mod event;
mod ids;
mod machine;
mod task;
mod worker;

pub use actor::{Actor, ActorKind};
pub use command::{ClaimTarget, Command};
pub use event::{EVENT_SCHEMA_VERSION, Event, EventKind};
pub use ids::{LeaseId, TaskId, WorkerId};
pub use machine::{ApplyError, Ctx, LiveLease, Rejection, TypePolicy, apply, decide};
pub use task::{Autonomy, NewTask, Source, Task, TaskPatch, TaskState};
pub use worker::{Worker, WorkerStatus};
