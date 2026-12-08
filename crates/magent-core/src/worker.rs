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
}

impl WorkerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            WorkerKind::Agent => "agent",
            WorkerKind::Human => "human",
            WorkerKind::Copilot => "copilot",
            WorkerKind::Connector => "connector",
        }
    }

    pub const ALL: [WorkerKind; 4] = [
        WorkerKind::Agent,
        WorkerKind::Human,
        WorkerKind::Copilot,
        WorkerKind::Connector,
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
}

/// The projection of one registered worker: the fold of its events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worker {
    pub id: WorkerId,
    pub kind: WorkerKind,
    pub owner: String,
    pub capabilities: Vec<String>,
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
    /// two workers of the same person are the same creator. A connector acts
    /// under its worker id.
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
        }
    }
}
