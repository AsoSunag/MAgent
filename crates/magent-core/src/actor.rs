use serde::{Deserialize, Serialize};

use crate::ids::{TaskId, WorkerId};

/// The id of the person an admin token acts as. Reserved: no human or
/// copilot worker may have it as owner.
pub const ADMIN_ID: &str = "admin";

/// Who issued a command or wrote an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Actor {
    /// A person. `worker` is the human or copilot worker record they act
    /// through, when the request came with that worker's token; week 1
    /// events have none, and read back with `None` (schema 1 still).
    Human {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker: Option<WorkerId>,
    },
    Agent {
        worker: WorkerId,
        version: String,
    },
    Connector {
        name: String,
    },
    /// The autoscaler (week 7, design decision 19), under its worker id. It
    /// starts and stops its pools' slots and records each scale step; it
    /// never claims, submits, approves or creates a task.
    Scaler {
        name: String,
    },
    Pipeline {
        task: TaskId,
    },
    System,
}

/// The kind of an [`Actor`], as policies name it (`kinds: [human, agent]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    Human,
    Agent,
    Connector,
    Scaler,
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
            ActorKind::Scaler => "scaler",
            ActorKind::Pipeline => "pipeline",
            ActorKind::System => "system",
        }
    }
}

impl Actor {
    /// A person acting with no worker record behind them.
    pub fn human(id: impl Into<String>) -> Self {
        Actor::Human {
            id: id.into(),
            worker: None,
        }
    }

    pub fn kind(&self) -> ActorKind {
        match self {
            Actor::Human { .. } => ActorKind::Human,
            Actor::Agent { .. } => ActorKind::Agent,
            Actor::Connector { .. } => ActorKind::Connector,
            Actor::Scaler { .. } => ActorKind::Scaler,
            Actor::Pipeline { .. } => ActorKind::Pipeline,
            Actor::System => ActorKind::System,
        }
    }

    /// Whether two actors are the same principal, whatever they act through:
    /// a person by their id (any of their worker records), an agent by its
    /// worker (any version), the rest by their whole value. Change B uses
    /// it to recognise a task's creator.
    pub fn same_principal(&self, other: &Actor) -> bool {
        match (self, other) {
            (Actor::Human { id: a, .. }, Actor::Human { id: b, .. }) => a == b,
            (Actor::Agent { worker: a, .. }, Actor::Agent { worker: b, .. }) => a == b,
            (a, b) => a == b,
        }
    }

    /// The worker record behind the actor: an agent's own, or the human or
    /// copilot worker a person acts through. `None` for every other actor.
    pub fn worker(&self) -> Option<&WorkerId> {
        match self {
            Actor::Agent { worker, .. } => Some(worker),
            Actor::Human { worker, .. } => worker.as_ref(),
            _ => None,
        }
    }
}
