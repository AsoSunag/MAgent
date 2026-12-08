//! Human-readable output. `--json` skips all of this and prints the API's
//! answer as it came.

use magent_core::{Actor, Event, EventKind, Task};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use magent_core::{LeaseId, TaskId, WorkerId};

/// The body of an accepted command, as the API sends it.
#[derive(Debug, Deserialize, Serialize)]
pub struct CommandReply {
    pub task: Option<Task>,
    pub events: Vec<Event>,
    /// After a claim or a heartbeat.
    #[serde(default)]
    pub lease: Option<Lease>,
}

/// A live lease, as a claim or a heartbeat reports it.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Lease {
    pub id: LeaseId,
    pub task: TaskId,
    pub worker: WorkerId,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option", default)]
    pub last_heartbeat: Option<OffsetDateTime>,
}

pub fn time(at: OffsetDateTime) -> String {
    at.format(&Rfc3339).unwrap_or_else(|_| at.to_string())
}

pub fn actor(actor: &Actor) -> String {
    match actor {
        Actor::Human { id, .. } => format!("human:{id}"),
        Actor::Agent { worker, version } => format!("agent:{worker}@{version}"),
        Actor::Connector { name } => format!("connector:{name}"),
        Actor::Pipeline { task } => format!("pipeline:{task}"),
        Actor::System => "system".to_owned(),
    }
}

/// One line per task: id, state, version, type, title.
pub fn task_line(task: &Task) -> String {
    format!(
        "{}  {:<17}  v{:<3}  {}  {}",
        task.id,
        task.state.as_str(),
        task.version,
        task.task_type,
        task.title
    )
}

pub fn task_table(tasks: &[Task]) -> String {
    let mut out = format!(
        "{:<26}  {:<17}  {:<4}  {:>8}  {}  {}\n",
        "ID", "STATE", "VER", "PRIORITY", "TYPE", "TITLE"
    );
    for task in tasks {
        out.push_str(&format!(
            "{}  {:<17}  {:<4}  {:>8}  {}  {}\n",
            task.id,
            task.state.as_str(),
            task.version,
            task.priority,
            task.task_type,
            task.title
        ));
    }
    out
}

pub fn task_details(task: &Task) -> String {
    let deps = task
        .deps
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let rows = [
        ("id", task.id.to_string()),
        ("type", task.task_type.clone()),
        ("title", task.title.clone()),
        ("state", task.state.to_string()),
        ("version", task.version.to_string()),
        ("priority", task.priority.to_string()),
        ("inputs", task.inputs.to_string()),
        ("deps", if deps.is_empty() { "-".into() } else { deps }),
        ("parent", opt(task.parent.map(|p| p.to_string()))),
        ("holder", opt(task.holder.as_ref().map(ToString::to_string))),
        ("created_by", actor(&task.created_by)),
        ("source", task.source.system.clone()),
        ("idempotency_key", opt(task.idempotency_key.clone())),
    ];
    rows.iter().map(|(k, v)| format!("{k:<16} {v}\n")).collect()
}

fn opt(value: Option<String>) -> String {
    value.unwrap_or_else(|| "-".to_owned())
}

/// One line per event: version, time, actor, kind and what matters in it.
pub fn event_line(event: &Event) -> String {
    let version = event
        .version
        .map_or_else(|| "-".to_owned(), |v| format!("v{v}"));
    let detail = match &event.kind {
        EventKind::TaskCreated { state, .. } => format!("as {state}"),
        EventKind::TaskUpdated { patch } => serde_json::to_string(patch).unwrap_or_default(),
        EventKind::TaskCancelled { reason } => opt(reason.clone()),
        EventKind::CommentAdded { body } => body.clone(),
        EventKind::TaskClaimed {
            worker,
            lease,
            expires_at,
        } => format!("by {worker}, lease {lease} until {}", time(*expires_at)),
        EventKind::TaskStarted { lease }
        | EventKind::LeaseReleased { lease }
        | EventKind::LeaseExpired { lease, .. } => format!("lease {lease}"),
        EventKind::ResultSubmitted { autonomy, .. } => format!("at {autonomy:?}"),
        // Day 2's `board worker show` prints worker streams; these lines
        // are ready for it.
        EventKind::WorkerRegistered { worker } => format!(
            "{} {} for {}, can {}",
            worker.kind.as_str(),
            worker.id,
            worker.owner,
            worker.capabilities.join(", ")
        ),
        EventKind::WorkerCapabilitiesChanged { capabilities } => {
            format!("can {}", capabilities.join(", "))
        }
        EventKind::WorkerDisabled { reason } => opt(reason.clone()),
        EventKind::WorkerEnabled => String::new(),
        EventKind::WorkerVersionChanged { from, to } => format!("{from} -> {to}"),
        EventKind::WorkerTokenRotated { token } => format!("token {token}"),
        EventKind::CommandRejected { rule, reason, .. } => format!("{rule}: {reason}"),
    };
    format!(
        "{:<5} {}  {}  {}  {}",
        version,
        time(event.at),
        actor(&event.actor),
        event.kind.name(),
        detail
    )
}

pub fn lease_line(lease: &Lease) -> String {
    format!(
        "lease {}  task {}  worker {}  expires {}",
        lease.id,
        lease.task,
        lease.worker,
        time(lease.expires_at)
    )
}
