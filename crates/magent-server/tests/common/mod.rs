//! Test helpers shared by the server tests: workers come in the way they do
//! on a real board, registered through the registry with the admin's
//! rights, and each registration's token is kept for the test.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use magent_core::{Command, NewWorker, WorkerId, WorkerKind};
use magent_server::{App, Outcome, Principal};

pub const TYPE: &str = "release-notes.draft";
pub const AGENT: &str = "release-notes-agent";
pub const HUMAN: &str = "gautier";
pub const CONNECTOR: &str = "github";

pub fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

pub fn new_worker(id: &str, kind: WorkerKind, capabilities: &[&str]) -> NewWorker {
    NewWorker {
        labels: Default::default(),
        id: WorkerId::from(id),
        kind,
        owner: HUMAN.to_owned(),
        capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
        version: "0.1.0".to_owned(),
    }
}

/// Register a worker as the admin; returns the token it was issued.
pub async fn register(app: &App, new: NewWorker) -> String {
    let id = new.id.clone();
    match app
        .handle_as(Principal::admin(), Command::RegisterWorker(new))
        .await
        .expect("register runs")
    {
        Outcome::WorkerAccepted {
            token: Some(token), ..
        } => token,
        other => panic!("registering {id} was not accepted: {other:?}"),
    }
}

/// The tokens of the three workers most tests use.
#[derive(Debug, Clone)]
pub struct Tokens {
    /// The release notes agent, the only worker the repo policy lets claim.
    pub agent: String,
    /// A person at the CLI: acts as the human `gautier` through the record.
    pub human: String,
    /// The GitHub connector.
    pub connector: String,
}

/// Register the release notes agent, a person and a connector.
pub async fn register_workers(app: &App) -> Tokens {
    Tokens {
        agent: register(app, new_worker(AGENT, WorkerKind::Agent, &[TYPE])).await,
        human: register(app, new_worker(HUMAN, WorkerKind::Human, &[])).await,
        connector: register(app, new_worker(CONNECTOR, WorkerKind::Connector, &[])).await,
    }
}
