//! `board replay`: check the projections (tasks, workers and policies)
//! against the log, or rebuild them.
//!
//! This opens the database directly rather than going through the API: it
//! is an operator's tool for the machine the board runs on. Both modes are
//! safe while the server runs: the check reads the log and the table in one
//! transaction, and the rebuild holds the write lock. Neither migrates
//! (week 4, T1.3): the check opens the file read-only, the rebuild writes
//! the projection only, and a file whose schema is behind is refused,
//! naming `board serve` as the way to migrate it. Both read the log
//! through one cursor (T1.4).

use std::process::ExitCode;

use anyhow::{Context, bail};
use magent_store::Store;

use crate::args::ReplayArgs;

pub async fn replay(args: ReplayArgs) -> anyhow::Result<ExitCode> {
    // Opening a missing file would create an empty board that checks clean.
    if !args.db.is_file() {
        bail!("{}: no such database", args.db.display());
    }
    let store = if args.check {
        Store::open_read_only(&args.db).await
    } else {
        Store::open_current(&args.db).await
    }
    .with_context(|| format!("{}: could not open", args.db.display()))?;
    let code = if args.check {
        let diff = store.check_projection().await?;
        if diff.is_empty() {
            let tasks = store.replay().await?.len();
            let workers = store.replay_workers().await?.len();
            let policies = store.replay_policies().await?.len();
            let pools = store.replay_pools().await?.len();
            println!(
                "ok: the tasks, workers, policies and pools tables match the event log \
                 ({tasks} tasks, {workers} workers, {policies} policies, {pools} pools)"
            );
            ExitCode::SUCCESS
        } else {
            let ids = |ids: &[_]| ids.iter().map(ToString::to_string).collect::<Vec<_>>();
            let workers = |ids: &[magent_core::WorkerId]| {
                ids.iter()
                    .map(|id| format!("worker {id}"))
                    .collect::<Vec<_>>()
            };
            let policies = |types: &[String]| {
                types
                    .iter()
                    .map(|t| format!("policy {t}"))
                    .collect::<Vec<_>>()
            };
            let pools = |names: &[String]| {
                names
                    .iter()
                    .map(|n| format!("pool {n}"))
                    .collect::<Vec<_>>()
            };
            for (what, ids) in [
                ("missing (in the log, not the table)", ids(&diff.missing)),
                ("extra (in the table, not the log)", ids(&diff.extra)),
                ("changed (differs from the log)", ids(&diff.changed)),
                (
                    "missing (in the log, not the table)",
                    workers(&diff.missing_workers),
                ),
                (
                    "extra (in the table, not the log)",
                    workers(&diff.extra_workers),
                ),
                (
                    "changed (differs from the log)",
                    workers(&diff.changed_workers),
                ),
                (
                    "missing (in the log, not the table)",
                    policies(&diff.missing_policies),
                ),
                (
                    "extra (in the table, not the log)",
                    policies(&diff.extra_policies),
                ),
                (
                    "changed (differs from the log)",
                    policies(&diff.changed_policies),
                ),
                (
                    "missing (in the log, not the table)",
                    pools(&diff.missing_pools),
                ),
                (
                    "extra (in the table, not the log)",
                    pools(&diff.extra_pools),
                ),
                ("changed (differs from the log)", pools(&diff.changed_pools)),
            ] {
                for id in ids {
                    println!("{what}: {id}");
                }
            }
            eprintln!("error: the projection does not match the event log");
            ExitCode::FAILURE
        }
    } else {
        let rebuilt = store.rebuild_projection().await?;
        println!(
            "rebuilt the tasks, workers, policies and pools tables from the event log \
             ({} tasks, {} workers, {} policies, {} pools)",
            rebuilt.tasks, rebuilt.workers, rebuilt.policies, rebuilt.pools
        );
        ExitCode::SUCCESS
    };
    store.close().await;
    Ok(code)
}
