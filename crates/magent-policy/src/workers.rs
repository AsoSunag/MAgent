use std::collections::HashSet;
use std::path::{Path, PathBuf};

use magent_core::Worker;
use serde::Deserialize;

/// Why the workers fixture failed to load.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}: {reason}", file.display())]
pub struct WorkersError {
    pub file: PathBuf,
    pub reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkersFile {
    workers: Vec<Worker>,
}

/// Read the dev workers fixture (`fixtures/workers.dev.yaml`) that seeds the
/// workers table until D5 adds the registry.
pub fn load_workers(file: impl AsRef<Path>) -> Result<Vec<Worker>, WorkersError> {
    let file = file.as_ref();
    let fail = |reason: String| WorkersError {
        file: file.to_owned(),
        reason,
    };
    let text = std::fs::read_to_string(file).map_err(|e| fail(e.to_string()))?;
    parse_workers(&text).map_err(fail)
}

/// Parse and check the workers fixture's text: ids unique and not empty.
pub fn parse_workers(text: &str) -> Result<Vec<Worker>, String> {
    let parsed: WorkersFile = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
    let mut seen = HashSet::new();
    for worker in &parsed.workers {
        if worker.id.as_str().trim().is_empty() {
            return Err("workers: a worker id is empty".to_owned());
        }
        if !seen.insert(worker.id.as_str()) {
            return Err(format!("workers: {} is listed twice", worker.id));
        }
    }
    Ok(parsed.workers)
}
