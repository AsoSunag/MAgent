//! Ladder metrics (week 3, D11): how each task type and each worker version
//! fares at the approval gate, read from the event log alone.
//!
//! [`metrics`] folds the log in order. A result counts under the task's type
//! and under the version of the worker whose result it was, which every
//! event since week 2 records (`result_submitted`, `result_applied`,
//! `result_approved` and `result_rejected` each carry `worker_version`).
//! Week 1 events carry none and count under [`UNKNOWN_VERSION`]. Because
//! nothing but the log is read, a replayed or rebuilt board gives the same
//! numbers.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::event::{Event, EventKind};
use crate::ids::TaskId;

/// The version a result counts under when its event records none.
pub const UNKNOWN_VERSION: &str = "unknown";

/// The counts for one task type, or one worker version of a type.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Counts {
    /// `result_submitted` events.
    pub submitted: u64,
    /// `result_approved`: a person accepted the result.
    pub approved: u64,
    /// `result_rejected`: a person sent it back with feedback.
    pub rejected: u64,
    /// `result_applied`: an L3 or L4 result that took effect on submit,
    /// without review.
    pub applied: u64,
    /// Results submitted for a task after a person rejected an earlier
    /// result of the same task: the rework.
    pub resubmitted: u64,
}

impl Counts {
    /// Approved over reviewed (approved plus rejected); `None` when no
    /// result of this row has been reviewed yet. Results applied without
    /// review are not in it.
    pub fn approval_rate(&self) -> Option<f64> {
        ratio(self.approved, self.approved + self.rejected)
    }

    /// Resubmitted over submitted; `None` when nothing was submitted.
    pub fn rework_rate(&self) -> Option<f64> {
        ratio(self.resubmitted, self.submitted)
    }

    fn add(&mut self, other: &Counts) {
        self.submitted += other.submitted;
        self.approved += other.approved;
        self.rejected += other.rejected;
        self.applied += other.applied;
        self.resubmitted += other.resubmitted;
    }
}

#[allow(clippy::cast_precision_loss)] // Counts stay far below 2^52.
fn ratio(num: u64, den: u64) -> Option<f64> {
    (den > 0).then(|| num as f64 / den as f64)
}

/// One row of the report: a task type, and either one worker version of it
/// or, with `worker_version` `None`, every version together.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricsRow {
    pub task_type: String,
    pub worker_version: Option<String>,
    #[serde(flatten)]
    pub counts: Counts,
    pub approval_rate: Option<f64>,
    pub rework_rate: Option<f64>,
}

impl MetricsRow {
    fn new(task_type: &str, worker_version: Option<&str>, counts: Counts) -> Self {
        MetricsRow {
            task_type: task_type.to_owned(),
            worker_version: worker_version.map(str::to_owned),
            approval_rate: counts.approval_rate(),
            rework_rate: counts.rework_rate(),
            counts,
        }
    }
}

/// The whole report: one row per task type, and one per worker version
/// within each type. Both are sorted by type, then version.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    pub by_type: Vec<MetricsRow>,
    pub by_version: Vec<MetricsRow>,
}

impl Metrics {
    /// Keep one task type's rows only: `board metrics --type` and
    /// `GET /metrics/ladder?type=` (week 6).
    pub fn retain_type(&mut self, task_type: &str) {
        self.by_type.retain(|row| row.task_type == task_type);
        self.by_version.retain(|row| row.task_type == task_type);
    }
}

/// Fold the log, in append order, into the report. Events of other kinds,
/// worker events and refusals are skipped; a result event for a task whose
/// `task_created` is not in `events` is skipped too, since its type is not
/// known. The same fold as [`MetricsFold`], over a log held in memory.
pub fn metrics(events: &[Event]) -> Metrics {
    let mut fold = MetricsFold::default();
    for event in events {
        fold.push(event);
    }
    fold.finish()
}

/// [`metrics`] one event at a time (week 4, T1.4), so `board metrics` reads
/// the log through a cursor instead of loading it. It holds one entry per
/// task (its type, and whether a result of it was rejected) and one per
/// type and version, never the events themselves.
#[derive(Debug, Default)]
pub struct MetricsFold {
    /// Each task type seen, once; tasks point into it.
    type_names: Vec<String>,
    /// Each task's type, as an index into `type_names`.
    types: HashMap<TaskId, usize>,
    rejected_once: HashSet<TaskId>,
    /// Counts by type index and worker version.
    rows: HashMap<(usize, String), Counts>,
}

impl MetricsFold {
    /// Fold in the next event of the log, in append order.
    pub fn push(&mut self, event: &Event) {
        let Some(task) = event.task_id else { return };
        if let EventKind::TaskCreated { task: new, .. } = &event.kind {
            let index = match self.type_names.iter().position(|t| *t == new.task_type) {
                Some(index) => index,
                None => {
                    self.type_names.push(new.task_type.clone());
                    self.type_names.len() - 1
                }
            };
            self.types.insert(task, index);
            return;
        }
        let Some(&task_type) = self.types.get(&task) else {
            return;
        };
        let (version, bump): (&Option<String>, fn(&mut Counts)) = match &event.kind {
            EventKind::ResultSubmitted { worker_version, .. } => {
                if self.rejected_once.contains(&task) {
                    (worker_version, |c| {
                        c.submitted += 1;
                        c.resubmitted += 1;
                    })
                } else {
                    (worker_version, |c| c.submitted += 1)
                }
            }
            EventKind::ResultApplied { worker_version } => (worker_version, |c| c.applied += 1),
            EventKind::ResultApproved { worker_version } => (worker_version, |c| c.approved += 1),
            EventKind::ResultRejected { worker_version, .. } => {
                self.rejected_once.insert(task);
                (worker_version, |c| c.rejected += 1)
            }
            _ => return,
        };
        let version = version.as_deref().unwrap_or(UNKNOWN_VERSION);
        bump(
            self.rows
                .entry((task_type, version.to_owned()))
                .or_default(),
        );
    }

    /// The report, sorted by type, then version.
    pub fn finish(self) -> Metrics {
        let rows: BTreeMap<(&str, &str), &Counts> = self
            .rows
            .iter()
            .map(|((index, version), counts)| {
                ((self.type_names[*index].as_str(), version.as_str()), counts)
            })
            .collect();
        let mut totals: BTreeMap<&str, Counts> = BTreeMap::new();
        for ((task_type, _), counts) in &rows {
            totals.entry(task_type).or_default().add(counts);
        }
        Metrics {
            by_type: totals
                .into_iter()
                .map(|(task_type, counts)| MetricsRow::new(task_type, None, counts))
                .collect(),
            by_version: rows
                .into_iter()
                .map(|((task_type, version), counts)| {
                    MetricsRow::new(task_type, Some(version), counts.clone())
                })
                .collect(),
        }
    }
}
