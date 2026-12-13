use std::path::Path;
use std::time::Duration;

use std::collections::{BTreeMap, BTreeSet};

use futures_util::{Stream, StreamExt};
use magent_core::{
    Actor, EVENT_SCHEMA_VERSION, Event, EventKind, Labels, LeaseId, LiveLease, Task, TaskId,
    TaskState, WorkerId, apply,
};
use sqlx::migrate::Migrator;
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
    /// What the same transaction wrote to other tasks' streams, in append
    /// order: the children a pipeline run created, `task_cancelled` for the
    /// open children of a cancelled task, and `task_unblocked` for every
    /// blocked task whose deps are now all done (week 3, D9 and T1.1).
    pub cascade: Vec<Event>,
}

/// A task a pipeline run creates, written in the run's own append (D9).
#[derive(Debug, Clone, PartialEq)]
pub struct NewChild {
    pub id: TaskId,
    /// Its `task_created` event.
    pub event: NewEvent,
}

/// What an append expects of the L3 review count (week 3, T2.3): the
/// caller decided whether a submit is the type's review sample from the
/// number of L3 results the type had before it. The append checks that
/// number again inside its transaction and fails with
/// [`StoreError::VersionConflict`] if another submit of the type landed in
/// between, so the caller decides again and the sample stays deterministic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleGuard {
    pub task_type: String,
    /// L3 `result_submitted` events of the type before this one.
    pub prior: u64,
}

/// What a claim expects of its type's concurrency (week 7, day 6): no more
/// than `max` tasks of the type claimed or in progress before it. The
/// append counts them again inside its transaction, where writes are one at
/// a time, and fails with [`StoreError::ConcurrencyCap`] if claims landed
/// in between, so two claims racing cannot both pass the limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcurrencyGuard {
    pub task_type: String,
    pub max: u32,
}

/// What an append checks inside its transaction before it writes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Guards {
    pub sample: Option<SampleGuard>,
    pub concurrency: Option<ConcurrencyGuard>,
}

/// How many tasks of a type are claimed or in progress.
const COUNT_HELD: &str =
    "SELECT COUNT(*) FROM tasks WHERE task_type = ? AND state IN ('claimed', 'in_progress')";

/// How many queued tasks a claim of the next task reads at a time while it
/// looks for one the worker's labels match (week 7).
pub const QUEUE_WINDOW: i64 = 200;

/// How many L3 results of a type the log holds.
const COUNT_L3_RESULTS: &str = "SELECT COUNT(*) FROM events e JOIN tasks t ON t.id = e.stream_id \
     WHERE e.stream = 'task' AND e.kind = 'result_submitted' AND t.task_type = ? \
     AND json_extract(e.payload, '$.autonomy') = 'L3'";

/// The board's migrations, built in.
static MIGRATOR: Migrator = sqlx::migrate!();

/// Every event of the log in `seq` order, decoded one row at a time from
/// `executor`: a pool, or a transaction for a read that must agree with
/// other reads in it.
pub(crate) fn event_stream<'e, E>(
    executor: E,
) -> impl Stream<Item = Result<Event, StoreError>> + Send + 'e
where
    E: sqlx::Executor<'e, Database = Sqlite> + 'e,
{
    sqlx::query_as::<_, EventRow>(select_events!("ORDER BY seq"))
        .fetch(executor)
        .map(|row| -> Result<Event, StoreError> { Event::try_from(row?) })
}

/// Compare the migrations the file has had with those this build knows,
/// without running any: [`StoreError::SchemaBehind`] if any is missing,
/// [`StoreError::SchemaAhead`] if the file has one this build does not know.
/// A file with no migrations table at all is behind by every migration; one
/// with a failed migration is [`StoreError::SchemaDirty`], and one whose
/// applied migration differs from this build's (another checksum) is
/// [`StoreError::SchemaMismatch`]: the same checks `Store::open` makes.
async fn check_schema(pool: &SqlitePool) -> Result<(), StoreError> {
    let has_table: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' \
         AND name = '_sqlx_migrations')",
    )
    .fetch_one(pool)
    .await?;
    let rows: Vec<(i64, bool, Vec<u8>)> = if has_table {
        sqlx::query_as("SELECT version, success, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(pool)
            .await?
    } else {
        Vec::new()
    };
    // A failed migration is not "behind": `board serve` refuses it too.
    if let Some((version, ..)) = rows.iter().find(|(_, success, _)| !success) {
        return Err(StoreError::SchemaDirty { version: *version });
    }
    let applied: BTreeMap<i64, Vec<u8>> = rows
        .into_iter()
        .map(|(version, _, checksum)| (version, checksum))
        .collect();
    // Nor is a migration edited after it was applied: sqlx's `run` refuses
    // it with `VersionMismatch`, so `board serve` would not start on it.
    let up = || {
        MIGRATOR
            .iter()
            .filter(|m| !m.migration_type.is_down_migration())
    };
    if let Some(m) = up().find(|m| {
        applied
            .get(&m.version)
            .is_some_and(|checksum| checksum.as_slice() != &*m.checksum)
    }) {
        return Err(StoreError::SchemaMismatch { version: m.version });
    }
    let applied: BTreeSet<i64> = applied.into_keys().collect();
    let known: BTreeSet<i64> = up().map(|m| m.version).collect();
    let missing: Vec<i64> = known.difference(&applied).copied().collect();
    if !missing.is_empty() {
        return Err(StoreError::SchemaBehind { missing });
    }
    let unknown: Vec<i64> = applied.difference(&known).copied().collect();
    if !unknown.is_empty() {
        return Err(StoreError::SchemaAhead { unknown });
    }
    Ok(())
}

/// Why the board cancels the open tasks below a cancelled pipeline run.
pub fn run_cancelled(run: TaskId) -> String {
    format!("run {run} was cancelled")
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
    /// Only `board serve` opens the board this way.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let options = Self::options(path.as_ref())
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal);
        let write = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await?;
        MIGRATOR.run(&write).await?;
        let read = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options.read_only(true))
            .await?;
        Ok(Store { write, read })
    }

    /// Open an existing database read-only (week 4, T1.3): SQLite's
    /// `mode=ro`, no migration, no journal-mode change, so the file is left
    /// exactly as it was. A file whose schema is behind this build is
    /// refused with [`StoreError::SchemaBehind`], which names `board serve`
    /// as the way to migrate it. Every write through the returned store
    /// fails. For `board metrics` and `board replay --check`.
    pub async fn open_read_only(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let options = Self::options(path.as_ref()).read_only(true);
        let read = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        check_schema(&read).await?;
        Ok(Store {
            write: read.clone(),
            read,
        })
    }

    /// Open an existing database for writing without migrating it: a file
    /// whose schema is behind is refused, as by [`Store::open_read_only`].
    /// For `board replay --rebuild`, which rewrites the projection but
    /// leaves migrating to `board serve`.
    pub async fn open_current(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let options = Self::options(path.as_ref()).synchronous(SqliteSynchronous::Normal);
        let write = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await?;
        if let Err(err) = check_schema(&write).await {
            write.close().await;
            return Err(err);
        }
        let read = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options.read_only(true))
            .await?;
        Ok(Store { write, read })
    }

    /// What every open shares. `create_if_missing` is off unless
    /// [`Store::open`] turns it on.
    fn options(path: &Path) -> SqliteConnectOptions {
        SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5))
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
    ///
    /// The same transaction also writes what the events set off in other
    /// tasks (see [`Appended::cascade`]), with ids from [`Ulid::generate`];
    /// [`Store::append_with`] takes the ids from the caller and adds a
    /// pipeline run's children.
    pub async fn append(
        &self,
        task_id: Option<TaskId>,
        current: Option<&Task>,
        events: Vec<NewEvent>,
    ) -> Result<Appended, StoreError> {
        self.append_with(task_id, current, events, Vec::new(), Ulid::generate)
            .await
    }

    /// [`Store::append`], plus the children a pipeline run creates (D9),
    /// all in one transaction: if any write fails, none is kept.
    ///
    /// Each child is one `task_created` event on a new task's stream; a
    /// child whose idempotency key is taken fails the whole append with
    /// [`StoreError::IdempotencyKeyTaken`].
    ///
    /// After the events and the children, the transaction writes, as the
    /// System actor and with ids from `mint`:
    ///
    /// - `task_cancelled` for every open (blocked, queued, claimed or in
    ///   progress) child of a task the events cancelled, and so on down the
    ///   tree. A claimed child's cancel names its lease, which ends.
    /// - `task_unblocked` for every blocked task whose deps are all done,
    ///   when the events finished one of those deps or created the task
    ///   itself. Both are read inside the transaction, so a create racing
    ///   the last dep's approval is never left blocked. A cancelled dep
    ///   unblocks nothing.
    pub async fn append_with(
        &self,
        task_id: Option<TaskId>,
        current: Option<&Task>,
        events: Vec<NewEvent>,
        children: Vec<NewChild>,
        mint: impl FnMut() -> Ulid,
    ) -> Result<Appended, StoreError> {
        self.append_guarded(task_id, current, events, children, mint, Guards::default())
            .await
    }

    /// [`Store::append_with`], checking the [`Guards`] first, in the same
    /// transaction.
    pub async fn append_guarded(
        &self,
        task_id: Option<TaskId>,
        current: Option<&Task>,
        events: Vec<NewEvent>,
        children: Vec<NewChild>,
        mut mint: impl FnMut() -> Ulid,
        guards: Guards,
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
                policy: None,
                pool: None,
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

        // Each child folds on its own: one task_created, version 1.
        let mut spawned = Vec::with_capacity(children.len());
        for child in children {
            if !matches!(child.event.kind, EventKind::TaskCreated { .. }) {
                return Err(StoreError::InvalidAppend(
                    "a child is one task_created event",
                ));
            }
            if Some(child.id) == task_id {
                return Err(StoreError::InvalidAppend(
                    "a child cannot be its own parent",
                ));
            }
            let event = Event {
                seq: 0,
                id: child.event.id,
                task_id: Some(child.id),
                worker_id: None,
                policy: None,
                pool: None,
                version: Some(1),
                at: child.event.at,
                actor: child.event.actor,
                schema: EVENT_SCHEMA_VERSION,
                kind: child.event.kind,
            };
            let created = apply(None, &event)?.expect("task_created makes a task");
            spawned.push((event, created));
        }

        let mut tx = self.write.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(guard) = guards.concurrency {
            let held: i64 = sqlx::query_scalar(COUNT_HELD)
                .bind(&guard.task_type)
                .fetch_one(&mut *tx)
                .await?;
            if held >= i64::from(guard.max) {
                return Err(StoreError::ConcurrencyCap {
                    task_type: guard.task_type,
                    max: guard.max,
                });
            }
        }
        if let Some(guard) = guards.sample {
            let prior: i64 = sqlx::query_scalar(COUNT_L3_RESULTS)
                .bind(&guard.task_type)
                .fetch_one(&mut *tx)
                .await?;
            if u64::try_from(prior).ok() != Some(guard.prior) {
                return Err(match task_id {
                    Some(task) => StoreError::VersionConflict { task },
                    None => StoreError::InvalidAppend("a sampled submit needs a task_id"),
                });
            }
        }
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
        let mut cascade = Vec::new();
        for (mut event, created) in spawned {
            let insert = EventInsert::new(&event)?;
            let id = created.id;
            event.seq =
                insert_event(&mut tx, &insert, || StoreError::TaskExists { task: id }).await?;
            insert_task(&mut tx, &created).await?;
            cascade.push(event);
        }
        if changed && let Some(after) = &task {
            let at = folded.last().expect("a changed task has events").at;
            cascade.extend(follow_on(&mut tx, current, after, at, &mut mint).await?);
        }
        tx.commit().await?;
        Ok(Appended {
            events: folded,
            task,
            cascade,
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

    /// When each queued task last joined the queue (week 7, `GET /demand`):
    /// the time of its latest event that leaves a task queued, its create,
    /// its unblock, a released or expired lease, or a rejected result.
    pub async fn queued_since(&self) -> Result<BTreeMap<TaskId, OffsetDateTime>, StoreError> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT e.stream_id, e.at FROM events e JOIN ( \
                 SELECT stream_id, MAX(seq) AS seq FROM events \
                 WHERE stream = 'task' AND version IS NOT NULL \
                   AND kind IN ('task_created', 'task_unblocked', 'lease_released', \
                                'lease_expired', 'result_rejected') \
                   AND stream_id IN (SELECT id FROM tasks WHERE state = 'queued') \
                 GROUP BY stream_id \
             ) last ON e.seq = last.seq",
        )
        .fetch_all(&self.read)
        .await?;
        rows.into_iter()
            .map(|(id, at)| {
                let id = parse_id::<TaskId>("events", &id)?;
                let at = OffsetDateTime::parse(&at, &time::format_description::well_known::Rfc3339)
                    .map_err(|e| StoreError::corrupt("events", format!("at {at:?}: {e}")))?;
                Ok((id, at))
            })
            .collect()
    }

    /// The highest-priority queued task of a type; the oldest wins a tie.
    /// Requirements are not looked at: see [`Store::next_queued_matching`].
    pub async fn next_queued(&self, task_type: &str) -> Result<Option<Task>, StoreError> {
        sqlx::query_as::<_, TaskRow>(select_tasks!(
            "WHERE task_type = ? AND state = 'queued' AND copilot IS NULL \
             ORDER BY priority DESC, id LIMIT 1"
        ))
        .bind(task_type)
        .fetch_optional(&self.read)
        .await?
        .map(Task::try_from)
        .transpose()
    }

    /// The oldest copilot request still waiting whose task's requirements
    /// `labels` meet (week 7, day 7): the next one a worker that accepts
    /// copilot requests takes. Requests are taken in the order they were
    /// made, whatever the task's type or priority; read in pages of
    /// [`QUEUE_WINDOW`], like [`Store::next_queued_matching`]. Requests of
    /// `skip_types` (those at their `claim.max_concurrent`) are passed
    /// over, so they do not hold up the ones behind them.
    pub async fn next_copilot_request(
        &self,
        labels: &Labels,
        skip_types: &[String],
    ) -> Result<Option<Task>, StoreError> {
        let skip_types = serde_json::to_string(skip_types).expect("strings serialise");
        let mut after: Option<(i64, String)> = None;
        loop {
            let page = sqlx::query_as::<_, TaskRow>(select_tasks!(
                "WHERE copilot_waiting_ns IS NOT NULL AND state = 'queued' \
                 AND task_type NOT IN (SELECT value FROM json_each(?4)) \
                 AND (?1 IS NULL OR copilot_waiting_ns > ?1 \
                      OR (copilot_waiting_ns = ?1 AND id > ?2)) \
                 ORDER BY copilot_waiting_ns, id LIMIT ?3"
            ))
            .bind(after.as_ref().map(|(at, _)| *at))
            .bind(after.as_ref().map(|(_, id)| id.as_str()))
            .bind(QUEUE_WINDOW)
            .bind(&skip_types)
            .fetch_all(&self.read)
            .await?;
            let full = page.len() as i64 == QUEUE_WINDOW;
            after = page
                .last()
                .and_then(|row| row.copilot_waiting_ns.map(|at| (at, row.id.clone())));
            for row in page {
                let task = Task::try_from(row)?;
                if task.requires.matches(labels) {
                    return Ok(Some(task));
                }
            }
            if !full || after.is_none() {
                return Ok(None);
            }
        }
    }

    /// How many copilot requests with the same requirements as `task`'s
    /// were made before it and still wait: the ones taken before it. One
    /// count, so a person polling their request does not read every
    /// waiting request. 0 when `task` has no waiting request.
    pub async fn copilot_ahead(&self, task: TaskId) -> Result<u64, StoreError> {
        let ahead: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM tasks t, \
                 (SELECT copilot_waiting_ns AS ns, id AS me, requires AS req \
                  FROM tasks WHERE id = ? AND copilot_waiting_ns IS NOT NULL) s \
             WHERE t.copilot_waiting_ns IS NOT NULL AND t.state = 'queued' \
               AND t.requires = s.req \
               AND (t.copilot_waiting_ns < s.ns OR (t.copilot_waiting_ns = s.ns AND t.id < s.me))",
        )
        .bind(task.to_string())
        .fetch_one(&self.read)
        .await?;
        Ok(u64::try_from(ahead).unwrap_or(0))
    }

    /// The number of the log's latest event, refusals included: it moves
    /// whenever anything the log records changes. 0 for an empty log.
    pub async fn last_seq(&self) -> Result<i64, StoreError> {
        let seq: Option<i64> = sqlx::query_scalar("SELECT MAX(seq) FROM events")
            .fetch_one(&self.read)
            .await?;
        Ok(seq.unwrap_or(0))
    }

    /// How many tasks of `task_type` are claimed or in progress now: what
    /// its `claim.max_concurrent` bounds (week 7, day 6).
    pub async fn held_of_type(&self, task_type: &str) -> Result<u64, StoreError> {
        let held: i64 = sqlx::query_scalar(COUNT_HELD)
            .bind(task_type)
            .fetch_one(&self.read)
            .await?;
        Ok(u64::try_from(held).unwrap_or(0))
    }

    /// The highest-priority queued task of any of `task_types` whose
    /// requirements `labels` meet; the oldest wins a tie (week 7, design
    /// decision 18). Tasks the labels do not meet are skipped. The queue is
    /// read in pages of [`QUEUE_WINDOW`] tasks, each starting after the last
    /// task of the one before, until a task matches or the queue ends, so a
    /// claim holds at most one page in memory and never misses a task it
    /// could take because tasks it could not fill the first page.
    pub async fn next_queued_matching(
        &self,
        task_types: &[String],
        labels: &Labels,
    ) -> Result<Option<Task>, StoreError> {
        let task_types = serde_json::to_string(task_types).expect("strings serialise");
        let mut after: Option<(i64, String)> = None;
        loop {
            let page = sqlx::query_as::<_, TaskRow>(select_tasks!(
                "WHERE task_type IN (SELECT value FROM json_each(?1)) AND state = 'queued' \
                 AND copilot IS NULL AND (?2 IS NULL OR priority < ?2 OR (priority = ?2 AND id > ?3)) \
                 ORDER BY priority DESC, id LIMIT ?4"
            ))
            .bind(&task_types)
            .bind(after.as_ref().map(|(priority, _)| *priority))
            .bind(after.as_ref().map(|(_, id)| id.as_str()))
            .bind(QUEUE_WINDOW)
            .fetch_all(&self.read)
            .await?;
            let full = page.len() as i64 == QUEUE_WINDOW;
            after = page.last().map(|row| (row.priority, row.id.clone()));
            for row in page {
                let task = Task::try_from(row)?;
                if task.requires.matches(labels) {
                    return Ok(Some(task));
                }
            }
            if !full {
                return Ok(None);
            }
        }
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

    /// The whole log, task, worker and policy streams together, in append
    /// order, one event at a time (week 4, T1.4): rows come through one cursor, so
    /// a fold over it holds what it folds into, never the whole log.
    pub fn log_stream(&self) -> impl Stream<Item = Result<Event, StoreError>> + Send + '_ {
        event_stream(&self.read)
    }

    /// The whole log, every stream together, in append order.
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

    /// The events of every worker in `ids`, in append order, in one
    /// query: what a pool's budget reads for its slots (week 7, day 6).
    /// A worker with no events has none in the answer.
    pub async fn workers_events(&self, ids: &[WorkerId]) -> Result<Vec<Event>, StoreError> {
        let ids = serde_json::to_string(&ids.iter().map(WorkerId::as_str).collect::<Vec<_>>())
            .expect("strings serialise");
        sqlx::query_as::<_, EventRow>(select_events!(
            "WHERE stream = 'worker' AND stream_id IN (SELECT value FROM json_each(?)) \
             ORDER BY seq"
        ))
        .bind(ids)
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

    /// How many L3 results of a type were submitted so far (T2.3).
    pub async fn l3_results(&self, task_type: &str) -> Result<u64, StoreError> {
        let n: i64 = sqlx::query_scalar(COUNT_L3_RESULTS)
            .bind(task_type)
            .fetch_one(&self.read)
            .await?;
        u64::try_from(n).map_err(|_| StoreError::corrupt("events", format!("count {n}")))
    }

    /// A task's children: the tasks a pipeline run created, in id order.
    pub async fn children(&self, parent: TaskId) -> Result<Vec<Task>, StoreError> {
        sqlx::query_as::<_, TaskRow>(select_tasks!("WHERE parent = ? ORDER BY id"))
            .bind(parent.to_string())
            .fetch_all(&self.read)
            .await?
            .into_iter()
            .map(Task::try_from)
            .collect()
    }

    /// Whether any task below this one, at any depth, is still open
    /// (blocked, queued, claimed or in progress).
    pub async fn has_open_descendants(&self, task: TaskId) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar(
            "WITH RECURSIVE tree(id) AS ( \
                 SELECT id FROM tasks WHERE parent = ? \
                 UNION ALL SELECT t.id FROM tasks t JOIN tree ON t.parent = tree.id) \
             SELECT EXISTS (SELECT 1 FROM tasks WHERE id IN (SELECT id FROM tree) \
                 AND state IN ('blocked', 'queued', 'claimed', 'in_progress'))",
        )
        .bind(task.to_string())
        .fetch_one(&self.read)
        .await?)
    }

    pub(crate) fn write_pool(&self) -> &SqlitePool {
        &self.write
    }

    pub(crate) fn read_pool(&self) -> &SqlitePool {
        &self.read
    }
}

/// The board's own writes that an append sets off in other tasks: cancel
/// the open children of a task it cancelled, then unblock the tasks whose
/// deps it finished (or the task it created, if its deps are done by now).
async fn follow_on(
    tx: &mut Transaction<'static, Sqlite>,
    before: Option<&Task>,
    after: &Task,
    at: OffsetDateTime,
    mint: &mut impl FnMut() -> Ulid,
) -> Result<Vec<Event>, StoreError> {
    let was = before.map(|t| t.state);
    let mut written = Vec::new();

    // Walk the whole tree below a cancelled task: open tasks are cancelled;
    // finished ones stay as they are, but their own children are visited.
    if after.state == TaskState::Cancelled && was != Some(TaskState::Cancelled) {
        let mut parents = vec![after.id];
        while let Some(parent) = parents.pop() {
            let children =
                sqlx::query_as::<_, TaskRow>(select_tasks!("WHERE parent = ? ORDER BY id"))
                    .bind(parent.to_string())
                    .fetch_all(&mut **tx)
                    .await?;
            for row in children {
                let child = Task::try_from(row)?;
                parents.push(child.id);
                if !child.state.is_open() {
                    continue;
                }
                let lease = if child.state.is_held() {
                    task_lease_in(tx, child.id).await?
                } else {
                    None
                };
                let kind = EventKind::TaskCancelled {
                    reason: Some(run_cancelled(after.id)),
                    lease,
                };
                written.push(write_system(tx, &child, kind, at, mint).await?);
            }
        }
    }

    let mut candidates = BTreeSet::new();
    if after.state == TaskState::Done && was != Some(TaskState::Done) {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM tasks WHERE state = 'blocked' \
             AND EXISTS (SELECT 1 FROM json_each(tasks.deps) WHERE json_each.value = ?) \
             ORDER BY id",
        )
        .bind(after.id.to_string())
        .fetch_all(&mut **tx)
        .await?;
        for id in ids {
            candidates.insert(parse_id::<TaskId>("tasks", &id)?);
        }
    }
    if before.is_none() && after.state == TaskState::Blocked {
        candidates.insert(after.id);
    }
    for id in candidates {
        let task = sqlx::query_as::<_, TaskRow>(select_tasks!("WHERE id = ?"))
            .bind(id.to_string())
            .fetch_one(&mut **tx)
            .await
            .map_err(StoreError::from)
            .and_then(Task::try_from)?;
        if task.state != TaskState::Blocked || task.deps.is_empty() {
            continue;
        }
        let open: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM json_each(?) AS d \
             WHERE NOT EXISTS (SELECT 1 FROM tasks t WHERE t.id = d.value AND t.state = 'done')",
        )
        .bind(json_text(&task.deps)?)
        .fetch_one(&mut **tx)
        .await?;
        if open == 0 {
            written.push(write_system(tx, &task, EventKind::TaskUnblocked, at, mint).await?);
        }
    }
    Ok(written)
}

/// The live lease on a task, read inside a transaction.
async fn task_lease_in(
    tx: &mut Transaction<'static, Sqlite>,
    task: TaskId,
) -> Result<Option<LeaseId>, StoreError> {
    let id: Option<String> = sqlx::query_scalar("SELECT lease_id FROM leases WHERE task_id = ?")
        .bind(task.to_string())
        .fetch_optional(&mut **tx)
        .await?;
    id.map(|id| parse_id("leases", &id)).transpose()
}

/// Write one System event on a task the transaction read, with its
/// projection row and lease row.
async fn write_system(
    tx: &mut Transaction<'static, Sqlite>,
    task: &Task,
    kind: EventKind,
    at: OffsetDateTime,
    mint: &mut impl FnMut() -> Ulid,
) -> Result<Event, StoreError> {
    let mut event = Event {
        seq: 0,
        id: mint(),
        task_id: Some(task.id),
        worker_id: None,
        policy: None,
        pool: None,
        version: Some(task.version + 1),
        at,
        actor: Actor::System,
        schema: EVENT_SCHEMA_VERSION,
        kind,
    };
    let after = apply(Some(task.clone()), &event)?.expect("an event keeps its task");
    let insert = EventInsert::new(&event)?;
    let id = task.id;
    event.seq = insert_event(tx, &insert, || StoreError::VersionConflict { task: id }).await?;
    update_task(tx, task, &after).await?;
    sync_lease(tx, &event).await?;
    Ok(event)
}

fn json_text<T: serde::Serialize>(value: &T) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|e| StoreError::corrupt("tasks", e))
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
    let row = TaskRow::try_from(task)?;
    sqlx::query(
        "INSERT INTO tasks (id, task_type, title, inputs, deps, parent, state, priority, \
         source, idempotency_key, created_by, holder, submission, feedback, version, requires, \
         copilot, copilot_waiting_ns) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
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
    .bind(&row.requires)
    .bind(&row.copilot)
    .bind(row.copilot_waiting_ns)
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
    let row = TaskRow::try_from(after)?;
    let done = sqlx::query(
        "UPDATE tasks SET task_type = ?, title = ?, inputs = ?, deps = ?, parent = ?, \
         state = ?, priority = ?, source = ?, idempotency_key = ?, created_by = ?, \
         holder = ?, submission = ?, feedback = ?, version = ?, requires = ?, copilot = ?, \
         copilot_waiting_ns = ? WHERE id = ? AND version = ?",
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
    .bind(&row.requires)
    .bind(&row.copilot)
    .bind(row.copilot_waiting_ns)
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
        // T2.4: the expired transcript's row goes with the event; the
        // server deletes the file once the append commits.
        EventKind::TranscriptExpired { transcript, .. } => {
            sqlx::query("DELETE FROM transcripts WHERE id = ? AND attached_at IS NOT NULL")
                .bind(transcript.to_string())
                .execute(&mut **tx)
                .await?;
        }
        EventKind::TaskCreated { .. }
        | EventKind::TaskUpdated { .. }
        | EventKind::TaskCancelled { lease: None, .. }
        | EventKind::CommentAdded { .. }
        | EventKind::TaskUnblocked
        | EventKind::TaskStarted { .. }
        | EventKind::CopilotRequested
        | EventKind::CopilotRequestCancelled { .. }
        | EventKind::ResultApproved { .. }
        | EventKind::ResultRejected { .. }
        | EventKind::ResultApplied { .. }
        | EventKind::CommandRejected { .. } => {}
        // append() folds with apply(), which refuses worker events.
        EventKind::WorkerRegistered { .. }
        | EventKind::WorkerCapabilitiesChanged { .. }
        | EventKind::WorkerLabelsChanged { .. }
        | EventKind::WorkerDisabled { .. }
        | EventKind::WorkerEnabled
        | EventKind::WorkerVersionChanged { .. }
        | EventKind::WorkerTokenRotated { .. }
        // Nor does it take policy events.
        | EventKind::PolicyCreated { .. }
        | EventKind::AutonomyChanged { .. }
        | EventKind::MaxConcurrentChanged { .. }
        // Nor pool events.
        | EventKind::PoolCreated { .. }
        | EventKind::PoolChanged { .. }
        | EventKind::PoolScaled { .. }
        | EventKind::PoolCapped { .. }
        | EventKind::PoolUncapped { .. } => {}
    }
    Ok(())
}
