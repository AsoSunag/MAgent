//! Week 7, design decision 19: pools as board state.
//!
//! A pool describes one kind of worker the scaler may start. Each pool has
//! a stream of its own in the log, like a task type's policy:
//! `pool_created` holds the whole pool, in the shape of a pool file with
//! every default filled in, and `pool_changed` holds the whole pool after
//! an admin person's change. [`apply_pool`] folds them into a
//! [`PoolRecord`], the row of the `pools` table. Checking that a pool makes
//! sense is `magent-policy`'s job; this fold only keeps the stream
//! consistent.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::event::{Event, EventKind, Stream};
use crate::machine::ApplyError;

/// One pool as the log folds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoolRecord {
    pub name: String,
    /// The pool in the shape of a pool file, every default filled in.
    pub pool: Value,
    /// The number of events in the pool's stream.
    pub revision: u64,
}

/// Fold one event into a pool: the pool stream's [`crate::apply`]. Used
/// after each pool append and by replay, so the `pools` table is always
/// exactly the fold of the log.
///
/// Checks the stream, the name, the version and that the event fits: one
/// creation per pool, and every document naming the stream's pool.
pub fn apply_pool(
    record: Option<PoolRecord>,
    event: &Event,
) -> Result<Option<PoolRecord>, ApplyError> {
    let name = event.kind.name();
    if event.stream() != Stream::Pool
        || event
            .kind
            .stream()
            .is_some_and(|stream| stream != Stream::Pool)
    {
        return Err(ApplyError::WrongStream {
            event: name,
            stream: "pool",
        });
    }
    let bad = |reason: &str| ApplyError::InvalidPoolEvent {
        event: name,
        reason: reason.to_owned(),
    };
    let Some(pool) = event.pool.as_deref() else {
        return Err(bad("names no pool"));
    };
    let check_version = |expected: u64| {
        if event.version == Some(expected) {
            Ok(())
        } else {
            Err(ApplyError::VersionGap {
                expected: Some(expected),
                found: event.version,
            })
        }
    };
    let names_pool = |doc: &Value| doc.get("pool").and_then(Value::as_str) == Some(pool);
    match (&event.kind, record) {
        (EventKind::PoolCreated { pool: doc, .. }, None) => {
            check_version(1)?;
            if !names_pool(doc) {
                return Err(bad("the pool's name is not the stream's"));
            }
            Ok(Some(PoolRecord {
                name: pool.to_owned(),
                pool: doc.clone(),
                revision: 1,
            }))
        }
        (EventKind::PoolCreated { .. }, Some(_)) => Err(bad("the pool already exists")),
        (
            EventKind::PoolScaled { .. }
            | EventKind::PoolCapped { .. }
            | EventKind::PoolUncapped { .. },
            None,
        ) => Err(bad("the pool does not exist yet")),
        (
            EventKind::CommandRejected { .. }
            | EventKind::PoolScaled { .. }
            | EventKind::PoolCapped { .. }
            | EventKind::PoolUncapped { .. },
            record,
        ) => {
            if event.version.is_some() {
                return Err(ApplyError::VersionGap {
                    expected: None,
                    found: event.version,
                });
            }
            if record.as_ref().is_some_and(|r| r.name != pool) {
                return Err(bad("the event is for another pool"));
            }
            Ok(record)
        }
        (_, None) => Err(bad("the pool does not exist yet")),
        (EventKind::PoolChanged { pool: doc, .. }, Some(mut record)) => {
            if record.name != pool {
                return Err(bad("the event is for another pool"));
            }
            check_version(record.revision + 1)?;
            if !names_pool(doc) {
                return Err(bad("the pool's name is not the stream's"));
            }
            if *doc == record.pool {
                return Err(bad("the change changes nothing"));
            }
            record.pool = doc.clone();
            record.revision += 1;
            Ok(Some(record))
        }
        (_, Some(_)) => Err(ApplyError::WrongStream {
            event: name,
            stream: "pool",
        }),
    }
}
