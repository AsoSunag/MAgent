//! The pure task state machine.
//!
//! `decide` checks a command against the current task and returns the events
//! it would write; `apply` folds one event into a task. The command handler
//! (Day 3) runs policy before `decide` and appends what it returns; replay
//! (Day 2) runs `apply` over the whole log.

use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

use crate::actor::{Actor, ActorKind};
use crate::command::{ClaimTarget, Command};
use crate::event::{Event, EventKind};
use crate::ids::{LeaseId, TaskId, WorkerId};
use crate::task::{Autonomy, NewTask, Task, TaskPatch, TaskState};

/// The live lease on a task, read from the leases table by the handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveLease {
    pub lease: LeaseId,
    pub worker: WorkerId,
    pub expires_at: OffsetDateTime,
    pub last_heartbeat: Option<OffsetDateTime>,
}

/// Everything `decide` needs besides the command and the task. The handler
/// fills it from the clock, the policy and the leases table, so `decide`
/// itself stays pure.
#[derive(Debug, Clone)]
pub struct Ctx {
    pub actor: Actor,
    pub now: OffsetDateTime,
    /// For a create: whether every dep is already done.
    pub deps_met: bool,
    /// From the task type's policy.
    pub lease_seconds: i64,
    /// From the task type's policy.
    pub autonomy: Autonomy,
    /// The id a successful claim will use.
    pub new_lease: LeaseId,
    /// The task's live lease, if it has one.
    pub lease: Option<LiveLease>,
}

impl Ctx {
    pub fn new(actor: Actor, now: OffsetDateTime) -> Self {
        Self {
            actor,
            now,
            deps_met: true,
            lease_seconds: 300,
            autonomy: Autonomy::L2,
            new_lease: LeaseId::new(),
            lease: None,
        }
    }
}

/// Why `decide` refused a command. `rule()` is what `command_rejected`
/// records.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum Rejection {
    #[error("task not found")]
    TaskNotFound,
    #[error("task already exists")]
    AlreadyExists,
    #[error("expected version {expected}, task is at {actual}")]
    VersionConflict { expected: u64, actual: u64 },
    #[error("{command} is not allowed while the task is {state}")]
    InvalidState { command: String, state: TaskState },
    #[error("invalid input: {reason}")]
    InvalidInput { reason: String },
    #[error("{actor:?} actors cannot {command}")]
    ActorNotAllowed { command: String, actor: ActorKind },
    #[error("lease {lease} is not the task's live lease")]
    LeaseMismatch { lease: LeaseId },
    #[error("lease belongs to another worker")]
    NotLeaseHolder,
    #[error("lease {lease} has expired")]
    LeaseExpired { lease: LeaseId },
    #[error("lease {lease} has not expired yet")]
    LeaseNotExpired { lease: LeaseId },
}

impl Rejection {
    pub fn rule(&self) -> &'static str {
        match self {
            Rejection::TaskNotFound => "task_not_found",
            Rejection::AlreadyExists => "already_exists",
            Rejection::VersionConflict { .. } => "version_conflict",
            Rejection::InvalidState { .. } => "invalid_state",
            Rejection::InvalidInput { .. } => "invalid_input",
            Rejection::ActorNotAllowed { .. } => "actor_not_allowed",
            Rejection::LeaseMismatch { .. } => "lease_mismatch",
            Rejection::NotLeaseHolder => "not_lease_holder",
            Rejection::LeaseExpired { .. } => "lease_expired",
            Rejection::LeaseNotExpired { .. } => "lease_not_expired",
        }
    }

    /// The `command_rejected` event that records this refusal.
    pub fn to_event(&self, command: &Command) -> EventKind {
        EventKind::CommandRejected {
            command: command.clone(),
            rule: self.rule().to_owned(),
            reason: self.to_string(),
        }
    }
}

/// Decide what a command does to a task. Pure: no clock, no I/O, no ids
/// beyond those in `ctx`.
pub fn decide(cmd: &Command, task: Option<&Task>, ctx: &Ctx) -> Result<Vec<EventKind>, Rejection> {
    if let Command::Create(new) = cmd {
        if task.is_some() {
            return Err(Rejection::AlreadyExists);
        }
        validate_new_task(new)?;
        let state = if ctx.deps_met {
            TaskState::Queued
        } else {
            TaskState::Blocked
        };
        return Ok(vec![EventKind::TaskCreated {
            task: new.clone(),
            state,
        }]);
    }

    let task = task.ok_or(Rejection::TaskNotFound)?;
    if let Some(id) = cmd.task_id()
        && id != task.id
    {
        return Err(Rejection::TaskNotFound);
    }

    match cmd {
        Command::Create(_) => unreachable!("handled above"),
        Command::Update {
            expected_version,
            patch,
            ..
        } => {
            require_state(cmd, task, &[TaskState::Blocked, TaskState::Queued])?;
            if *expected_version != task.version {
                return Err(Rejection::VersionConflict {
                    expected: *expected_version,
                    actual: task.version,
                });
            }
            validate_patch(patch)?;
            Ok(vec![EventKind::TaskUpdated {
                patch: patch.clone(),
            }])
        }
        Command::Cancel { reason, .. } => {
            require_state(cmd, task, &[TaskState::Blocked, TaskState::Queued])?;
            Ok(vec![EventKind::TaskCancelled {
                reason: reason.clone(),
            }])
        }
        Command::Comment { body, .. } => {
            if body.trim().is_empty() {
                return Err(invalid("comment body is empty"));
            }
            Ok(vec![EventKind::CommentAdded { body: body.clone() }])
        }
        Command::Claim { target } => {
            if let ClaimTarget::Next { task_type } = target
                && *task_type != task.task_type
            {
                return Err(invalid("task is not of the requested type"));
            }
            let worker = ctx
                .actor
                .worker()
                .cloned()
                .ok_or_else(|| not_allowed(cmd, ctx))?;
            require_state(cmd, task, &[TaskState::Queued])?;
            if ctx.lease_seconds <= 0 {
                return Err(invalid("lease_seconds must be positive"));
            }
            Ok(vec![EventKind::TaskClaimed {
                worker,
                lease: ctx.new_lease,
                expires_at: ctx.now + Duration::seconds(ctx.lease_seconds),
            }])
        }
        Command::Heartbeat { lease } => {
            require_state(cmd, task, &[TaskState::Claimed, TaskState::InProgress])?;
            check_holder(cmd, *lease, task, ctx)?;
            match task.state {
                TaskState::Claimed => Ok(vec![EventKind::TaskStarted { lease: *lease }]),
                // Later heartbeats only move the lease's expiry; no event.
                _ => Ok(vec![]),
            }
        }
        Command::Release { lease } => {
            require_state(cmd, task, &[TaskState::Claimed, TaskState::InProgress])?;
            check_holder(cmd, *lease, task, ctx)?;
            Ok(vec![EventKind::LeaseReleased { lease: *lease }])
        }
        Command::Submit { lease, result } => {
            require_state(cmd, task, &[TaskState::Claimed, TaskState::InProgress])?;
            check_holder(cmd, *lease, task, ctx)?;
            Ok(vec![EventKind::ResultSubmitted {
                lease: *lease,
                result: result.clone(),
                autonomy: ctx.autonomy,
            }])
        }
        Command::ExpireLease { lease } => {
            if ctx.actor != Actor::System {
                return Err(not_allowed(cmd, ctx));
            }
            require_state(cmd, task, &[TaskState::Claimed, TaskState::InProgress])?;
            let live = live_lease(*lease, ctx)?;
            if ctx.now <= live.expires_at {
                return Err(Rejection::LeaseNotExpired { lease: *lease });
            }
            Ok(vec![EventKind::LeaseExpired {
                lease: *lease,
                last_heartbeat: live.last_heartbeat,
            }])
        }
    }
}

/// Why `apply` could not fold an event. Only a corrupt or misordered log
/// produces one: events from `decide` always apply.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApplyError {
    #[error("{event} event for a task that does not exist")]
    NoTask { event: &'static str },
    #[error("task_created for a task that already exists")]
    AlreadyExists,
    #[error("{event} event has no task id")]
    MissingTaskId { event: &'static str },
    #[error("event is for task {event_task:?}, applied to task {task}")]
    WrongTask {
        task: TaskId,
        event_task: Option<TaskId>,
    },
    #[error("event version {found:?}, expected {expected}")]
    VersionGap { expected: u64, found: Option<u64> },
}

/// Fold one event into a task. Used live after each append and by replay,
/// so the projection is always exactly the fold of the log.
pub fn apply(task: Option<Task>, event: &Event) -> Result<Task, ApplyError> {
    let name = event.kind.name();
    let mut task = match (&event.kind, task) {
        (EventKind::TaskCreated { task: new, state }, None) => {
            let id = event
                .task_id
                .ok_or(ApplyError::MissingTaskId { event: name })?;
            if event.version != Some(1) {
                return Err(ApplyError::VersionGap {
                    expected: 1,
                    found: event.version,
                });
            }
            return Ok(created(id, new, *state, event.actor.clone()));
        }
        (EventKind::TaskCreated { .. }, Some(_)) => return Err(ApplyError::AlreadyExists),
        // A refusal is recorded but changes nothing, not even the version.
        (EventKind::CommandRejected { .. }, Some(task)) => return Ok(task),
        (_, None) => return Err(ApplyError::NoTask { event: name }),
        (_, Some(task)) => task,
    };

    if event.task_id != Some(task.id) {
        return Err(ApplyError::WrongTask {
            task: task.id,
            event_task: event.task_id,
        });
    }
    let expected = task.version + 1;
    if event.version != Some(expected) {
        return Err(ApplyError::VersionGap {
            expected,
            found: event.version,
        });
    }

    match &event.kind {
        EventKind::TaskUpdated { patch } => apply_patch(&mut task, patch),
        EventKind::TaskCancelled { .. } => task.state = TaskState::Cancelled,
        EventKind::CommentAdded { .. } => {}
        EventKind::TaskClaimed { worker, .. } => {
            task.state = TaskState::Claimed;
            task.holder = Some(worker.clone());
        }
        EventKind::TaskStarted { .. } => task.state = TaskState::InProgress,
        EventKind::LeaseReleased { .. } | EventKind::LeaseExpired { .. } => {
            task.state = TaskState::Queued;
            task.holder = None;
        }
        EventKind::ResultSubmitted { autonomy, .. } => {
            task.state = if autonomy.requires_approval() {
                TaskState::AwaitingApproval
            } else {
                TaskState::Done
            };
            task.holder = None;
        }
        // Both handled before the version check.
        EventKind::TaskCreated { .. } | EventKind::CommandRejected { .. } => {
            unreachable!("handled above")
        }
    }
    task.version = expected;
    Ok(task)
}

fn created(id: TaskId, new: &NewTask, state: TaskState, created_by: Actor) -> Task {
    Task {
        id,
        task_type: new.task_type.clone(),
        title: new.title.clone(),
        inputs: new.inputs.clone(),
        deps: new.deps.clone(),
        parent: new.parent,
        state,
        priority: new.priority,
        source: new.source.clone(),
        idempotency_key: new.idempotency_key.clone(),
        created_by,
        holder: None,
        version: 1,
    }
}

fn apply_patch(task: &mut Task, patch: &TaskPatch) {
    if let Some(title) = &patch.title {
        task.title = title.clone();
    }
    if let Some(inputs) = &patch.inputs {
        task.inputs = inputs.clone();
    }
    if let Some(priority) = patch.priority {
        task.priority = priority;
    }
}

fn validate_new_task(new: &NewTask) -> Result<(), Rejection> {
    if new.task_type.trim().is_empty() {
        return Err(invalid("task_type is empty"));
    }
    if new.title.trim().is_empty() {
        return Err(invalid("title is empty"));
    }
    if new.source.system.trim().is_empty() {
        return Err(invalid("source.system is empty"));
    }
    if new
        .idempotency_key
        .as_deref()
        .is_some_and(|k| k.trim().is_empty())
    {
        return Err(invalid("idempotency_key is empty"));
    }
    Ok(())
}

fn validate_patch(patch: &TaskPatch) -> Result<(), Rejection> {
    if patch.is_empty() {
        return Err(invalid("patch changes nothing"));
    }
    if patch.title.as_deref().is_some_and(|t| t.trim().is_empty()) {
        return Err(invalid("title is empty"));
    }
    Ok(())
}

fn require_state(cmd: &Command, task: &Task, allowed: &[TaskState]) -> Result<(), Rejection> {
    if allowed.contains(&task.state) {
        Ok(())
    } else {
        Err(Rejection::InvalidState {
            command: cmd.name().to_owned(),
            state: task.state,
        })
    }
}

fn live_lease(lease: LeaseId, ctx: &Ctx) -> Result<&LiveLease, Rejection> {
    ctx.lease
        .as_ref()
        .filter(|live| live.lease == lease)
        .ok_or(Rejection::LeaseMismatch { lease })
}

/// The lease is the task's live one, the caller is the agent holding it, and
/// it has not run out.
fn check_holder(cmd: &Command, lease: LeaseId, task: &Task, ctx: &Ctx) -> Result<(), Rejection> {
    let worker = ctx.actor.worker().ok_or_else(|| not_allowed(cmd, ctx))?;
    let live = live_lease(lease, ctx)?;
    if *worker != live.worker || task.holder.as_ref() != Some(worker) {
        return Err(Rejection::NotLeaseHolder);
    }
    if ctx.now > live.expires_at {
        return Err(Rejection::LeaseExpired { lease });
    }
    Ok(())
}

fn invalid(reason: &str) -> Rejection {
    Rejection::InvalidInput {
        reason: reason.to_owned(),
    }
}

fn not_allowed(cmd: &Command, ctx: &Ctx) -> Rejection {
    Rejection::ActorNotAllowed {
        command: cmd.name().to_owned(),
        actor: ctx.actor.kind(),
    }
}
