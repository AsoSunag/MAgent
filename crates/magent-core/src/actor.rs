use serde::{Deserialize, Serialize};

use crate::ids::{TaskId, WorkerId};

/// Who issued a command or wrote an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Actor {
    Human { id: String },
    Agent { worker: WorkerId, version: String },
    Connector { name: String },
    Pipeline { task: TaskId },
    System,
}

/// The kind of an [`Actor`], as policies name it (`kinds: [human, agent]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    Human,
    Agent,
    Connector,
    Pipeline,
    System,
}

impl ActorKind {
    /// The name policies use, as in `kinds: [human, agent]`.
    pub fn as_str(self) -> &'static str {
        match self {
            ActorKind::Human => "human",
            ActorKind::Agent => "agent",
            ActorKind::Connector => "connector",
            ActorKind::Pipeline => "pipeline",
            ActorKind::System => "system",
        }
    }
}

impl Actor {
    pub fn kind(&self) -> ActorKind {
        match self {
            Actor::Human { .. } => ActorKind::Human,
            Actor::Agent { .. } => ActorKind::Agent,
            Actor::Connector { .. } => ActorKind::Connector,
            Actor::Pipeline { .. } => ActorKind::Pipeline,
            Actor::System => ActorKind::System,
        }
    }

    /// The worker behind an agent actor; `None` for every other kind.
    pub fn worker(&self) -> Option<&WorkerId> {
        match self {
            Actor::Agent { worker, .. } => Some(worker),
            _ => None,
        }
    }
}
