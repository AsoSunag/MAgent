//! `board up` (week 7, design decision 19): the board and the autoscaler
//! together on one machine, with the `process` provider, so `board up` and
//! `pools/*.yaml` are enough to run every role, with nothing idle when the
//! queue is empty.
//!
//! It serves the board as `board serve` does, then makes sure the scaler's
//! worker exists (a `scaler` that scales every pool the board holds), gives
//! it a new token, and runs the scaler in the same process with that token,
//! held in memory only. On Ctrl-C the scaler stops every instance it
//! started and disables their slots, and then the board stops.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, bail};
use magent_core::{ADMIN_ID, Command, NewWorker, WorkerId, WorkerKind, WorkerStatus};
use magent_server::{App, Outcome, Principal};

use crate::args::{Remote, UpArgs};
use crate::scale::{Scaler, settings};

pub async fn up(args: UpArgs) -> anyhow::Result<ExitCode> {
    let UpArgs {
        serve,
        scale,
        scaler_id,
    } = args;
    let state_dir: PathBuf = serve.db.with_extension("scale");
    let alongside: crate::serve::Alongside = Box::new(move |app, addr, mut stop| {
        Box::pin(async move {
            let token = scaler_token(&app, &WorkerId::from(scaler_id.as_str())).await?;
            let remote = Remote {
                url: format!("http://{}", loopback(addr)),
                token: Some(token),
                token_file: None,
                insecure: false,
                ca_cert: None,
                json: false,
            };
            let settings = settings(remote, &scale, None, state_dir, true)?;
            eprintln!(
                "board: the scaler {scaler_id} watches the queue; its providers keep their \
                 state in {}",
                settings.state_dir.display()
            );
            let mut scaler = Scaler::new(settings)?;
            scaler
                .run(async move {
                    let _ = stop.wait_for(|stopping| *stopping).await;
                })
                .await
        })
    });
    crate::serve::serve_with(serve, Some(alongside)).await
}

/// The address to reach a board listening on `addr` from this machine.
fn loopback(addr: SocketAddr) -> SocketAddr {
    if addr.ip().is_unspecified() {
        let ip = if addr.is_ipv4() {
            std::net::Ipv4Addr::LOCALHOST.into()
        } else {
            std::net::Ipv6Addr::LOCALHOST.into()
        };
        SocketAddr::new(ip, addr.port())
    } else {
        addr
    }
}

/// Register the scaler if it is new, let it scale every pool the board
/// holds, and issue its token, as the admin: the person who runs `board up`
/// runs the board.
async fn scaler_token(app: &App, id: &WorkerId) -> anyhow::Result<String> {
    let pools: Vec<String> = app
        .store()
        .pools()
        .await?
        .into_iter()
        .map(|p| p.name)
        .collect();
    let admin = Principal::admin();
    let run = |command: Command| {
        let admin = admin.clone();
        async move {
            match app.handle_as(admin, command).await? {
                Outcome::WorkerAccepted { token, .. } => Ok(token),
                Outcome::Refused { refusal, .. } => {
                    bail!("the scaler's worker: {}", refusal.rule())
                }
                other => bail!("unexpected answer {other:?}"),
            }
        }
    };
    let Some(worker) = app.store().worker(id).await? else {
        let token = run(Command::RegisterWorker(NewWorker {
            id: id.clone(),
            kind: WorkerKind::Scaler,
            owner: ADMIN_ID.to_owned(),
            capabilities: pools,
            version: format!("board {}", env!("CARGO_PKG_VERSION")),
            labels: Default::default(),
        }))
        .await?;
        return token.context("a register issues a token");
    };
    if worker.kind != WorkerKind::Scaler {
        bail!(
            "worker {id} is a {}, not a scaler: name another with --scaler-id",
            worker.kind.as_str()
        );
    }
    if worker.capabilities != pools {
        run(Command::ChangeCapabilities {
            worker: id.clone(),
            capabilities: pools,
        })
        .await?;
    }
    if worker.status == WorkerStatus::Disabled {
        run(Command::EnableWorker { worker: id.clone() }).await?;
    }
    run(Command::RotateToken { worker: id.clone() })
        .await?
        .context("a rotation issues a token")
}
