use std::path::Path;
use std::time::Duration;

use magent_core::{
    Actor, EVENT_SCHEMA_VERSION, Event, EventKind, LeaseId, LiveLease, Task, TaskId, WorkerId,
    apply,
};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Sqlite, SqlitePool, Transaction};
use time::OffsetDateTime;
use ulid::Ulid;

use crate::error::{StoreError, unique_violation};
use crate::rows::{EventInsert, EventRow, LeaseRow, TaskRow, parse_id, time_to_ns, version_to_db};

/// An event the caller decided on, before the store gives it a sequence
/// number and a version.
#[derive(Debug, Clone, PartialEq)]
pub struct NewEvent {
    /// Minted by the caller, so the store needs no random source either.
    pub id: Ulid,
    pub at: OffsetDateTime,
    pub actor: Actor,
    pub kind: EventKind,
}

/// What an append wrote.
#[derive(Debug, Clone, PartialEq)]
pub struct Appended {
    /// The events as stored, with `seq` and `version` filled in.
    pub events: Vec<Event>,
    /// The task after the events; `None` if it still does not exist.
    pub task: Option<Task>,
}

/// The SQLite event store and its projection.
///
/// Writes go through a pool of one connection, so appends queue in the
/// process instead of fighting over SQLite's write lock; reads use their own
/// pool and, in WAL mode, never wait on a writer.
#[derive(Debug, Clone)]
pub struct Store {
    write: SqlitePool,
    read: SqlitePool,
}

impl Store {
    /// Open (or create) the database file at `path` and run the migrations.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));
        let write = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await?;
        sqlx::migrate!().run(&write).await?;
        let read = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options.read_only(true))
            .await?;
        Ok(Store { write, read })
    }

    /// Close both pools, waiting for open connections to finish.
    pub async fn close(&self) {
        self.write.close().await;
        self.read.close().await;
    }

    /// Append events for one task and update its projection row, in one
    /// transaction.
    ///
    /// `current` is the task as the caller read it before deciding, and
    /// `task_id` names it (or the new task, for a create). The store folds
    /// the events into `current` with [`apply`], numbers their versions,
    /// then writes events and projection together. If another writer got
    /// there first, `UNIQUE(task_id, version)` or the projection's version
    /// check refuses the write with [`StoreError::VersionConflict`] and
    /// nothing is written.
    ///
    /// `command_rejected` takes no version and leaves the projection alone.
    /// Lease rows follow the events: `task_claimed` inserts the lease, and
    /// `lease_released`, `lease_expired` and `result_submitted` delete it.
    pub async fn append(
        &self,
        task_id: Option<TaskId>,
        current: Option<&Task>,
        events: Vec<NewEvent>,
    ) -> Result<Appended, StoreError> {
        if events.is_empty() {
            return Err(StoreError::InvalidAppend("no events"));
        }
        if let Some(task) = current
            && task_id != Some(task.id)
        {
            return Err(StoreError::InvalidAppend(
                "task_id is not the current task's id",
            ));
        }

        // Fold first, in memory: a bad sequence fails before any write.
        let mut task = current.cloned();
        let mut folded = Vec::with_capacity(events.len());
        for new in events {
            let version = if new.kind.bumps_version() {
                if task_id.is_none() {
                    return Err(StoreError::InvalidAppend("a task event needs a task_id"));
                }
                Some(task.as_ref().map_or(1, |t| t.version + 1))
            } else {
                None
            };
            let event = Event {
                seq: 0,
                id: new.id,
                task_id,
                worker_id: None,
                version,
                at: new.at,
                actor: new.actor,
                schema: EVENT_SCHEMA_VERSION,
                kind: new.kind,
            };
            task = apply(task, &event)?;
            folded.push(event);
        }
        let inserts = folded
            .iter()
            .map(EventInsert::new)
            .collect::<Result<Vec<_>, _>>()?;

        let mut tx = self.write.begin_with("BEGIN IMMEDIATE").await?;
        for (event, insert) in folded.iter_mut().zip(&inserts) {
            event.seq = insert_event(&mut tx, insert, || match task_id {
                Some(task) => StoreError::VersionConflict { task },
                None => StoreError::InvalidAppend("a versioned task event needs a task_id"),
            })
            .await?;
        }
        let changed = folded.iter().any(|e| e.kind.bumps_version());
        if let (true, Some(after)) = (changed, &task) {
            match current {
                None => insert_task(&mut tx, after).await?,
                Some(before) => update_task(&mut tx, before, after).await?,
            }
        }
        for event in &folded {
            sync_lease(&mut tx, event).await?;
        }
        tx.commit().await?;
        Ok(Appended {
            events: folded,
            task,
        })
    }

    /// Record a heartbeat on a live lease: it moves the expiry and writes no
    /// event. Fails with [`StoreError::NoSuchLease`] once the lease is gone.
    pub async fn touch_lease(
        &self,
        lease: LeaseId,
        heartbeat_at: OffsetDateTime,
        expires_at: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let done = sqlx::query(
            "UPDATE leases SET last_heartbeat_ns = ?, expires_at_ns = ? WHERE lease_id = ?",
        )
        .bind(time_to_ns(heartbeat_at)?)
        .bind(time_to_ns(expires_at)?)
        .bind(lease.to_string())
        .execute(&self.write)
        .await?;
        if done.rows_affected() == 1 {
            Ok(())
        } else {
            Err(StoreError::NoSuchLease { lease })
        }
    }

    /// One task's projection row.
    pub async fn task(&self, id: TaskId) -> Result<Option<Task>, StoreError> {
        sqlx::query_as::<_, TaskRow>(select_tasks!("WHERE id = ?"))
            .bind(id.to_string())
            .fetch_optional(&self.read)
            .await?
            .map(Task::try_from)
            .transpose()
    }

    /// The task created with this idempotency key, if any.
    pub async fn task_by_idempotency_key(&self, key: &str) -> Result<Option<Task>, StoreError> {
        sqlx::query_as::<_, TaskRow>(select_tasks!("WHERE idempotency_key = ?"))
            .bind(key)
            .fetch_optional(&self.read)
            .await?
            .map(Task::try_from)
            .transpose()
    }

    /// Every task, in id (creation) order.
    pub async fn tasks(&self) -> Result<Vec<Task>, StoreError> {
        sqlx::query_as::<_, TaskRow>(select_tasks!("ORDER BY id"))
            .fetch_all(&self.read)
            .await?
            .into_iter()
            .map(Task::try_from)
            .collect()
    }

    /// The highest-priority queued task of a type; the oldest wins a tie.
    pub async fn next_queued(&self, task_type: &str) -> Result<Option<Task>, StoreError> {
        sqlx::query_as::<_, TaskRow>(select_tasks!(
            "WHERE task_type = ? AND state = 'queued' ORDER BY priority DESC, id LIMIT 1"
        ))
        .bind(task_type)
        .fetch_optional(&self.read)
        .await?
        .map(Task::try_from)
        .transpose()
    }

    /// The task streams' events, refusals of task commands included, in
    /// append order. Worker events are left out: see [`Store::log`].
    pub async fn events(&self) -> Result<Vec<Event>, StoreError> {
        sqlx::query_as::<_, EventRow>(select_events!("WHERE stream = 'task' ORDER BY seq"))
            .fetch_all(&self.read)
            .await?
            .into_iter()
            .map(Event::try_from)
            .collect()
    }

    /// The whole log, task and worker streams together, in append order.
    pub async fn log(&self) -> Result<Vec<Event>, StoreError> {
        sqlx::query_as::<_, EventRow>(select_events!("ORDER BY seq"))
            .fetch_all(&self.read)
            .await?
            .into_iter()
            .map(Event::try_from)
            .collect()
    }

    /// One worker's events, in append order.
    pub async fn worker_events(&self, id: &WorkerId) -> Result<Vec<Event>, StoreError> {
        sqlx::query_as::<_, EventRow>(select_events!(
            "WHERE stream = 'worker' AND stream_id = ? ORDER BY seq"
        ))
        .bind(id.as_str())
        .fetch_all(&self.read)
        .await?
        .into_iter()
        .map(Event::try_from)
        .collect()
    }

    /// One task's events, in append order.
    pub async fn task_events(&self, id: TaskId) -> Result<Vec<Event>, StoreError> {
        sqlx::query_as::<_, EventRow>(select_events!(
            "WHERE stream = 'task' AND stream_id = ? ORDER BY seq"
        ))
        .bind(id.to_string())
        .fetch_all(&self.read)
        .await?
        .into_iter()
        .map(Event::try_from)
        .collect()
    }

    /// A live lease by id, with the task it holds.
    pub async fn lease(&self, lease: LeaseId) -> Result<Option<(TaskId, LiveLease)>, StoreError> {
        sqlx::query_as::<_, LeaseRow>(
            "SELECT lease_id, task_id, worker_id, expires_at_ns, last_heartbeat_ns \
             FROM leases WHERE lease_id = ?",
        )
        .bind(lease.to_string())
        .fetch_optional(&self.read)
        .await?
        .map(LeaseRow::decode)
        .transpose()
    }

    /// Every live lease whose expiry is before `at`, the longest expired
    /// first, with the task each one holds. A lease that expires exactly at
    /// `at` is still live, as `decide` sees it.
    pub async fn expired_leases(
        &self,
        at: OffsetDateTime,
    ) -> Result<Vec<(TaskId, LiveLease)>, StoreError> {
        sqlx::query_as::<_, LeaseRow>(
            "SELECT lease_id, task_id, worker_id, expires_at_ns, last_heartbeat_ns \
             FROM leases WHERE expires_at_ns < ? ORDER BY expires_at_ns, lease_id",
        )
        .bind(time_to_ns(at)?)
        .fetch_all(&self.read)
        .await?
        .into_iter()
        .map(LeaseRow::decode)
        .collect()
    }

    /// The task whose cancel ended `lease` (change C), if one did. A lease
    /// command on such a lease is answered 410 Gone rather than "no such
    /// lease": the work is no longer wanted.
    pub async fn cancelled_lease(&self, lease: LeaseId) -> Result<Option<TaskId>, StoreError> {
        let id: Option<String> = sqlx::query_scalar(
            "SELECT stream_id FROM events WHERE stream = 'task' AND kind = 'task_cancelled' \
             AND json_extract(payload, '$.lease') = ? LIMIT 1",
        )
        .bind(lease.to_string())
        .fetch_optional(&self.read)
        .await?;
        id.map(|id| parse_id("events", &id)).transpose()
    }

    /// The live lease on a task, if it has one.
    pub async fn task_lease(&self, task: TaskId) -> Result<Option<LiveLease>, StoreError> {
        Ok(sqlx::query_as::<_, LeaseRow>(
            "SELECT lease_id, task_id, worker_id, expires_at_ns, last_heartbeat_ns \
             FROM leases WHERE task_id = ?",
        )
        .bind(task.to_string())
        .fetch_optional(&self.read)
        .await?
        .map(LeaseRow::decode)
        .transpose()?
        .map(|(_, lease)| lease))
    }

    pub(crate) fn write_pool(&self) -> &SqlitePool {
        &self.write
    }

    pub(crate) fn read_pool(&self) -> &SqlitePool {
        &self.read
    }
}

/// Insert one event. `conflict` is the error for a version another writer
/// already took in the same stream.
pub(crate) async fn insert_event(
    tx: &mut Transaction<'static, Sqlite>,
    row: &EventInsert,
    conflict: impl FnOnce() -> StoreError,
) -> Result<i64, StoreError> {
    sqlx::query_scalar(
        "INSERT INTO events (id, stream, stream_id, version, kind, schema, payload, actor, at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING seq",
    )
    .bind(&row.id)
    .bind(row.stream.as_str())
    .bind(&row.stream_id)
    .bind(row.version)
    .bind(row.kind)
    .bind(row.schema)
    .bind(&row.payload)
    .bind(&row.actor)
    .bind(&row.at)
    .fetch_one(&mut **tx)
    .await
    .map_err(|err| match unique_violation(&err) {
        Some(c) if c.contains("events.version") => conflict(),
        _ => err.into(),
    })
}

pub(crate) async fn insert_task(
    tx: &mut Transaction<'static, Sqlite>,
    task: &Task,
) -> Result<(), StoreError> {
    let row = TaskRow::from(task);
    sqlx::query(
        "INSERT INTO tasks (id, task_type, title, inputs, deps, parent, state, priority, \
         source, idempotency_key, created_by, holder, submission, feedback, version) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.task_type)
    .bind(&row.title)
    .bind(&row.inputs)
    .bind(&row.deps)
    .bind(&row.parent)
    .bind(&row.state)
    .bind(row.priority)
    .bind(&row.source)
    .bind(&row.idempotency_key)
    .bind(&row.created_by)
    .bind(&row.holder)
    .bind(&row.submission)
    .bind(&row.feedback)
    .bind(row.version)
    .execute(&mut **tx)
    .await
    .map_err(|err| match unique_violation(&err) {
        Some(c) if c == "tasks.idempotency_key" => StoreError::IdempotencyKeyTaken {
            key: row.idempotency_key.clone().unwrap_or_default(),
        },
        Some(c) if c == "tasks.id" => StoreError::TaskExists { task: task.id },
        _ => err.into(),
    })?;
    Ok(())
}

/// Write the new row only if the stored one is still at the version the
/// caller read: a second guard behind `UNIQUE(task_id, version)`.
pub(crate) async fn update_task(
    tx: &mut Transaction<'static, Sqlite>,
    before: &Task,
    after: &Task,
) -> Result<(), StoreError> {
    let row = TaskRow::from(after);
    let done = sqlx::query(
        "UPDATE tasks SET task_type = ?, title = ?, inputs = ?, deps = ?, parent = ?, \
         state = ?, priority = ?, source = ?, idempotency_key = ?, created_by = ?, \
         holder = ?, submission = ?, feedback = ?, version = ? WHERE id = ? AND version = ?",
    )
    .bind(&row.task_type)
    .bind(&row.title)
    .bind(&row.inputs)
    .bind(&row.deps)
    .bind(&row.parent)
    .bind(&row.state)
    .bind(row.priority)
    .bind(&row.source)
    .bind(&row.idempotency_key)
    .bind(&row.created_by)
    .bind(&row.holder)
    .bind(&row.submission)
    .bind(&row.feedback)
    .bind(row.version)
    .bind(&row.id)
    .bind(version_to_db(before.version))
    .execute(&mut **tx)
    .await?;
    if done.rows_affected() == 1 {
        Ok(())
    } else {
        Err(StoreError::VersionConflict { task: after.id })
    }
}

/// Keep the leases table in step with the lease events, and the
/// transcripts table with `transcript_attached`.
pub(crate) async fn sync_lease(
    tx: &mut Transaction<'static, Sqlite>,
    event: &Event,
) -> Result<(), StoreError> {
    match &event.kind {
        EventKind::TaskClaimed {
            worker,
            lease,
            expires_at,
            ..
        } => {
            let task = event
                .task_id
                .ok_or(StoreError::InvalidAppend("a claim needs a task_id"))?;
            sqlx::query(
                "INSERT INTO leases (lease_id, task_id, worker_id, expires_at_ns) \
                 VALUES (?, ?, ?, ?)",
            )
            .bind(lease.to_string())
            .bind(task.to_string())
            .bind(worker.as_str())
            .bind(time_to_ns(*expires_at)?)
            .execute(&mut **tx)
            .await
            .map_err(|err| match unique_violation(&err) {
                Some(c) if c == "leases.task_id" => StoreError::LeaseTaken { task },
                _ => err.into(),
            })?;
        }
        EventKind::LeaseReleased { lease, .. }
        | EventKind::LeaseExpired { lease, .. }
        | EventKind::ResultSubmitted { lease, .. }
        // Change C: a cancel ends the claim in the same transaction.
        | EventKind::TaskCancelled {
            lease: Some(lease), ..
        } => {
            sqlx::query("DELETE FROM leases WHERE lease_id = ?")
                .bind(lease.to_string())
                .execute(&mut **tx)
                .await?;
        }
        // D8: the confirmed transcript is no longer waiting on the submit.
        EventKind::TranscriptAttached {
            transcript, lease, ..
        } => {
            let done = sqlx::query(
                "UPDATE transcripts SET attached_at = ?                  WHERE id = ? AND lease_id = ? AND attached_at IS NULL",
            )
            .bind(crate::rows::time_to_text(event.at)?)
            .bind(transcript.to_string())
            .bind(lease.to_string())
            .execute(&mut **tx)
            .await?;
            if done.rows_affected() != 1 {
                return Err(StoreError::InvalidAppend(
                    "transcript_attached names no waiting upload of its lease",
                ));
            }
        }
        EventKind::TaskCreated { .. }
        | EventKind::TaskUpdated { .. }
        | EventKind::TaskCancelled { lease: None, .. }
        | EventKind::CommentAdded { .. }
        | EventKind::TaskStarted { .. }
        | EventKind::ResultApproved { .. }
        | EventKind::ResultRejected { .. }
        | EventKind::CommandRejected { .. } => {}
        // append() folds with apply(), which refuses worker events.
        EventKind::WorkerRegistered { .. }
        | EventKind::WorkerCapabilitiesChanged { .. }
        | EventKind::WorkerDisabled { .. }
        | EventKind::WorkerEnabled
        | EventKind::WorkerVersionChanged { .. }
        | EventKind::WorkerTokenRotated { .. } => {}
    }
    Ok(())
}
