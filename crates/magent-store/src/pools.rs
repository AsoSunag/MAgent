//! Week 7, design decision 19: the pool streams and their projection.

use magent_core::{EVENT_SCHEMA_VERSION, Event, EventKind, PoolRecord, apply_pool};
use sqlx::{Sqlite, Transaction};

use crate::error::{StoreError, unique_violation};
use crate::rows::{EventInsert, EventRow, PoolRow, version_to_db};
use crate::store::{NewEvent, Store, insert_event};

/// What a pool append wrote.
#[derive(Debug, Clone, PartialEq)]
pub struct AppendedPool {
    /// The events as stored, with `seq` and `version` filled in.
    pub events: Vec<Event>,
    /// The pool after the events; `None` if it still does not exist.
    pub pool: Option<PoolRecord>,
}

impl Store {
    /// Append events to one pool's stream and update its row of `pools`,
    /// in one transaction: the pool stream's [`Store::append`].
    ///
    /// `current` is the pool as the caller read it. A concurrent append to
    /// the same pool, a second creation included, fails with
    /// [`StoreError::PoolConflict`] and writes nothing.
    pub async fn append_pool(
        &self,
        name: &str,
        current: Option<&PoolRecord>,
        events: Vec<NewEvent>,
    ) -> Result<AppendedPool, StoreError> {
        if events.is_empty() {
            return Err(StoreError::InvalidAppend("no events"));
        }
        if current.is_some_and(|p| p.name != name) {
            return Err(StoreError::InvalidAppend("name is not the current pool's"));
        }

        // Fold first, in memory: a bad sequence fails before any write.
        let mut pool = current.cloned();
        let mut folded = Vec::with_capacity(events.len());
        for new in events {
            let version = new
                .kind
                .bumps_version()
                .then(|| pool.as_ref().map_or(1, |p| p.revision + 1));
            let event = Event {
                seq: 0,
                id: new.id,
                task_id: None,
                worker_id: None,
                policy: None,
                pool: Some(name.to_owned()),
                version,
                at: new.at,
                actor: new.actor,
                schema: EVENT_SCHEMA_VERSION,
                kind: new.kind,
            };
            pool = apply_pool(pool, &event)?;
            folded.push(event);
        }
        let inserts = folded
            .iter()
            .map(EventInsert::new)
            .collect::<Result<Vec<_>, _>>()?;
        let conflict = || StoreError::PoolConflict {
            pool: name.to_owned(),
        };

        let mut tx = self.write_pool().begin_with("BEGIN IMMEDIATE").await?;
        for (event, insert) in folded.iter_mut().zip(&inserts) {
            event.seq = insert_event(&mut tx, insert, conflict).await?;
        }
        let changed = folded.iter().any(|e| e.kind.bumps_version());
        if let (true, Some(after)) = (changed, &pool) {
            match current {
                None => insert_pool(&mut tx, after).await?,
                Some(before) => update_pool(&mut tx, before, after).await?,
            }
        }
        tx.commit().await?;
        Ok(AppendedPool {
            events: folded,
            pool,
        })
    }

    /// One pool as the board holds it.
    pub async fn pool(&self, name: &str) -> Result<Option<PoolRecord>, StoreError> {
        sqlx::query_as::<_, PoolRow>(select_pools!("WHERE name = ?"))
            .bind(name)
            .fetch_optional(self.read_pool())
            .await?
            .map(PoolRecord::try_from)
            .transpose()
    }

    /// Every pool, in name order.
    pub async fn pools(&self) -> Result<Vec<PoolRecord>, StoreError> {
        sqlx::query_as::<_, PoolRow>(select_pools!("ORDER BY name"))
            .fetch_all(self.read_pool())
            .await?
            .into_iter()
            .map(PoolRecord::try_from)
            .collect()
    }

    /// The limit that holds the pool below what its queue asks for, as the
    /// log last recorded it: the `limit` of its latest `pool_capped`, or
    /// `None` if there is none or a `pool_uncapped` came after it (week 7,
    /// day 6).
    pub async fn pool_cap(&self, name: &str) -> Result<Option<String>, StoreError> {
        let row = sqlx::query_as::<_, EventRow>(select_events!(
            "WHERE stream = 'pool' AND stream_id = ? \
             AND kind IN ('pool_capped', 'pool_uncapped') ORDER BY seq DESC LIMIT 1"
        ))
        .bind(name)
        .fetch_optional(self.read_pool())
        .await?;
        Ok(
            match row.map(Event::try_from).transpose()?.map(|e| e.kind) {
                Some(EventKind::PoolCapped { limit, .. }) => Some(limit),
                _ => None,
            },
        )
    }

    /// The events of one pool's stream, refusals included, in order.
    pub async fn pool_events(&self, name: &str) -> Result<Vec<Event>, StoreError> {
        sqlx::query_as::<_, EventRow>(select_events!(
            "WHERE stream = 'pool' AND stream_id = ? ORDER BY seq"
        ))
        .bind(name)
        .fetch_all(self.read_pool())
        .await?
        .into_iter()
        .map(Event::try_from)
        .collect()
    }
}

pub(crate) async fn insert_pool(
    tx: &mut Transaction<'static, Sqlite>,
    pool: &PoolRecord,
) -> Result<(), StoreError> {
    let row = PoolRow::from(pool);
    sqlx::query("INSERT INTO pools (name, pool, revision) VALUES (?, ?, ?)")
        .bind(&row.name)
        .bind(&row.pool)
        .bind(row.revision)
        .execute(&mut **tx)
        .await
        .map_err(|err| match unique_violation(&err) {
            Some(c) if c == "pools.name" => StoreError::PoolConflict {
                pool: pool.name.clone(),
            },
            _ => err.into(),
        })?;
    Ok(())
}

/// Write the new row only if the stored one is still at the revision the
/// caller read.
async fn update_pool(
    tx: &mut Transaction<'static, Sqlite>,
    before: &PoolRecord,
    after: &PoolRecord,
) -> Result<(), StoreError> {
    let row = PoolRow::from(after);
    let done =
        sqlx::query("UPDATE pools SET pool = ?, revision = ? WHERE name = ? AND revision = ?")
            .bind(&row.pool)
            .bind(row.revision)
            .bind(&row.name)
            .bind(version_to_db(before.revision))
            .execute(&mut **tx)
            .await?;
    if done.rows_affected() == 1 {
        Ok(())
    } else {
        Err(StoreError::PoolConflict {
            pool: after.name.clone(),
        })
    }
}
