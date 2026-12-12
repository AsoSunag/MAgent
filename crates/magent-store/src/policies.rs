//! Week 6, design decision 16: the policy streams and their projection.

use magent_core::{EVENT_SCHEMA_VERSION, Event, PolicyRecord, apply_policy};
use sqlx::{Sqlite, Transaction};

use crate::error::{StoreError, unique_violation};
use crate::rows::{EventInsert, EventRow, PolicyRow, version_to_db};
use crate::store::{NewEvent, Store, insert_event};

/// What a policy append wrote.
#[derive(Debug, Clone, PartialEq)]
pub struct AppendedPolicy {
    /// The events as stored, with `seq` and `version` filled in.
    pub events: Vec<Event>,
    /// The type's policy after the events; `None` if it still has none.
    pub policy: Option<PolicyRecord>,
}

impl Store {
    /// Append events to one task type's policy stream and update its row of
    /// `policies`, in one transaction: the policy stream's
    /// [`Store::append`].
    ///
    /// `current` is the policy as the caller read it. A concurrent append
    /// to the same type, a second creation included, fails with
    /// [`StoreError::PolicyConflict`] and writes nothing.
    pub async fn append_policy(
        &self,
        task_type: &str,
        current: Option<&PolicyRecord>,
        events: Vec<NewEvent>,
    ) -> Result<AppendedPolicy, StoreError> {
        if events.is_empty() {
            return Err(StoreError::InvalidAppend("no events"));
        }
        if current.is_some_and(|p| p.task_type != task_type) {
            return Err(StoreError::InvalidAppend(
                "task_type is not the current policy's type",
            ));
        }

        // Fold first, in memory: a bad sequence fails before any write.
        let mut policy = current.cloned();
        let mut folded = Vec::with_capacity(events.len());
        for new in events {
            let version = new
                .kind
                .bumps_version()
                .then(|| policy.as_ref().map_or(1, |p| p.revision + 1));
            let event = Event {
                seq: 0,
                id: new.id,
                task_id: None,
                worker_id: None,
                policy: Some(task_type.to_owned()),
                pool: None,
                version,
                at: new.at,
                actor: new.actor,
                schema: EVENT_SCHEMA_VERSION,
                kind: new.kind,
            };
            policy = apply_policy(policy, &event)?;
            folded.push(event);
        }
        let inserts = folded
            .iter()
            .map(EventInsert::new)
            .collect::<Result<Vec<_>, _>>()?;
        let conflict = || StoreError::PolicyConflict {
            task_type: task_type.to_owned(),
        };

        let mut tx = self.write_pool().begin_with("BEGIN IMMEDIATE").await?;
        for (event, insert) in folded.iter_mut().zip(&inserts) {
            event.seq = insert_event(&mut tx, insert, conflict).await?;
        }
        let changed = folded.iter().any(|e| e.kind.bumps_version());
        if let (true, Some(after)) = (changed, &policy) {
            match current {
                None => insert_policy(&mut tx, after).await?,
                Some(before) => update_policy(&mut tx, before, after).await?,
            }
        }
        tx.commit().await?;
        Ok(AppendedPolicy {
            events: folded,
            policy,
        })
    }

    /// One task type's policy as the board holds it.
    pub async fn policy(&self, task_type: &str) -> Result<Option<PolicyRecord>, StoreError> {
        sqlx::query_as::<_, PolicyRow>(select_policies!("WHERE task_type = ?"))
            .bind(task_type)
            .fetch_optional(self.read_pool())
            .await?
            .map(PolicyRecord::try_from)
            .transpose()
    }

    /// Every task type's policy, in name order.
    pub async fn policies(&self) -> Result<Vec<PolicyRecord>, StoreError> {
        sqlx::query_as::<_, PolicyRow>(select_policies!("ORDER BY task_type"))
            .fetch_all(self.read_pool())
            .await?
            .into_iter()
            .map(PolicyRecord::try_from)
            .collect()
    }

    /// The events of one task type's policy stream, in order.
    pub async fn policy_events(&self, task_type: &str) -> Result<Vec<Event>, StoreError> {
        sqlx::query_as::<_, EventRow>(select_events!(
            "WHERE stream = 'policy' AND stream_id = ? ORDER BY seq"
        ))
        .bind(task_type)
        .fetch_all(self.read_pool())
        .await?
        .into_iter()
        .map(Event::try_from)
        .collect()
    }
}

pub(crate) async fn insert_policy(
    tx: &mut Transaction<'static, Sqlite>,
    policy: &PolicyRecord,
) -> Result<(), StoreError> {
    let row = PolicyRow::from(policy);
    sqlx::query("INSERT INTO policies (task_type, autonomy, policy, revision) VALUES (?, ?, ?, ?)")
        .bind(&row.task_type)
        .bind(&row.autonomy)
        .bind(&row.policy)
        .bind(row.revision)
        .execute(&mut **tx)
        .await
        .map_err(|err| match unique_violation(&err) {
            Some(c) if c == "policies.task_type" => StoreError::PolicyConflict {
                task_type: policy.task_type.clone(),
            },
            _ => err.into(),
        })?;
    Ok(())
}

/// Write the new row only if the stored one is still at the revision the
/// caller read.
async fn update_policy(
    tx: &mut Transaction<'static, Sqlite>,
    before: &PolicyRecord,
    after: &PolicyRecord,
) -> Result<(), StoreError> {
    let row = PolicyRow::from(after);
    let done = sqlx::query(
        "UPDATE policies SET autonomy = ?, policy = ?, revision = ? \
         WHERE task_type = ? AND revision = ?",
    )
    .bind(&row.autonomy)
    .bind(&row.policy)
    .bind(row.revision)
    .bind(&row.task_type)
    .bind(version_to_db(before.revision))
    .execute(&mut **tx)
    .await?;
    if done.rows_affected() == 1 {
        Ok(())
    } else {
        Err(StoreError::PolicyConflict {
            task_type: after.task_type.clone(),
        })
    }
}
