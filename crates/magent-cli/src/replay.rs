//! `board replay`: check the projection against the log, or rebuild it.
//!
//! This opens the database directly rather than going through the API: it
//! is an operator's tool for the machine the board runs on. Both modes are
//! safe while the server runs: the check reads the log and the table in one
//! transaction, and the rebuild holds the write lock.

use std::process::ExitCode;

use anyhow::{Context, bail};
use magent_store::Store;

use crate::args::ReplayArgs;

pub async fn replay(args: ReplayArgs) -> anyhow::Result<ExitCode> {
    // Opening a missing file would create an empty board that checks clean.
    if !args.db.is_file() {
        bail!("{}: no such database", args.db.display());
    }
    let store = Store::open(&args.db)
        .await
        .with_context(|| format!("{}: could not open", args.db.display()))?;
    let code = if args.check {
        let diff = store.check_projection().await?;
        if diff.is_empty() {
            let tasks = store.replay().await?.len();
            println!("ok: the tasks table matches the event log ({tasks} tasks)");
            ExitCode::SUCCESS
        } else {
            for (what, ids) in [
                ("missing (in the log, not the table)", &diff.missing),
                ("extra (in the table, not the log)", &diff.extra),
                ("changed (differs from the log)", &diff.changed),
            ] {
                for id in ids {
                    println!("{what}: {id}");
                }
            }
            eprintln!("error: the tasks table does not match the event log");
            ExitCode::FAILURE
        }
    } else {
        let tasks = store.rebuild_projection().await?;
        println!("rebuilt the tasks table from the event log ({tasks} tasks)");
        ExitCode::SUCCESS
    };
    store.close().await;
    Ok(code)
}
