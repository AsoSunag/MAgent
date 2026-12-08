//! `board serve`: the HTTP API and the lease sweeper over one database.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use magent_server::{App, Config, SystemClock, router, spawn_sweeper};
use tracing_subscriber::EnvFilter;

use crate::args::ServeArgs;

pub async fn serve(args: ServeArgs) -> anyhow::Result<ExitCode> {
    // Logs go to stderr; RUST_LOG overrides the level.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    // Every policy is checked before the database is opened or the port
    // bound, so a broken one stops the server at once. Workers are not read
    // from any file: the admin registers them with `board worker register`.
    let config = Config {
        database: args.db.clone(),
        policies: args.policies.clone(),
        data_dir: args
            .data_dir
            .clone()
            .unwrap_or_else(|| args.db.with_extension("data")),
    };
    let app = App::open(&config, Arc::new(SystemClock))
        .await
        .context("could not start the board")?;
    let listener = tokio::net::TcpListener::bind(args.addr)
        .await
        .with_context(|| format!("could not listen on {}", args.addr))?;
    let addr = listener.local_addr()?;

    // The first start on a database issues the admin token. It is shown
    // here once and never again: the board keeps only its hash.
    if let Some(token) = app.bootstrap_admin().await.context("admin token")? {
        eprintln!("board: admin token (shown once, keep it safe): {token}");
    }

    let sweeper = spawn_sweeper(app.clone(), Duration::from_millis(args.sweep_ms));
    // A plain line, not a log record: scripts and the end-to-end tests read
    // the port from it when started with port 0.
    eprintln!("board: serving http://{addr}");

    let served = axum::serve(listener, router(app.clone()))
        .with_graceful_shutdown(async {
            // If the signal handler cannot be installed, serve until killed.
            if tokio::signal::ctrl_c().await.is_err() {
                std::future::pending::<()>().await;
            }
        })
        .await;
    sweeper.abort();
    app.store().close().await;
    served.context("server error")?;
    eprintln!("board: stopped");
    Ok(ExitCode::SUCCESS)
}
