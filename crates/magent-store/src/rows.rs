//! Rows as SQLite stores them, and their conversion to and from core types.
//!
//! JSON columns use `serde_json`'s default map, which keeps keys sorted, so
//! encoding the same task twice gives the same text. That is what lets
//! `check_projection` compare rows as stored.

use magent_core::{
    Autonomy, Event, LeaseId, LiveLease, PolicyRecord, PoolRecord, Stream, Task, TaskId, TaskState,
    Worker, WorkerId, WorkerKind, WorkerStatus,
};
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use ulid::Ulid;

use crate::error::StoreError;

/// One row of `tasks`, column for column.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct TaskRow {
    pub id: String,
    pub task_type: String,
    pub title: String,
    pub inputs: String,
    pub deps: String,
    pub parent: Option<String>,
    pub state: String,
    pub priority: i64,
    pub source: String,
    pub idempotency_key: Option<String>,
    pub created_by: String,
    pub holder: Option<String>,
    pub submission: Option<String>,
    pub feedback: Option<String>,
    pub version: i64,
    pub requires: String,
    pub copilot: Option<String>,
    /// While a copilot request waits, when it was made: derived from
    /// `copilot`, for the order requests are taken in.
    pub copilot_waiting_ns: Option<i64>,
}

/// One row of `events`.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct EventRow {
    pub seq: i64,
    pub id: String,
    pub stream: String,
    pub stream_id: Option<String>,
    pub version: Option<i64>,
    pub kind: String,
    pub schema: i64,
    pub payload: String,
    pub actor: String,
    pub at: String,
}

/// One row of `leases`.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct LeaseRow {
    pub lease_id: String,
    pub task_id: String,
    pub worker_id: String,
    pub expires_at_ns: i64,
    pub last_heartbeat_ns: Option<i64>,
}

fn json<T: serde::Serialize + ?Sized>(value: &T) -> String {
    // Core types serialise to JSON without failing: no maps with non-string
    // keys, no custom serialisers that can error.
    serde_json::to_string(value).expect("core types serialise to JSON")
}

fn from_json<T: serde::de::DeserializeOwned>(
    table: &'static str,
    column: &str,
    text: &str,
) -> Result<T, StoreError> {
    serde_json::from_str(text).map_err(|e| StoreError::corrupt(table, format!("{column}: {e}")))
}

pub(crate) fn parse_id<T: std::str::FromStr>(
    table: &'static str,
    text: &str,
) -> Result<T, StoreError>
where
    T::Err: std::fmt::Display,
{
    text.parse()
        .map_err(|e| StoreError::corrupt(table, format!("id {text:?}: {e}")))
}

fn state_from_str(text: &str) -> Result<TaskState, StoreError> {
    TaskState::ALL
        .into_iter()
        .find(|s| s.as_str() == text)
        .ok_or_else(|| StoreError::corrupt("tasks", format!("state {text:?}")))
}

pub(crate) fn version_to_db(version: u64) -> i64 {
    // Versions count one task's events; they never get near i64::MAX.
    i64::try_from(version).expect("task version fits in i64")
}

fn version_from_db(table: &'static str, version: i64) -> Result<u64, StoreError> {
    u64::try_from(version).map_err(|_| StoreError::corrupt(table, format!("version {version}")))
}

pub(crate) fn time_to_text(at: OffsetDateTime) -> Result<String, StoreError> {
    at.format(&Rfc3339).map_err(|_| {
        StoreError::InvalidAppend(
            "event time is not RFC 3339 (year outside 0000-9999 or a seconds offset)",
        )
    })
}

pub(crate) fn time_to_ns(at: OffsetDateTime) -> Result<i64, StoreError> {
    i64::try_from(at.unix_timestamp_nanos())
        .map_err(|_| StoreError::InvalidAppend("lease time outside the years 1678 to 2261"))
}

pub(crate) fn time_from_ns(ns: i64) -> Result<OffsetDateTime, StoreError> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ns))
        .map_err(|e| StoreError::corrupt("leases", e))
}

impl TryFrom<&Task> for TaskRow {
    type Error = StoreError;

    fn try_from(task: &Task) -> Result<Self, StoreError> {
        Ok(TaskRow {
            id: task.id.to_string(),
            task_type: task.task_type.clone(),
            title: task.title.clone(),
            inputs: json(&task.inputs),
            deps: json(&task.deps),
            parent: task.parent.map(|p| p.to_string()),
            state: task.state.as_str().to_owned(),
            priority: i64::from(task.priority),
            source: json(&task.source),
            idempotency_key: task.idempotency_key.clone(),
            created_by: json(&task.created_by),
            holder: task.holder.as_ref().map(|h| h.to_string()),
            submission: task.submission.as_ref().map(json),
            feedback: task.feedback.clone(),
            version: version_to_db(task.version),
            requires: json(&task.requires),
            copilot: task.copilot.as_ref().map(json),
            copilot_waiting_ns: task
                .copilot
                .as_ref()
                .filter(|c| c.is_waiting())
                .map(|c| time_to_ns(c.requested_at))
                .transpose()?,
        })
    }
}

impl TryFrom<TaskRow> for Task {
    type Error = StoreError;

    fn try_from(row: TaskRow) -> Result<Self, StoreError> {
        const T: &str = "tasks";
        Ok(Task {
            id: parse_id(T, &row.id)?,
            task_type: row.task_type,
            title: row.title,
            inputs: from_json::<Value>(T, "inputs", &row.inputs)?,
            deps: from_json(T, "deps", &row.deps)?,
            parent: row.parent.as_deref().map(|p| parse_id(T, p)).transpose()?,
            state: state_from_str(&row.state)?,
            priority: i32::try_from(row.priority)
                .map_err(|_| StoreError::corrupt(T, format!("priority {}", row.priority)))?,
            source: from_json(T, "source", &row.source)?,
            idempotency_key: row.idempotency_key,
            created_by: from_json(T, "created_by", &row.created_by)?,
            holder: row.holder.map(WorkerId),
            submission: row
                .submission
                .as_deref()
                .map(|s| from_json(T, "submission", s))
                .transpose()?,
            feedback: row.feedback,
            version: version_from_db(T, row.version)?,
            requires: from_json(T, "requires", &row.requires)?,
            copilot: row
                .copilot
                .as_deref()
                .map(|c| from_json(T, "copilot", c))
                .transpose()?,
        })
    }
}

/// The columns of a new `events` row; `seq` comes from SQLite.
pub(crate) struct EventInsert {
    pub id: String,
    pub stream: Stream,
    pub stream_id: Option<String>,
    pub version: Option<i64>,
    pub kind: &'static str,
    pub schema: i64,
    pub payload: String,
    pub actor: String,
    pub at: String,
}

impl EventInsert {
    pub fn new(event: &Event) -> Result<Self, StoreError> {
        let named = [
            event.task_id.is_some(),
            event.worker_id.is_some(),
            event.policy.is_some(),
            event.pool.is_some(),
        ];
        if named.into_iter().filter(|n| *n).count() > 1 {
            return Err(StoreError::InvalidAppend(
                "an event names one task, worker, policy or pool, not more",
            ));
        }
        if event.kind.stream().is_some_and(|s| s != event.stream()) {
            return Err(StoreError::InvalidAppend(
                "the event does not belong in the stream it names",
            ));
        }
        Ok(EventInsert {
            id: event.id.to_string(),
            stream: event.stream(),
            stream_id: match event.stream() {
                Stream::Task => event.task_id.map(|t| t.to_string()),
                Stream::Worker => event.worker_id.as_ref().map(ToString::to_string),
                Stream::Policy => event.policy.clone(),
                Stream::Pool => event.pool.clone(),
            },
            version: event.version.map(version_to_db),
            kind: event.kind.name(),
            schema: i64::from(event.schema),
            payload: json(&event.kind),
            actor: json(&event.actor),
            at: time_to_text(event.at)?,
        })
    }
}

impl TryFrom<EventRow> for Event {
    type Error = StoreError;

    fn try_from(row: EventRow) -> Result<Self, StoreError> {
        const T: &str = "events";
        let kind: magent_core::EventKind = from_json(T, "payload", &row.payload)?;
        if kind.name() != row.kind {
            return Err(StoreError::corrupt(
                T,
                format!(
                    "seq {}: kind {} but payload {}",
                    row.seq,
                    row.kind,
                    kind.name()
                ),
            ));
        }
        let (task_id, worker_id, policy, pool) =
            match (row.stream.as_str(), row.stream_id.as_deref()) {
                ("task", id) => (
                    id.map(|t| parse_id::<TaskId>(T, t)).transpose()?,
                    None,
                    None,
                    None,
                ),
                ("worker", Some(id)) => (None, Some(WorkerId(id.to_owned())), None, None),
                ("policy", Some(id)) => (None, None, Some(id.to_owned()), None),
                ("pool", Some(id)) => (None, None, None, Some(id.to_owned())),
                (stream, _) => {
                    return Err(StoreError::corrupt(
                        T,
                        format!(
                            "seq {}: stream {stream:?} with id {:?}",
                            row.seq, row.stream_id
                        ),
                    ));
                }
            };
        Ok(Event {
            seq: row.seq,
            id: parse_id::<Ulid>(T, &row.id)?,
            task_id,
            worker_id,
            policy,
            pool,
            version: row.version.map(|v| version_from_db(T, v)).transpose()?,
            at: OffsetDateTime::parse(&row.at, &Rfc3339)
                .map_err(|e| StoreError::corrupt(T, format!("at {:?}: {e}", row.at)))?,
            actor: from_json(T, "actor", &row.actor)?,
            schema: u16::try_from(row.schema)
                .map_err(|_| StoreError::corrupt(T, format!("schema {}", row.schema)))?,
            kind,
        })
    }
}

impl LeaseRow {
    pub fn decode(self) -> Result<(TaskId, LiveLease), StoreError> {
        const T: &str = "leases";
        Ok((
            parse_id(T, &self.task_id)?,
            LiveLease {
                lease: parse_id::<LeaseId>(T, &self.lease_id)?,
                worker: WorkerId(self.worker_id),
                expires_at: time_from_ns(self.expires_at_ns)?,
                last_heartbeat: self.last_heartbeat_ns.map(time_from_ns).transpose()?,
            },
        ))
    }
}

/// One row of `workers`, column for column.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct WorkerRow {
    pub id: String,
    pub kind: String,
    pub owner: String,
    pub capabilities: String,
    pub version: String,
    pub status: String,
    pub revision: i64,
    pub labels: String,
}

impl From<&Worker> for WorkerRow {
    fn from(worker: &Worker) -> Self {
        WorkerRow {
            id: worker.id.to_string(),
            kind: worker.kind.as_str().to_owned(),
            owner: worker.owner.clone(),
            capabilities: json(&worker.capabilities),
            version: worker.version.clone(),
            status: worker.status.as_str().to_owned(),
            revision: version_to_db(worker.revision),
            labels: json(&worker.labels),
        }
    }
}

impl TryFrom<WorkerRow> for Worker {
    type Error = StoreError;

    fn try_from(row: WorkerRow) -> Result<Self, StoreError> {
        const T: &str = "workers";
        let status = match row.status.as_str() {
            "active" => WorkerStatus::Active,
            "disabled" => WorkerStatus::Disabled,
            other => return Err(StoreError::corrupt(T, format!("status {other:?}"))),
        };
        let kind = WorkerKind::ALL
            .into_iter()
            .find(|k| k.as_str() == row.kind)
            .ok_or_else(|| StoreError::corrupt(T, format!("kind {:?}", row.kind)))?;
        Ok(Worker {
            capabilities: from_json(T, "capabilities", &row.capabilities)?,
            labels: from_json(T, "labels", &row.labels)?,
            id: WorkerId(row.id),
            kind,
            owner: row.owner,
            version: row.version,
            status,
            revision: version_from_db(T, row.revision)?,
        })
    }
}

/// One live row of `tokens`.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct TokenRow {
    pub id: String,
    pub role: String,
    pub worker_id: Option<String>,
}

/// One row of `policies`, column for column.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct PolicyRow {
    pub task_type: String,
    pub autonomy: String,
    pub policy: String,
    pub revision: i64,
}

/// One row of `pools`, column for column (week 7).
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct PoolRow {
    pub name: String,
    pub pool: String,
    pub revision: i64,
}

impl From<&PoolRecord> for PoolRow {
    fn from(record: &PoolRecord) -> Self {
        PoolRow {
            name: record.name.clone(),
            pool: json(&record.pool),
            revision: version_to_db(record.revision),
        }
    }
}

impl TryFrom<PoolRow> for PoolRecord {
    type Error = StoreError;

    fn try_from(row: PoolRow) -> Result<Self, StoreError> {
        const T: &str = "pools";
        Ok(PoolRecord {
            pool: from_json(T, "pool", &row.pool)?,
            name: row.name,
            revision: version_from_db(T, row.revision)?,
        })
    }
}

fn autonomy_text(autonomy: Autonomy) -> String {
    match serde_json::to_value(autonomy) {
        Ok(serde_json::Value::String(text)) => text,
        _ => unreachable!("a rung serialises to its name"),
    }
}

impl From<&PolicyRecord> for PolicyRow {
    fn from(record: &PolicyRecord) -> Self {
        PolicyRow {
            task_type: record.task_type.clone(),
            autonomy: autonomy_text(record.autonomy),
            policy: json(&record.policy),
            revision: version_to_db(record.revision),
        }
    }
}

impl TryFrom<PolicyRow> for PolicyRecord {
    type Error = StoreError;

    fn try_from(row: PolicyRow) -> Result<Self, StoreError> {
        const T: &str = "policies";
        Ok(PolicyRecord {
            autonomy: serde_json::from_value(serde_json::Value::String(row.autonomy.clone()))
                .map_err(|_| StoreError::corrupt(T, format!("autonomy {:?}", row.autonomy)))?,
            policy: from_json(T, "policy", &row.policy)?,
            task_type: row.task_type,
            revision: version_from_db(T, row.revision)?,
        })
    }
}
