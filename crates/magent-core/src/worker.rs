use serde::{Deserialize, Serialize};

use crate::ids::WorkerId;

/// A registered worker, as the workers table holds it. Until D5 adds the
/// registry, the server seeds these from `fixtures/workers.dev.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Worker {
    pub id: WorkerId,
    /// What runs it, such as `agent` or `script`. Free text until D5.
    pub kind: String,
    /// The person or team answerable for it.
    pub owner: String,
    /// The task types it can work on. A claim needs the type here and the
    /// worker in the type's policy: checked both ways.
    pub capabilities: Vec<String>,
    pub version: String,
    #[serde(default)]
    pub status: WorkerStatus,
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
}
