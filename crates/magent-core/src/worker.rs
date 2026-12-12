use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::ids::WorkerId;

/// What sits behind a worker, and so which actor its token acts as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerKind {
    /// A program that claims and submits on its own.
    Agent,
    /// A person working from the CLI.
    Human,
    /// A person working with an assistant at their side, such as Claude Code.
    /// Acts as a human: the person is answerable for what it submits.
    Copilot,
    /// An intake from another system, such as GitHub Issues. Creates and
    /// comments on tasks; never claims.
    Connector,
    /// The autoscaler (week 7, design decision 19). Its capabilities name
    /// the pools it may scale, not task types: it starts and stops their
    /// slots and reads demand, and does nothing else.
    Scaler,
}

impl WorkerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            WorkerKind::Agent => "agent",
            WorkerKind::Human => "human",
            WorkerKind::Copilot => "copilot",
            WorkerKind::Connector => "connector",
            WorkerKind::Scaler => "scaler",
        }
    }

    pub const ALL: [WorkerKind; 5] = [
        WorkerKind::Agent,
        WorkerKind::Human,
        WorkerKind::Copilot,
        WorkerKind::Connector,
        WorkerKind::Scaler,
    ];
}

/// A worker as it is registered: the payload of `worker_registered`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewWorker {
    pub id: WorkerId,
    pub kind: WorkerKind,
    /// The person or team answerable for it. For a human or copilot worker,
    /// the person it acts as.
    pub owner: String,
    /// The task types it can work on. A claim needs the type here and the
    /// worker in the type's policy: checked both ways.
    pub capabilities: Vec<String>,
    pub version: String,
    /// Facts about the worker that tasks can require (week 7, design
    /// decision 18): `gpu=true`, `net=internal`. Set by an admin, never by
    /// the worker. Absent from registrations before week 7.
    #[serde(default, skip_serializing_if = "Labels::is_empty")]
    pub labels: Labels,
}

/// A worker's labels: `key=value` pairs, one value per key, kept in key
/// order so the same labels always serialize the same way.
pub type Labels = BTreeMap<String, String>;

/// The longest label key or value.
pub const MAX_LABEL_LEN: usize = 63;

/// The most labels one worker may carry.
pub const MAX_LABELS: usize = 32;

/// Check a set of labels: at most [`MAX_LABELS`], each key 1 to
/// [`MAX_LABEL_LEN`] letters, digits, `.`, `_`, `-` or `/`, starting and
/// ending with a letter or digit, and each value 1 to [`MAX_LABEL_LEN`]
/// letters, digits, `.`, `_` or `-`. The answer names the first bad label.
pub fn check_labels(labels: &Labels) -> Result<(), String> {
    if labels.len() > MAX_LABELS {
        return Err(format!("a worker has at most {MAX_LABELS} labels"));
    }
    for (key, value) in labels {
        check_label_key(key)?;
        check_label_value(key, value)?;
    }
    Ok(())
}

/// A label value: 1 to [`MAX_LABEL_LEN`] letters, digits, `.`, `_` or `-`.
pub(crate) fn check_label_value(key: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > MAX_LABEL_LEN
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!(
            "label {key}: a value is 1 to {MAX_LABEL_LEN} letters, digits, dots, dashes or underscores"
        ));
    }
    Ok(())
}

pub(crate) fn check_label_key(key: &str) -> Result<(), String> {
    let edge = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    if key.len() > MAX_LABEL_LEN
        || !edge(key.chars().next())
        || !edge(key.chars().last())
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
    {
        return Err(format!(
            "label key {key:?}: 1 to {MAX_LABEL_LEN} letters, digits, dots, dashes, underscores \
             or slashes, starting and ending with a letter or digit"
        ));
    }
    Ok(())
}

/// Parse `key=value` into a label, as `--label` takes it. The pair is
/// checked as [`check_labels`] checks it.
pub fn parse_label(raw: &str) -> Result<(String, String), String> {
    let (key, value) = raw
        .split_once('=')
        .ok_or_else(|| format!("label {raw:?} is not key=value"))?;
    let (key, value) = (key.trim().to_owned(), value.trim().to_owned());
    check_labels(&Labels::from([(key.clone(), value.clone())]))?;
    Ok((key, value))
}

/// The projection of one registered worker: the fold of its events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worker {
    pub id: WorkerId,
    pub kind: WorkerKind,
    pub owner: String,
    pub capabilities: Vec<String>,
    /// Set by an admin (week 7); empty for a worker that has none.
    #[serde(default)]
    pub labels: Labels,
    /// The worker's own software version, as it last reported it.
    pub version: String,
    pub status: WorkerStatus,
    /// Number of events in the worker's stream; the first is revision 1.
    /// Named apart from `version`, which is the software's.
    pub revision: u64,
}

/// Whether a worker may take work.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerStatus {
    #[default]
    Active,
    /// Registered but refused every claim and lease command.
    Disabled,
}

impl WorkerStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            WorkerStatus::Active => "active",
            WorkerStatus::Disabled => "disabled",
        }
    }
}

impl Worker {
    pub fn can_do(&self, task_type: &str) -> bool {
        self.capabilities.iter().any(|c| c == task_type)
    }

    /// The actor this worker's token acts as.
    ///
    /// An agent acts as itself at its registered version. A human or
    /// copilot acts as the person who owns it, with the worker attached, so
    /// two workers of the same person are the same creator. A connector and
    /// a scaler act under their worker id.
    pub fn actor(&self) -> Actor {
        match self.kind {
            WorkerKind::Agent => Actor::Agent {
                worker: self.id.clone(),
                version: self.version.clone(),
            },
            WorkerKind::Human | WorkerKind::Copilot => Actor::Human {
                id: self.owner.clone(),
                worker: Some(self.id.clone()),
            },
            WorkerKind::Connector => Actor::Connector {
                name: self.id.to_string(),
            },
            WorkerKind::Scaler => Actor::Scaler {
                name: self.id.to_string(),
            },
        }
    }
}
