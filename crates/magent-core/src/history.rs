//! Week 6, day 3: a worker's tasks, from the event log.
//!
//! `GET /workers/{id}/tasks` answers with the claims a worker holds now
//! and the ones it held before, each with how it ended. Nothing here is
//! stored: [`worker_history`] folds the events of the tasks the worker ever
//! claimed, so the answer is as true as the log and needs no new table.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::event::{Event, EventKind};
use crate::ids::{LeaseId, TaskId, WorkerId};

/// How one claim stands, or how it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimOutcome {
    /// Held, not started yet: no heartbeat so far.
    Claimed,
    /// Held and started.
    InProgress,
    /// The result was submitted and waits for a person.
    AwaitingApproval,
    /// A person approved the result.
    Approved,
    /// A person sent the result back, with feedback.
    Rejected,
    /// The result applied without a person (L1 and up).
    Applied,
    /// The worker handed the task back, or a disable released it.
    Released,
    /// The lease ran out without a heartbeat.
    Expired,
    /// The task was cancelled while the claim held it or its result
    /// waited.
    Cancelled,
}

impl ClaimOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            ClaimOutcome::Claimed => "claimed",
            ClaimOutcome::InProgress => "in_progress",
            ClaimOutcome::AwaitingApproval => "awaiting_approval",
            ClaimOutcome::Approved => "approved",
            ClaimOutcome::Rejected => "rejected",
            ClaimOutcome::Applied => "applied",
            ClaimOutcome::Released => "released",
            ClaimOutcome::Expired => "expired",
            ClaimOutcome::Cancelled => "cancelled",
        }
    }

    /// Whether the claim still holds its task.
    pub fn is_live(self) -> bool {
        matches!(self, ClaimOutcome::Claimed | ClaimOutcome::InProgress)
    }
}

/// One claim a worker made, and what came of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerClaim {
    pub task: TaskId,
    pub task_type: String,
    /// The task's title as it is now.
    pub title: String,
    pub lease: LeaseId,
    /// The version the worker ran when it claimed, if it said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_version: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub claimed_at: OffsetDateTime,
    /// When the claim stopped holding the task: its submit, release,
    /// expiry or cancel. Absent while it holds it.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub ended_at: Option<OffsetDateTime>,
    /// When a person approved or rejected the result, or it applied.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub decided_at: Option<OffsetDateTime>,
    pub outcome: ClaimOutcome,
    /// A rejection's feedback, a release's or a cancel's reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl WorkerClaim {
    /// The claim stops holding its task.
    fn end(&mut self, outcome: ClaimOutcome, at: OffsetDateTime, reason: Option<String>) {
        self.outcome = outcome;
        self.ended_at = Some(at);
        self.reason = reason;
    }

    /// Its submitted result is decided.
    fn decide(&mut self, outcome: ClaimOutcome, at: OffsetDateTime, reason: Option<String>) {
        self.outcome = outcome;
        self.decided_at = Some(at);
        self.reason = reason;
    }
}

/// A worker's claims: the ones it holds, oldest first, and the ones that
/// ended, newest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerHistory {
    pub worker: WorkerId,
    pub current: Vec<WorkerClaim>,
    pub past: Vec<WorkerClaim>,
}

/// Fold the events of the tasks a worker claimed into its history. Events
/// of other tasks, and claims by other workers, are skipped, so the whole
/// task log may be passed too. `events` must be in append order.
pub fn worker_history(worker: &WorkerId, events: &[Event]) -> WorkerHistory {
    struct TaskInfo {
        task_type: String,
        title: String,
    }
    let mut tasks: HashMap<TaskId, TaskInfo> = HashMap::new();
    let mut claims: Vec<WorkerClaim> = Vec::new();
    // The worker's claim each task is on now: holding it, or waiting on
    // a decision about its result.
    let mut open: HashMap<TaskId, usize> = HashMap::new();

    for event in events {
        let Some(task) = event.task_id else { continue };
        let at = event.at;
        match &event.kind {
            EventKind::TaskCreated { task: new, .. } => {
                tasks.insert(
                    task,
                    TaskInfo {
                        task_type: new.task_type.clone(),
                        title: new.title.clone(),
                    },
                );
            }
            EventKind::TaskUpdated { patch } => {
                if let (Some(info), Some(title)) = (tasks.get_mut(&task), &patch.title) {
                    info.title.clone_from(title);
                }
            }
            EventKind::TaskClaimed {
                worker: by,
                lease,
                worker_version,
                ..
            } => {
                open.remove(&task);
                if by == worker {
                    let (task_type, title) = tasks
                        .get(&task)
                        .map(|i| (i.task_type.clone(), i.title.clone()))
                        .unwrap_or_default();
                    open.insert(task, claims.len());
                    claims.push(WorkerClaim {
                        task,
                        task_type,
                        title,
                        lease: *lease,
                        worker_version: worker_version.clone(),
                        claimed_at: at,
                        ended_at: None,
                        decided_at: None,
                        outcome: ClaimOutcome::Claimed,
                        reason: None,
                    });
                }
            }
            kind => {
                let Some(&i) = open.get(&task) else { continue };
                let claim = &mut claims[i];
                let ours = |lease: &LeaseId| *lease == claim.lease;
                let held = claim.ended_at.is_none();
                let waiting = claim.outcome == ClaimOutcome::AwaitingApproval;
                match kind {
                    EventKind::TaskStarted { lease } if ours(lease) => {
                        claim.outcome = ClaimOutcome::InProgress;
                    }
                    EventKind::ResultSubmitted { lease, .. } if ours(lease) => {
                        claim.outcome = ClaimOutcome::AwaitingApproval;
                        claim.ended_at = Some(at);
                    }
                    EventKind::LeaseReleased { lease, reason } if ours(lease) => {
                        claim.end(ClaimOutcome::Released, at, reason.clone());
                        open.remove(&task);
                    }
                    EventKind::LeaseExpired { lease, .. } if ours(lease) => {
                        claim.end(ClaimOutcome::Expired, at, None);
                        open.remove(&task);
                    }
                    EventKind::ResultApproved { .. } if waiting => {
                        claim.decide(ClaimOutcome::Approved, at, None);
                        open.remove(&task);
                    }
                    EventKind::ResultApplied { .. } if waiting => {
                        claim.decide(ClaimOutcome::Applied, at, None);
                        open.remove(&task);
                    }
                    EventKind::ResultRejected { feedback, .. } if waiting => {
                        claim.decide(ClaimOutcome::Rejected, at, Some(feedback.clone()));
                        open.remove(&task);
                    }
                    // A cancel ends a held claim, and a result that still
                    // waited is never decided.
                    EventKind::TaskCancelled { reason, .. } if held => {
                        claim.end(ClaimOutcome::Cancelled, at, reason.clone());
                        open.remove(&task);
                    }
                    EventKind::TaskCancelled { reason, .. } if waiting => {
                        claim.decide(ClaimOutcome::Cancelled, at, reason.clone());
                        open.remove(&task);
                    }
                    _ => {}
                }
            }
        }
    }

    let (current, mut past): (Vec<_>, Vec<_>) =
        claims.into_iter().partition(|c| c.outcome.is_live());
    past.sort_by(|a, b| b.claimed_at.cmp(&a.claimed_at).then(b.lease.cmp(&a.lease)));
    WorkerHistory {
        worker: worker.clone(),
        current,
        past,
    }
}
