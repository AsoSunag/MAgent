//! `board serve`: the HTTP API and the lease sweeper over one database.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use magent_server::{App, Config, SystemClock, router, spawn_sweeper};
use tracing_subscriber::EnvFilter;

use crate::args::ServeArgs;
use crate::secret_file::SecretFile;

/// Work that runs beside the board, such as `board up`'s scaler: given the
/// board, its address and a signal that turns `true` when the board is
/// stopping. The board waits for it to finish before it stops serving, so
/// it can still reach the API on its way out.
pub type Alongside = Box<
    dyn FnOnce(
            App,
            SocketAddr,
            tokio::sync::watch::Receiver<bool>,
        ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>>
        + Send,
>;

pub async fn serve(args: ServeArgs) -> anyhow::Result<ExitCode> {
    serve_with(args, None).await
}

/// `board serve`, with `alongside` running beside it if given.
pub async fn serve_with(args: ServeArgs, alongside: Option<Alongside>) -> anyhow::Result<ExitCode> {
    // Logs go to stderr; RUST_LOG overrides the level.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    // Every policy file is checked before the database is opened or the
    // port bound, so a broken one stops the server at once; the files then
    // seed the log with the types it does not know yet. Workers are not read
    // from any file: the admin registers them with `board worker register`.
    let config = Config {
        database: args.db.clone(),
        policies: args.policies.clone(),
        pools: Some(args.pools.clone()),
        data_dir: args
            .data_dir
            .clone()
            .unwrap_or_else(|| args.db.with_extension("data")),
        admins: args
            .admins
            .iter()
            .map(|a| a.trim().to_owned())
            .filter(|a| !a.is_empty())
            .collect(),
    };
    let mut app = App::open(&config, Arc::new(SystemClock))
        .await
        .context("could not start the board")?
        .with_trusted_proxies(args.trusted_proxies.clone())
        .with_tls_root(args.tls_root.clone())
        .with_trace_ui(args.trace_ui.clone())
        .with_max_scaled(args.max_scaled);
    // Traces only when OTEL_EXPORTER_OTLP_ENDPOINT is set (week 6, design
    // decision 14); otherwise no span is ever recorded.
    let otel = match crate::otel::start().await? {
        Some((otel, tracer)) => {
            app = app.with_tracer(tracer);
            eprintln!(
                "board: exporting traces over OTLP to the endpoint in {}",
                crate::otel::ENDPOINT_VAR
            );
            Some(otel)
        }
        None => None,
    };
    // The types seeded into the log, and the files that differ from it: the
    // log is the policy, so a changed file needs saying (week 6, DD 16).
    for note in app.startup_notes() {
        eprintln!("board: {note}");
    }
    let listener = tokio::net::TcpListener::bind(args.addr)
        .await
        .with_context(|| format!("could not listen on {}", args.addr))?;
    let addr = listener.local_addr()?;

    // The first start on a database issues the admin token. It is shown
    // here once and never again: the board keeps only its hash. With
    // --admin-token-file it goes to that file instead, whose directory is
    // checked first: a token issued and then not written would be lost.
    let token_file = args.admin_token_file.as_deref().map(SecretFile::new);
    if let Some(file) = &token_file {
        file.check_writable()?;
    }
    match (
        app.bootstrap_admin().await.context("admin token")?,
        &token_file,
    ) {
        (Some(token), None) => {
            eprintln!("board: admin token (shown once, keep it safe): {token}")
        }
        (Some(token), Some(file)) => match file.write(&token) {
            Ok(()) => eprintln!(
                "board: wrote the admin token to {}, readable by this user only",
                file.path.display()
            ),
            // The board already keeps the token's hash, and no later start
            // issues another: print it rather than lose it.
            Err(err) => {
                eprintln!("board: {err:#}");
                eprintln!("board: admin token (shown once, keep it safe): {token}");
            }
        },
        (None, Some(file)) if !file.path.exists() => eprintln!(
            "board: this database issued its admin token on an earlier start; {} does not hold it",
            file.path.display()
        ),
        (None, _) => {}
    }

    let sweeper = spawn_sweeper(app.clone(), Duration::from_millis(args.sweep_ms));
    // A plain line, not a log record: scripts and the end-to-end tests read
    // the port from it when started with port 0.
    eprintln!("board: serving http://{addr}");

    let (stopping, stop) = tokio::sync::watch::channel(false);
    let beside = alongside.map(|work| tokio::spawn(work(app.clone(), addr, stop)));

    // The peer's address goes with each request, for the rate limits on
    // joins and failed tokens (week 6, design decision 17).
    let service = router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let served = axum::serve(listener, service)
        .with_graceful_shutdown(async move {
            // If the signal handler cannot be installed, serve until killed.
            if tokio::signal::ctrl_c().await.is_err() {
                std::future::pending::<()>().await;
            }
            // The work beside the board finishes first, while the board
            // still answers it.
            if let Some(beside) = beside {
                let _ = stopping.send(true);
                match beside.await {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => eprintln!("board: {err:#}"),
                    Err(err) => eprintln!("board: {err}"),
                }
            }
        })
        .await;
    sweeper.abort();
    if let Some(otel) = otel {
        otel.shutdown().await;
    }
    app.store().close().await;
    served.context("server error")?;
    eprintln!("board: stopped");
    Ok(ExitCode::SUCCESS)
}
