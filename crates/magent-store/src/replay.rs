//! T2.3 and week 2 T1.1: fold the event log back into the projections.

use std::collections::BTreeMap;
use std::pin::pin;

use futures_util::{Stream as LogStream, TryStreamExt};
use magent_core::{Event, Stream, Task, TaskId, Worker, WorkerId, apply, apply_worker};

use crate::error::StoreError;
use crate::rows::{TaskRow, WorkerRow};
use crate::store::{Store, event_stream, insert_task};
use crate::workers::insert_worker;

/// How the live `tasks` and `workers` tables differ from the fold of the
/// log. Empty when both projections are exact.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectionDiff {
    /// Tasks the log creates that have no row.
    pub missing: Vec<TaskId>,
    /// Rows for tasks the log never created.
    pub extra: Vec<TaskId>,
    /// Rows that differ, in any column, from the fold of their events.
    pub changed: Vec<TaskId>,
    /// The same three lists for the workers table.
    pub missing_workers: Vec<WorkerId>,
    pub extra_workers: Vec<WorkerId>,
    pub changed_workers: Vec<WorkerId>,
}

impl ProjectionDiff {
    pub fn is_empty(&self) -> bool {
        self.missing.is_empty()
            && self.extra.is_empty()
            && self.changed.is_empty()
            && self.missing_workers.is_empty()
            && self.extra_workers.is_empty()
            && self.changed_workers.is_empty()
    }
}

/// How many rows a rebuild wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rebuilt {
    pub tasks: usize,
    pub workers: usize,
}

/// Both projections, as the log folds into them.
#[derive(Debug, Default)]
struct Folded {
    tasks: BTreeMap<TaskId, Task>,
    workers: BTreeMap<WorkerId, Worker>,
}

/// Fold a log, in `seq` order, into one task per task id and one worker per
/// worker id. Each event goes through the same [`apply`] or [`apply_worker`]
/// as the live path, which also checks versions, ids and transitions, so a
/// damaged log fails here. The log is read one event at a time (week 4,
/// T1.4): only the projections are held, never the whole log.
async fn fold(
    events: impl LogStream<Item = Result<Event, StoreError>>,
) -> Result<Folded, StoreError> {
    let mut out = Folded::default();
    let mut events = pin!(events);
    while let Some(event) = events.try_next().await? {
        let seq = event.seq;
        let replay = |source| StoreError::Replay { seq, source };
        match event.stream() {
            Stream::Task => {
                let current = event.task_id.and_then(|id| out.tasks.remove(&id));
                if let Some(task) = apply(current, &event).map_err(replay)? {
                    out.tasks.insert(task.id, task);
                }
            }
            Stream::Worker => {
                let current = event
                    .worker_id
                    .as_ref()
                    .and_then(|id| out.workers.remove(id));
                if let Some(worker) = apply_worker(current, &event).map_err(replay)? {
                    out.workers.insert(worker.id.clone(), worker);
                }
            }
        }
    }
    Ok(out)
}

/// The rows of one table that differ from the fold, by id.
struct Drift<I> {
    missing: Vec<I>,
    extra: Vec<I>,
    changed: Vec<I>,
}

/// Compare expected rows with live ones, keyed by their id text.
fn diff_rows<R: PartialEq, I>(
    expected: &BTreeMap<String, R>,
    live: &BTreeMap<String, R>,
    id: impl Fn(&String) -> Result<I, StoreError>,
) -> Result<Drift<I>, StoreError> {
    let (mut missing, mut extra, mut changed) = (Vec::new(), Vec::new(), Vec::new());
    for (key, row) in expected {
        match live.get(key) {
            None => missing.push(id(key)?),
            Some(live_row) if live_row != row => changed.push(id(key)?),
            Some(_) => {}
        }
    }
    for key in live.keys().filter(|k| !expected.contains_key(*k)) {
        extra.push(id(key)?);
    }
    Ok(Drift {
        missing,
        extra,
        changed,
    })
}

impl Store {
    /// The tasks the log folds into, in id order, without touching the
    /// `tasks` table.
    pub async fn replay(&self) -> Result<Vec<Task>, StoreError> {
        Ok(fold(self.log_stream()).await?.tasks.into_values().collect())
    }

    /// The workers the log folds into, in id order, without touching the
    /// `workers` table.
    pub async fn replay_workers(&self) -> Result<Vec<Worker>, StoreError> {
        Ok(fold(self.log_stream())
            .await?
            .workers
            .into_values()
            .collect())
    }

    /// Throw the `tasks` and `workers` tables away and fill them again from
    /// the log, in one transaction. Leases and tokens are operational state,
    /// not projection, and stay as they are.
    pub async fn rebuild_projection(&self) -> Result<Rebuilt, StoreError> {
        let mut tx = self.write_pool().begin_with("BEGIN IMMEDIATE").await?;
        let folded = fold(event_stream(&mut *tx)).await?;
        sqlx::query("DELETE FROM tasks").execute(&mut *tx).await?;
        sqlx::query("DELETE FROM workers").execute(&mut *tx).await?;
        for task in folded.tasks.values() {
            insert_task(&mut tx, task).await?;
        }
        for worker in folded.workers.values() {
            insert_worker(&mut tx, worker).await?;
        }
        tx.commit().await?;
        Ok(Rebuilt {
            tasks: folded.tasks.len(),
            workers: folded.workers.len(),
        })
    }

    /// Compare the live `tasks` and `workers` tables, row by row and column
    /// by column, with the fold of the log. Reads everything in one
    /// transaction, so a concurrent append cannot show up as a difference.
    pub async fn check_projection(&self) -> Result<ProjectionDiff, StoreError> {
        let mut tx = self.read_pool().begin().await?;
        let folded = fold(event_stream(&mut *tx)).await?;
        let live_tasks: BTreeMap<String, TaskRow> =
            sqlx::query_as::<_, TaskRow>(select_tasks!("ORDER BY id"))
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .map(|row| (row.id.clone(), row))
                .collect();
        let live_workers: BTreeMap<String, WorkerRow> =
            sqlx::query_as::<_, WorkerRow>(select_workers!("ORDER BY id"))
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .map(|row| (row.id.clone(), row))
                .collect();
        tx.commit().await?;

        let tasks: BTreeMap<String, TaskRow> = folded
            .tasks
            .values()
            .map(|task| (task.id.to_string(), TaskRow::from(task)))
            .collect();
        let workers: BTreeMap<String, WorkerRow> = folded
            .workers
            .values()
            .map(|worker| (worker.id.to_string(), WorkerRow::from(worker)))
            .collect();
        let task_id = |text: &String| {
            text.parse::<TaskId>()
                .map_err(|e| StoreError::corrupt("tasks", format!("id {text:?}: {e}")))
        };
        let worker_id = |text: &String| Ok(WorkerId(text.clone()));
        let tasks = diff_rows(&tasks, &live_tasks, task_id)?;
        let workers = diff_rows(&workers, &live_workers, worker_id)?;
        Ok(ProjectionDiff {
            missing: tasks.missing,
            extra: tasks.extra,
            changed: tasks.changed,
            missing_workers: workers.missing,
            extra_workers: workers.extra,
            changed_workers: workers.changed,
        })
    }
}
