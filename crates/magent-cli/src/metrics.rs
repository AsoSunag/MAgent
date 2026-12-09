//! `board metrics`: the ladder's numbers per task type and worker version
//! (week 3, D11), read from the event log.
//!
//! Like `board replay`, this opens the database directly: it is an
//! operator's tool for the machine the board runs on. It opens the file
//! read-only and never migrates it (week 4, T1.3), so it is safe while the
//! server runs and leaves the file as it was; a file whose schema is behind
//! is refused, naming `board serve` as the way to migrate it. The log is
//! read through one cursor and folded one event at a time (T1.4), so memory
//! stays flat as the log grows. The numbers come from the log alone
//! ([`magent_core::MetricsFold`]), so a rebuilt projection changes nothing.

use std::pin::pin;
use std::process::ExitCode;

use anyhow::{Context, bail};
use futures_util::TryStreamExt;
use magent_core::{Metrics, MetricsFold, MetricsRow};
use magent_store::{Store, StoreError};

use crate::args::MetricsArgs;

pub async fn metrics(args: MetricsArgs) -> anyhow::Result<ExitCode> {
    // Opening a missing file would create an empty board and report nothing.
    if !args.db.is_file() {
        bail!("{}: no such database", args.db.display());
    }
    let store = Store::open_read_only(&args.db)
        .await
        .with_context(|| format!("{}: could not open", args.db.display()))?;
    let folded = fold(&store).await;
    store.close().await;
    let mut report = folded?;
    if let Some(only) = &args.task_type {
        report.by_type.retain(|row| &row.task_type == only);
        report.by_version.retain(|row| &row.task_type == only);
    }
    if args.json {
        println!("{}", serde_json::to_string(&report)?);
    } else if let (Some(only), true) = (&args.task_type, report.by_type.is_empty()) {
        // Tell a misspelled type apart from an empty board.
        println!("no results for type {only}");
    } else {
        print!("{}", table(&report));
    }
    Ok(ExitCode::SUCCESS)
}

/// The report, folded over the log as it streams.
async fn fold(store: &Store) -> Result<Metrics, StoreError> {
    let mut fold = MetricsFold::default();
    let mut log = pin!(store.log_stream());
    while let Some(event) = log.try_next().await? {
        fold.push(&event);
    }
    Ok(fold.finish())
}

/// One table: each type's total row, then its versions indented under it.
pub fn table(report: &Metrics) -> String {
    if report.by_type.is_empty() {
        return "no results submitted yet\n".to_owned();
    }
    let header = [
        "TYPE / VERSION",
        "SUBMITTED",
        "APPLIED",
        "APPROVED",
        "REJECTED",
        "REWORKED",
        "APPROVAL",
        "REWORK",
    ];
    let mut lines: Vec<[String; 8]> = vec![header.map(str::to_owned)];
    for total in &report.by_type {
        lines.push(cells(total.task_type.clone(), total));
        for row in report
            .by_version
            .iter()
            .filter(|row| row.task_type == total.task_type)
        {
            let version = row.worker_version.as_deref().unwrap_or_default();
            lines.push(cells(format!("  {version}"), row));
        }
    }
    let mut widths = [0; 8];
    for line in &lines {
        for (width, cell) in widths.iter_mut().zip(line) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for line in &lines {
        let mut text = format!("{:<w$}", line[0], w = widths[0]);
        for (cell, width) in line.iter().zip(widths).skip(1) {
            text.push_str(&format!("  {cell:>width$}"));
        }
        out.push_str(text.trim_end());
        out.push('\n');
    }
    out.push_str(
        "\nAPPROVAL: approved over approved plus rejected (results applied without review \
         are not in it).\nREWORK: results resubmitted after a rejection, over submitted.\n",
    );
    out
}

fn cells(name: String, row: &MetricsRow) -> [String; 8] {
    let c = &row.counts;
    [
        name,
        c.submitted.to_string(),
        c.applied.to_string(),
        c.approved.to_string(),
        c.rejected.to_string(),
        c.resubmitted.to_string(),
        percent(row.approval_rate),
        percent(row.rework_rate),
    ]
}

fn percent(rate: Option<f64>) -> String {
    rate.map_or_else(|| "-".to_owned(), |r| format!("{:.0}%", r * 100.0))
}
