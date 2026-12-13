//! The `board` binary.
//!
//! `board serve` runs the board: the HTTP API and the lease sweeper on one
//! SQLite file. `board replay` checks or rebuilds that file's projection,
//! `board metrics` reads the ladder's rates from its event log, and
//! `board policy export` and `board pool export` write the policies and
//! pools it holds back to files.
//! `board redact` masks secrets in whatever text is piped through it.
//! `board health` asks a board whether it is up, with no token.
//! `board scale` runs the autoscaler, and `board up` runs the board and the
//! autoscaler together on one machine; `board provider` is the providers
//! built into the binary, which the scaler runs.
//! Every other command is a client of the HTTP API and nothing more: it goes
//! through the same routes, tokens and policy checks as any worker, so the
//! CLI can do nothing a `curl` could not.

mod args;
mod claim;
mod client;
mod metrics;
mod net;
mod otel;
mod output;
mod policy;
mod pool;
use magent_server::redact;
mod remote;
mod replay;
mod scale;
mod secret_file;
mod serve;
mod transcript;
mod up;

use std::process::ExitCode;

use clap::Parser;

use crate::args::{Cli, Top};

fn main() -> ExitCode {
    let cli = Cli::parse();
    net::install_crypto();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("error: could not start the async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(cli)) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    match cli.command {
        Top::Serve(args) => serve::serve(args).await,
        Top::Replay(args) => replay::replay(args).await,
        Top::Metrics(args) => metrics::metrics(args).await,
        Top::Policy(args) => policy::policy(args).await,
        Top::Pool(args) => pool::pool(args).await,
        Top::Demand(remote) => client::demand(remote).await,
        Top::Task(args) => client::task(args).await,
        Top::Inbox(remote) => client::inbox(remote).await,
        Top::Claim(args) => client::claim(args).await,
        Top::Heartbeat(args) => client::heartbeat(args).await,
        Top::Release(args) => client::release(args).await,
        Top::Submit(args) => client::submit(args).await,
        Top::Approve(args) => client::approve(args).await,
        Top::Reject(args) => client::reject(args).await,
        Top::Transcript(args) => transcript::transcript(args).await,
        Top::Redact(args) => transcript::redact_stdin(&args),
        Top::Worker(args) => client::worker(args).await,
        Top::Health(args) => client::health(args).await,
        Top::Scale(args) => scale::scale(args).await,
        Top::Up(args) => up::up(*args).await,
        Top::Provider(args) => scale::providers::run(&args.name).await,
    }
}
