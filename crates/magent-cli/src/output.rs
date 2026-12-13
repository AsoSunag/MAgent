//! Human-readable output. `--json` skips all of this and prints the API's
//! answer as it came.

use magent_core::{Actor, Event, EventKind, Labels, Task, Worker};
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
    /// After a person's claim: the claim's transcript upload token.
    #[serde(default)]
    pub upload: Option<UploadToken>,
    /// What the command set off in other tasks: a pipeline run's children,
    /// cancels below a cancelled run, `task_unblocked` (week 3).
    #[serde(default)]
    pub cascade: Vec<Event>,
}

/// The transcript upload token of a person's claim (D8).
#[derive(Debug, Deserialize, Serialize)]
pub struct UploadToken {
    pub token: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

/// An uploaded transcript, as `GET /leases/{id}/transcripts` lists it.
#[derive(Debug, Deserialize, Serialize)]
pub struct TranscriptView {
    pub id: magent_core::TranscriptId,
    pub session: String,
    pub bytes: u64,
    pub redactions: u64,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub attached_at: Option<OffsetDateTime>,
}

/// The body of an accepted registry command.
#[derive(Debug, Deserialize, Serialize)]
pub struct WorkerReply {
    pub worker: Worker,
    pub events: Vec<Event>,
    /// After a disable: the leases it released.
    #[serde(default)]
    pub released: Vec<Event>,
    /// After a register or a rotate: the new token, shown this once.
    #[serde(default)]
    pub token: Option<String>,
}

/// One worker and its stream, as `GET /workers/{id}` answers.
#[derive(Debug, Deserialize, Serialize)]
pub struct WorkerView {
    pub worker: Worker,
    pub events: Vec<Event>,
}

/// What a token may do next, as `GET /inbox` answers.
#[derive(Debug, Deserialize, Serialize)]
pub struct InboxView {
    pub worker: Option<Worker>,
    pub claim: Vec<Task>,
    pub review: Vec<Task>,
}

/// The inbox: tasks to claim, then results to review, newest first.
pub fn inbox(inbox: &InboxView) -> String {
    let mut out = String::new();
    if let Some(worker) = &inbox.worker {
        out.push_str(&format!(
            "as {} {} for {}
",
            worker.kind.as_str(),
            worker.id,
            worker.owner
        ));
    }
    let section = |out: &mut String, title: &str, tasks: &[Task], empty: &str| {
        out.push_str(&format!(
            "{title} ({})
",
            tasks.len()
        ));
        if tasks.is_empty() {
            out.push_str(&format!(
                "  {empty}
"
            ));
        }
        for task in tasks {
            out.push_str(&format!(
                "  {}
",
                task_line(task)
            ));
            if let Some(submission) = &task.submission {
                out.push_str(&format!(
                    "      submitted by {} through {}{}
",
                    actor(&submission.by),
                    submission.worker,
                    version_suffix(submission.worker_version.as_deref())
                ));
            }
            if let Some(feedback) = &task.feedback {
                out.push_str(&format!(
                    "      feedback: {feedback}
"
                ));
            }
        }
    };
    section(&mut out, "to claim", &inbox.claim, "nothing to claim");
    section(&mut out, "to review", &inbox.review, "nothing to review");
    out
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
        Actor::Scaler { name } => format!("scaler:{name}"),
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
        (
            "submitted_by",
            opt(task.submission.as_ref().map(|s| {
                format!(
                    "{} through {}{}",
                    actor(&s.by),
                    s.worker,
                    version_suffix(s.worker_version.as_deref())
                )
            })),
        ),
        // The latest reviewer's word, for the next attempt.
        ("feedback", opt(task.feedback.clone())),
    ];
    let mut out: String = rows.iter().map(|(k, v)| format!("{k:<16} {v}\n")).collect();
    // Week 7: what the claiming worker's labels must meet, when anything.
    if !task.requires.is_empty() {
        out.push_str(&format!("{:<16} {}\n", "requires", task.requires));
    }
    out
}

fn opt(value: Option<String>) -> String {
    value.unwrap_or_else(|| "-".to_owned())
}

/// " at 1.4.0" when the worker reported a version.
fn version_suffix(version: Option<&str>) -> String {
    version.map(|v| format!(" at {v}")).unwrap_or_default()
}

/// A run and the tasks below it, one line each, indented by depth:
/// state, type, the step name for a pipeline child, and the id (T2.5).
/// `tasks` is every task on the board; the tree starts at `root`.
pub fn task_tree(root: &Task, tasks: &[Task]) -> String {
    fn line(out: &mut String, task: &Task, depth: usize, tasks: &[Task]) {
        let step = match (task.parent, &task.idempotency_key) {
            (Some(parent), Some(key)) => key
                .strip_prefix(&format!("{parent}:"))
                .map(|s| format!(" [{s}]"))
                .unwrap_or_default(),
            _ => String::new(),
        };
        let deps = if task.deps.is_empty() {
            String::new()
        } else {
            format!("  (deps {})", task.deps.len())
        };
        out.push_str(&format!(
            "{}{:<17}  {}{step}  {}{deps}\n",
            "  ".repeat(depth),
            task.state.as_str(),
            task.task_type,
            task.id,
        ));
        for child in tasks.iter().filter(|t| t.parent == Some(task.id)) {
            line(out, child, depth + 1, tasks);
        }
    }
    let mut out = String::new();
    line(&mut out, root, 0, tasks);
    out
}

/// One line per event: version, time, actor, kind and what matters in it.
pub fn event_line(event: &Event) -> String {
    let version = event
        .version
        .map_or_else(|| "-".to_owned(), |v| format!("v{v}"));
    let detail = match &event.kind {
        EventKind::TaskCreated { state, task } => match task.parent {
            Some(parent) => format!("as {state}, child of {parent}"),
            None => format!("as {state}"),
        },
        EventKind::TaskUpdated { patch } => serde_json::to_string(patch).unwrap_or_default(),
        EventKind::TaskCancelled {
            reason,
            lease: Some(lease),
        } => format!("{}, ended lease {lease}", opt(reason.clone())),
        EventKind::TaskCancelled { reason, .. } => opt(reason.clone()),
        EventKind::CommentAdded { body } => body.clone(),
        EventKind::TaskUnblocked => "deps done".to_owned(),
        EventKind::TaskClaimed {
            worker,
            lease,
            expires_at,
            worker_version,
            copilot,
        } => format!(
            "by {worker}{}{}, lease {lease} until {}",
            version_suffix(worker_version.as_deref()),
            copilot
                .as_ref()
                .map(|person| format!(" as {person}'s copilot"))
                .unwrap_or_default(),
            time(*expires_at)
        ),
        EventKind::CopilotRequested => "any matching worker, as a copilot".to_owned(),
        EventKind::CopilotRequestCancelled { reason } => opt(reason.clone()),
        EventKind::LeaseReleased {
            lease,
            reason: Some(reason),
        } => format!("lease {lease} ({reason})"),
        EventKind::TaskStarted { lease }
        | EventKind::LeaseReleased { lease, .. }
        | EventKind::LeaseExpired { lease, .. } => format!("lease {lease}"),
        EventKind::ResultSubmitted {
            autonomy,
            worker_version,
            review,
            ..
        } => format!(
            "at {autonomy:?}{}{}",
            version_suffix(worker_version.as_deref()),
            if *review { ", held for review" } else { "" }
        ),
        EventKind::ResultApplied { worker_version } => format!(
            "result{} applied without review",
            version_suffix(worker_version.as_deref())
        ),
        EventKind::TranscriptExpired {
            transcript,
            retain_days,
            ..
        } => format!("transcript {transcript} deleted after {retain_days} days"),
        EventKind::TranscriptAttached {
            session,
            bytes,
            redactions,
            ..
        } => format!("session {session} ({bytes} bytes, {redactions} redacted)"),
        EventKind::ResultApproved { worker_version } => {
            format!("result{}", version_suffix(worker_version.as_deref()))
        }
        EventKind::ResultRejected {
            feedback,
            worker_version,
        } => format!(
            "result{}: {feedback}",
            version_suffix(worker_version.as_deref())
        ),
        EventKind::WorkerRegistered { worker } => {
            let mut line = format!(
                "{} {} for {}, can {}",
                worker.kind.as_str(),
                worker.id,
                worker.owner,
                worker.capabilities.join(", ")
            );
            if !worker.labels.is_empty() {
                line.push_str(&format!(", labels {}", labels(&worker.labels)));
            }
            line
        }
        EventKind::WorkerCapabilitiesChanged { capabilities } => {
            format!("can {}", capabilities.join(", "))
        }
        EventKind::WorkerLabelsChanged { labels: l, reason } => {
            format!("labels {}: {reason}", labels(l))
        }
        EventKind::WorkerDisabled { reason } => opt(reason.clone()),
        EventKind::WorkerEnabled => String::new(),
        EventKind::PolicyCreated {
            policy,
            source,
            reason,
            channel,
        } => {
            let rung = policy
                .get("autonomy")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("?");
            match (source, reason, channel) {
                (Some(source), ..) => format!("at {rung}, from {source}"),
                (None, Some(reason), Some(channel)) => {
                    format!("at {rung} through {channel}: {reason}")
                }
                _ => format!("at {rung}"),
            }
        }
        EventKind::AutonomyChanged {
            from,
            to,
            reason,
            channel,
            ..
        } => format!("{from:?} to {to:?} through {channel}: {reason}"),
        EventKind::MaxConcurrentChanged {
            from,
            to,
            reason,
            channel,
        } => {
            let limit =
                |n: &Option<u32>| n.map_or_else(|| "no limit".to_owned(), |n| n.to_string());
            format!(
                "claims at once {} -> {} through {channel}: {reason}",
                limit(from),
                limit(to)
            )
        }
        EventKind::PoolCreated { source, .. } => match source {
            Some(source) => format!("from {source}"),
            None => String::new(),
        },
        EventKind::PoolChanged {
            reason, channel, ..
        } => format!("through {channel}: {reason}"),
        EventKind::PoolScaled {
            from,
            to,
            queued,
            wanted,
        } => format!("{from} -> {to} instances ({queued} queued, {wanted} wanted)"),
        EventKind::PoolCapped { limit, asked, size } => format!(
            "capped by {} at {size} ({asked} wanted)",
            crate::client::limit_words(limit)
        ),
        EventKind::PoolUncapped { limit } => {
            format!("no longer capped by {}", crate::client::limit_words(limit))
        }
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

/// One line per worker: id, status, kind, owner, version, capabilities,
/// and its labels when it has any.
pub fn worker_line(worker: &Worker) -> String {
    let mut line = format!(
        "{}  {}  {}  owner {}  at {}  can {}",
        worker.id,
        worker.status.as_str(),
        worker.kind.as_str(),
        worker.owner,
        worker.version,
        capabilities(&worker.capabilities)
    );
    if !worker.labels.is_empty() {
        line.push_str(&format!("  labels {}", labels(&worker.labels)));
    }
    line
}

/// `key=value` pairs in key order, comma-separated; `-` for none.
pub fn labels(labels: &Labels) -> String {
    if labels.is_empty() {
        "-".to_owned()
    } else {
        labels
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(",")
    }
}

fn capabilities(capabilities: &[String]) -> String {
    if capabilities.is_empty() {
        "-".to_owned()
    } else {
        capabilities.join(", ")
    }
}

pub fn worker_table(workers: &[Worker]) -> String {
    let mut out = format!(
        "{:<24}  {:<8}  {:<9}  {:<12}  {:<10}  {:<24}  {}\n",
        "ID", "STATUS", "KIND", "OWNER", "VERSION", "LABELS", "CAN"
    );
    for w in workers {
        out.push_str(&format!(
            "{:<24}  {:<8}  {:<9}  {:<12}  {:<10}  {:<24}  {}\n",
            w.id,
            w.status.as_str(),
            w.kind.as_str(),
            w.owner,
            w.version,
            labels(&w.labels),
            capabilities(&w.capabilities)
        ));
    }
    out
}

pub fn worker_details(view: &WorkerView) -> String {
    let w = &view.worker;
    let rows = [
        ("id", w.id.to_string()),
        ("kind", w.kind.as_str().to_owned()),
        ("owner", w.owner.clone()),
        ("status", w.status.as_str().to_owned()),
        ("version", w.version.clone()),
        ("can", capabilities(&w.capabilities)),
        ("labels", labels(&w.labels)),
        ("revision", w.revision.to_string()),
    ];
    let mut out: String = rows.iter().map(|(k, v)| format!("{k:<16} {v}\n")).collect();
    out.push_str("events\n");
    for event in &view.events {
        out.push_str("  ");
        out.push_str(&event_line(event));
        out.push('\n');
    }
    out
}

/// What a registry command did: the worker, any leases a disable released,
/// and a new token, which is printed once and never again.
pub fn worker_reply(verb: &str, reply: &WorkerReply) -> String {
    let mut out = format!("{verb} {}\n", worker_line(&reply.worker));
    for event in &reply.released {
        if let EventKind::LeaseReleased { lease, .. } = &event.kind {
            let task = event
                .task_id
                .map_or_else(|| "-".to_owned(), |t| t.to_string());
            out.push_str(&format!("released lease {lease} on task {task}\n"));
        }
    }
    if let Some(token) = &reply.token {
        out.push_str(&format!("token (shown once, keep it safe): {token}\n"));
    }
    out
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
