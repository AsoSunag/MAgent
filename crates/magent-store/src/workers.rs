//! T1.1 and T1.2: the worker streams, their projection, and issued tokens.

use magent_core::{
    Actor, EVENT_SCHEMA_VERSION, Event, EventKind, Task, TokenId, Worker, WorkerId, apply,
    apply_worker,
};
use sqlx::{Sqlite, Transaction};
use time::OffsetDateTime;
use ulid::Ulid;

use crate::error::{StoreError, unique_violation};
use crate::rows::{
    EventInsert, LeaseRow, TaskRow, TokenRow, WorkerRow, parse_id, time_to_text, version_to_db,
};
use crate::store::{NewEvent, Store, insert_event, sync_lease, update_task};

/// What a worker append wrote.
#[derive(Debug, Clone, PartialEq)]
pub struct AppendedWorker {
    /// The events as stored, with `seq` and `version` filled in.
    pub events: Vec<Event>,
    /// The worker after the events; `None` if it still does not exist.
    pub worker: Option<Worker>,
    /// The `lease_released` events a `worker_disabled` wrote on the tasks
    /// the worker held, in the same transaction.
    pub released: Vec<Event>,
}

/// Whose authority a token carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenOwner {
    /// The admin role: no worker behind it.
    Admin,
    /// One registered worker.
    Worker(WorkerId),
}

/// A live (not revoked) token, as the tokens table holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredToken {
    pub id: TokenId,
    pub owner: TokenOwner,
}

impl Store {
    /// Append events to one worker's stream and update its projection row,
    /// in one transaction: the worker stream's [`Store::append`].
    ///
    /// `current` is the worker as the caller read it. A concurrent append
    /// to the same worker fails with [`StoreError::WorkerConflict`] and
    /// writes nothing.
    ///
    /// `token_hash` is the SHA-256 hash of the token a `worker_token_rotated`
    /// event issues, and must be given exactly when the events hold one such
    /// event. The token row is inserted, and every earlier live token of the
    /// worker revoked, in the same transaction.
    ///
    /// A `worker_disabled` event revokes every live token of the worker and
    /// releases every lease it holds, in the same transaction: each held task
    /// gets a `lease_released` (actor System, reason `worker_disabled`) and
    /// goes back to the queue. `mint` gives each of those events its id,
    /// so the store still mints nothing itself; it is not called otherwise.
    pub async fn append_worker(
        &self,
        worker_id: &WorkerId,
        current: Option<&Worker>,
        events: Vec<NewEvent>,
        token_hash: Option<&str>,
        mut mint: impl FnMut() -> Ulid,
    ) -> Result<AppendedWorker, StoreError> {
        if events.is_empty() {
            return Err(StoreError::InvalidAppend("no events"));
        }
        if current.is_some_and(|w| w.id != *worker_id) {
            return Err(StoreError::InvalidAppend(
                "worker_id is not the current worker's id",
            ));
        }
        let rotations = events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::WorkerTokenRotated { .. }))
            .count();
        if rotations > 1 || (rotations == 1) != token_hash.is_some() {
            return Err(StoreError::InvalidAppend(
                "a token hash goes with exactly one worker_token_rotated event",
            ));
        }

        // Fold first, in memory: a bad sequence fails before any write.
        let mut worker = current.cloned();
        let mut folded = Vec::with_capacity(events.len());
        for new in events {
            let version = new
                .kind
                .bumps_version()
                .then(|| worker.as_ref().map_or(1, |w| w.revision + 1));
            let event = Event {
                seq: 0,
                id: new.id,
                task_id: None,
                worker_id: Some(worker_id.clone()),
                policy: None,
                pool: None,
                version,
                at: new.at,
                actor: new.actor,
                schema: EVENT_SCHEMA_VERSION,
                kind: new.kind,
            };
            worker = apply_worker(worker, &event)?;
            folded.push(event);
        }
        let inserts = folded
            .iter()
            .map(EventInsert::new)
            .collect::<Result<Vec<_>, _>>()?;

        let mut tx = self.write_pool().begin_with("BEGIN IMMEDIATE").await?;
        for (event, insert) in folded.iter_mut().zip(&inserts) {
            event.seq = insert_event(&mut tx, insert, || StoreError::WorkerConflict {
                worker: worker_id.clone(),
            })
            .await?;
        }
        let changed = folded.iter().any(|e| e.kind.bumps_version());
        if let (true, Some(after)) = (changed, &worker) {
            match current {
                None => insert_worker(&mut tx, after).await?,
                Some(before) => update_worker(&mut tx, before, after).await?,
            }
        }
        let mut released = Vec::new();
        for event in &folded {
            match &event.kind {
                EventKind::WorkerTokenRotated { token } => {
                    let hash = token_hash.expect("checked above");
                    issue_worker_token(&mut tx, worker_id, *token, hash, event.at).await?;
                }
                EventKind::WorkerDisabled { .. } => {
                    revoke_worker_tokens(&mut tx, worker_id, event.at).await?;
                    released
                        .extend(release_worker_leases(&mut tx, worker_id, event, &mut mint).await?);
                }
                _ => {}
            }
        }
        tx.commit().await?;
        Ok(AppendedWorker {
            events: folded,
            worker,
            released,
        })
    }

    /// A registered worker by id.
    pub async fn worker(&self, id: &WorkerId) -> Result<Option<Worker>, StoreError> {
        sqlx::query_as::<_, WorkerRow>(select_workers!("WHERE id = ?"))
            .bind(id.as_str())
            .fetch_optional(self.read_pool())
            .await?
            .map(Worker::try_from)
            .transpose()
    }

    /// Every registered worker, in id order.
    pub async fn workers(&self) -> Result<Vec<Worker>, StoreError> {
        sqlx::query_as::<_, WorkerRow>(select_workers!("ORDER BY id"))
            .fetch_all(self.read_pool())
            .await?
            .into_iter()
            .map(Worker::try_from)
            .collect()
    }

    /// The live token with this hash; `None` if there is none or it was
    /// revoked.
    pub async fn token(&self, hash: &str) -> Result<Option<StoredToken>, StoreError> {
        let row = sqlx::query_as::<_, TokenRow>(
            "SELECT id, role, worker_id FROM tokens WHERE hash = ? AND revoked_at IS NULL",
        )
        .bind(hash)
        .fetch_optional(self.read_pool())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let owner = match (row.role.as_str(), row.worker_id) {
            ("admin", None) => TokenOwner::Admin,
            ("worker", Some(id)) => TokenOwner::Worker(WorkerId(id)),
            (role, worker) => {
                return Err(StoreError::corrupt(
                    "tokens",
                    format!("role {role:?} with worker {worker:?}"),
                ));
            }
        };
        Ok(Some(StoredToken {
            id: parse_id("tokens", &row.id)?,
            owner,
        }))
    }

    /// Store an admin token, unless a live one already exists. Returns
    /// whether it was stored. Checked and written in one transaction, so two
    /// servers starting at once on a new database store one between them.
    pub async fn bootstrap_admin_token(
        &self,
        id: TokenId,
        hash: &str,
        at: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        let mut tx = self.write_pool().begin_with("BEGIN IMMEDIATE").await?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM tokens WHERE role = 'admin' AND revoked_at IS NULL)",
        )
        .fetch_one(&mut *tx)
        .await?;
        if exists {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO tokens (id, hash, role, worker_id, created_at) \
             VALUES (?, ?, 'admin', NULL, ?)",
        )
        .bind(id.to_string())
        .bind(hash)
        .bind(time_to_text(at)?)
        .execute(&mut *tx)
        .await
        .map_err(token_error)?;
        tx.commit().await?;
        Ok(true)
    }
}

/// Revoke every live token of the worker.
async fn revoke_worker_tokens(
    tx: &mut Transaction<'static, Sqlite>,
    worker: &WorkerId,
    at: OffsetDateTime,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE tokens SET revoked_at = ? WHERE worker_id = ? AND revoked_at IS NULL")
        .bind(time_to_text(at)?)
        .bind(worker.as_str())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The reason a `lease_released` written by a disable records.
pub const WORKER_DISABLED: &str = "worker_disabled";

/// Release every lease the worker holds, as System, read and written inside
/// the disable's transaction so a claim that lands first is released too.
async fn release_worker_leases(
    tx: &mut Transaction<'static, Sqlite>,
    worker: &WorkerId,
    disabled: &Event,
    mint: &mut impl FnMut() -> Ulid,
) -> Result<Vec<Event>, StoreError> {
    let leases = sqlx::query_as::<_, LeaseRow>(
        "SELECT lease_id, task_id, worker_id, expires_at_ns, last_heartbeat_ns 
         FROM leases WHERE worker_id = ? ORDER BY task_id",
    )
    .bind(worker.as_str())
    .fetch_all(&mut **tx)
    .await?;
    let mut released = Vec::with_capacity(leases.len());
    for row in leases {
        let (task_id, lease) = row.decode()?;
        let task = sqlx::query_as::<_, TaskRow>(select_tasks!("WHERE id = ?"))
            .bind(task_id.to_string())
            .fetch_one(&mut **tx)
            .await
            .map_err(StoreError::from)
            .and_then(Task::try_from)?;
        let mut event = Event {
            seq: 0,
            id: mint(),
            task_id: Some(task_id),
            worker_id: None,
            policy: None,
            pool: None,
            version: Some(task.version + 1),
            at: disabled.at,
            actor: Actor::System,
            schema: EVENT_SCHEMA_VERSION,
            kind: EventKind::LeaseReleased {
                lease: lease.lease,
                reason: Some(WORKER_DISABLED.to_owned()),
            },
        };
        let after = apply(Some(task.clone()), &event)?.expect("a release keeps the task");
        let insert = EventInsert::new(&event)?;
        event.seq = insert_event(tx, &insert, || StoreError::VersionConflict {
            task: task_id,
        })
        .await?;
        update_task(tx, &task, &after).await?;
        sync_lease(tx, &event).await?;
        released.push(event);
    }
    Ok(released)
}

fn token_error(err: sqlx::Error) -> StoreError {
    match unique_violation(&err) {
        Some(c) if c == "tokens.hash" => StoreError::TokenTaken,
        _ => err.into(),
    }
}

/// Revoke the worker's live tokens and store the new one.
async fn issue_worker_token(
    tx: &mut Transaction<'static, Sqlite>,
    worker: &WorkerId,
    token: TokenId,
    hash: &str,
    at: OffsetDateTime,
) -> Result<(), StoreError> {
    let at = time_to_text(at)?;
    sqlx::query("UPDATE tokens SET revoked_at = ? WHERE worker_id = ? AND revoked_at IS NULL")
        .bind(&at)
        .bind(worker.as_str())
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO tokens (id, hash, role, worker_id, created_at) \
         VALUES (?, ?, 'worker', ?, ?)",
    )
    .bind(token.to_string())
    .bind(hash)
    .bind(worker.as_str())
    .bind(&at)
    .execute(&mut **tx)
    .await
    .map_err(token_error)?;
    Ok(())
}

pub(crate) async fn insert_worker(
    tx: &mut Transaction<'static, Sqlite>,
    worker: &Worker,
) -> Result<(), StoreError> {
    let row = WorkerRow::from(worker);
    sqlx::query(
        "INSERT INTO workers (id, kind, owner, capabilities, version, status, revision, labels) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.kind)
    .bind(&row.owner)
    .bind(&row.capabilities)
    .bind(&row.version)
    .bind(&row.status)
    .bind(row.revision)
    .bind(&row.labels)
    .execute(&mut **tx)
    .await
    .map_err(|err| match unique_violation(&err) {
        Some(c) if c == "workers.id" => StoreError::WorkerExists {
            worker: worker.id.clone(),
        },
        _ => err.into(),
    })?;
    Ok(())
}

/// Write the new row only if the stored one is still at the revision the
/// caller read.
async fn update_worker(
    tx: &mut Transaction<'static, Sqlite>,
    before: &Worker,
    after: &Worker,
) -> Result<(), StoreError> {
    let row = WorkerRow::from(after);
    let done = sqlx::query(
        "UPDATE workers SET kind = ?, owner = ?, capabilities = ?, version = ?, status = ?, \
         revision = ?, labels = ? WHERE id = ? AND revision = ?",
    )
    .bind(&row.kind)
    .bind(&row.owner)
    .bind(&row.capabilities)
    .bind(&row.version)
    .bind(&row.status)
    .bind(row.revision)
    .bind(&row.labels)
    .bind(&row.id)
    .bind(version_to_db(before.revision))
    .execute(&mut **tx)
    .await?;
    if done.rows_affected() == 1 {
        Ok(())
    } else {
        Err(StoreError::WorkerConflict {
            worker: after.id.clone(),
        })
    }
}
