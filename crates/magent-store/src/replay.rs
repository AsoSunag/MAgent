//! T2.3: fold the event log back into the projection.

use std::collections::BTreeMap;

use magent_core::{Event, Task, TaskId, apply};
use sqlx::{Sqlite, Transaction};

use crate::error::StoreError;
use crate::rows::{EventRow, TaskRow};
use crate::store::{Store, insert_task};

/// How the live `tasks` table differs from the fold of the log. Empty when
/// the projection is exact.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectionDiff {
    /// Tasks the log creates that have no row.
    pub missing: Vec<TaskId>,
    /// Rows for tasks the log never created.
    pub extra: Vec<TaskId>,
    /// Rows that differ, in any column, from the fold of their events.
    pub changed: Vec<TaskId>,
}

impl ProjectionDiff {
    pub fn is_empty(&self) -> bool {
        self.missing.is_empty() && self.extra.is_empty() && self.changed.is_empty()
    }
}

/// Fold a log, in `seq` order, into one task per task id. Each event goes
/// through the same [`apply`] as the live path, which also checks versions,
/// task ids and transitions, so a damaged log fails here.
fn fold(events: impl IntoIterator<Item = Event>) -> Result<BTreeMap<TaskId, Task>, StoreError> {
    let mut tasks = BTreeMap::new();
    for event in events {
        let seq = event.seq;
        let current = event.task_id.and_then(|id| tasks.remove(&id));
        let next = apply(current, &event).map_err(|source| StoreError::Replay { seq, source })?;
        if let Some(task) = next {
            tasks.insert(task.id, task);
        }
    }
    Ok(tasks)
}

async fn read_log(tx: &mut Transaction<'static, Sqlite>) -> Result<Vec<Event>, StoreError> {
    sqlx::query_as::<_, EventRow>(
        "SELECT seq, id, task_id, version, kind, schema, payload, actor, at \
         FROM events ORDER BY seq",
    )
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(Event::try_from)
    .collect()
}

impl Store {
    /// The tasks the log folds into, in id order, without touching the
    /// `tasks` table.
    pub async fn replay(&self) -> Result<Vec<Task>, StoreError> {
        Ok(fold(self.events().await?)?.into_values().collect())
    }

    /// Throw the `tasks` table away and fill it again from the log, in one
    /// transaction. Returns the number of tasks written. Leases are
    /// operational state, not projection, and stay as they are.
    pub async fn rebuild_projection(&self) -> Result<usize, StoreError> {
        let mut tx = self.write_pool().begin_with("BEGIN IMMEDIATE").await?;
        let tasks = fold(read_log(&mut tx).await?)?;
        sqlx::query("DELETE FROM tasks").execute(&mut *tx).await?;
        for task in tasks.values() {
            insert_task(&mut tx, task).await?;
        }
        tx.commit().await?;
        Ok(tasks.len())
    }

    /// Compare the live `tasks` table, row by row and column by column, with
    /// the fold of the log. Reads both in one transaction, so a concurrent
    /// append cannot show up as a difference.
    pub async fn check_projection(&self) -> Result<ProjectionDiff, StoreError> {
        let mut tx = self.read_pool().begin().await?;
        let expected: BTreeMap<String, TaskRow> = fold(read_log(&mut tx).await?)?
            .values()
            .map(|task| (task.id.to_string(), TaskRow::from(task)))
            .collect();
        let live: BTreeMap<String, TaskRow> =
            sqlx::query_as::<_, TaskRow>(select_tasks!("ORDER BY id"))
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .map(|row| (row.id.clone(), row))
                .collect();
        tx.commit().await?;

        let id = |text: &String| {
            text.parse::<TaskId>()
                .map_err(|e| StoreError::corrupt("tasks", format!("id {text:?}: {e}")))
        };
        let mut diff = ProjectionDiff::default();
        for (key, row) in &expected {
            match live.get(key) {
                None => diff.missing.push(id(key)?),
                Some(live_row) if live_row != row => diff.changed.push(id(key)?),
                Some(_) => {}
            }
        }
        for key in live.keys().filter(|k| !expected.contains_key(*k)) {
            diff.extra.push(id(key)?);
        }
        Ok(diff)
    }
}
