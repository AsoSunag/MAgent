//! `board policy export` (week 6, design decision 16): the policies the
//! board's event log holds, written back as policy files for git.
//!
//! Since week 6 the log is the policy: the files in `policies/` seed a new
//! board, and a rung changed on the board is an event, not an edit. Export
//! keeps git's copy in step. Like `board metrics`, it opens the database
//! read-only and never migrates it, so it runs beside the server.

use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, bail};
use magent_policy::Policy;
use magent_store::Store;

use crate::args::{PolicyArgs, PolicyCommand, PolicyExportArgs};

pub async fn policy(args: PolicyArgs) -> anyhow::Result<ExitCode> {
    match args.command {
        PolicyCommand::Export(args) => export(args).await,
        PolicyCommand::Create(args) => crate::client::policy_create(args).await,
        PolicyCommand::Rung(args) => crate::client::policy_rung(args).await,
        PolicyCommand::MaxConcurrent(args) => crate::client::policy_max_concurrent(args).await,
    }
}

async fn export(args: PolicyExportArgs) -> anyhow::Result<ExitCode> {
    // Opening a missing file would create an empty board with no policies.
    if !args.db.is_file() {
        bail!("{}: no such database", args.db.display());
    }
    let store = Store::open_read_only(&args.db)
        .await
        .with_context(|| format!("{}: could not open", args.db.display()))?;
    let records = store.policies().await;
    store.close().await;
    let mut records = records?;
    if let Some(only) = &args.task_type {
        records.retain(|r| &r.task_type == only);
        if records.is_empty() {
            bail!("the board has no task type {only}");
        }
    }
    let mut files = Vec::with_capacity(records.len());
    for record in &records {
        let policy = Policy::from_value(&record.policy)
            .map_err(|reason| anyhow::anyhow!("policy {}: {reason}", record.task_type))?;
        files.push((record.task_type.as_str(), policy.to_yaml()));
    }
    if args.dir == Path::new("-") {
        for (n, (_, yaml)) in files.iter().enumerate() {
            if n > 0 {
                println!("---");
            }
            print!("{yaml}");
        }
        return Ok(ExitCode::SUCCESS);
    }
    std::fs::create_dir_all(&args.dir)
        .with_context(|| format!("could not create {}", args.dir.display()))?;
    for (task_type, yaml) in &files {
        let path = args.dir.join(format!("{task_type}.yaml"));
        let before = std::fs::read_to_string(&path).ok();
        if before.as_deref() == Some(yaml.as_str()) {
            println!("unchanged {}", path.display());
            continue;
        }
        std::fs::write(&path, yaml)
            .with_context(|| format!("could not write {}", path.display()))?;
        println!(
            "{} {}",
            if before.is_some() { "wrote" } else { "created" },
            path.display()
        );
    }
    Ok(ExitCode::SUCCESS)
}
