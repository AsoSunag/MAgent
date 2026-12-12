//! Week 6, design decision 17: `board worker invite`, `board worker join`
//! and `board worker tasks`.
//!
//! The admin invites a worker and passes the one-time code to the person
//! who runs it. On the worker's machine, `board worker join` trades the code
//! for the worker's token and writes it to a file only its owner can read:
//! the token is never printed. When the board's TLS proxy has its own
//! certificate authority (Caddy on a LAN), the invite shows its
//! fingerprint, and the join pins that authority next to the token.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, anyhow, bail};
use magent_core::{Worker, WorkerHistory};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::args::{InviteArgs, JoinArgs, Remote};
use crate::client::ApiFailure;
use crate::net;
use crate::secret_file::SecretFile;

/// What `POST /workers/{id}/invite` answers.
#[derive(Debug, Deserialize)]
pub struct InviteReply {
    pub worker: Worker,
    pub code: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(default)]
    pub ca_fingerprint: Option<String>,
}

/// The invite's path and body: the new worker's description when --kind
/// and --owner are given, nothing for an existing worker.
pub fn invite_request(args: &InviteArgs) -> anyhow::Result<(String, Option<Value>)> {
    let path = format!("/workers/{}/invite", args.id);
    let body = match (&args.kind, &args.owner) {
        (Some(kind), Some(owner)) => Some(json!({
            "kind": kind,
            "owner": owner,
            "capabilities": args.capabilities,
            "labels": crate::args::labels(&args.labels)?,
            "version": args.version,
        })),
        _ => None,
    };
    Ok((path, body))
}

/// The invite, and the command to run on the worker's machine.
pub fn invite_summary(reply: &InviteReply, join_url: &str) -> String {
    let w = &reply.worker;
    let until = reply
        .expires_at
        .replace_nanosecond(0)
        .unwrap_or(reply.expires_at)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    let mut join = format!(
        "board worker join --url {} --code {}",
        join_url.trim_end_matches('/'),
        reply.code
    );
    if let Some(fp) = &reply.ca_fingerprint {
        join.push_str(&format!(" --fingerprint {fp}"));
    }
    let mut out = format!(
        "invited {} ({}, owner {}); the code works once, until {until}\n\
         On the worker's machine, run:\n  {join}\n",
        w.id,
        w.kind.as_str(),
        w.owner
    );
    if join_url.starts_with("http://") {
        out.push_str(
            "Note: this URL is plain http://; a worker on another machine needs the board's \
             https:// address (--join-url).\n",
        );
    }
    out
}

/// One line per claim: the ones held now, then the ones that ended.
pub fn history_table(history: &WorkerHistory) -> String {
    let at = |t: &OffsetDateTime| {
        t.format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    };
    let mut out = format!(
        "{:<26}  {:<20}  {:<17}  {:<20}  {}\n",
        "TASK", "TYPE", "OUTCOME", "CLAIMED", "TITLE"
    );
    for claim in history.current.iter().chain(&history.past) {
        out.push_str(&format!(
            "{:<26}  {:<20}  {:<17}  {:<20}  {}\n",
            claim.task,
            claim.task_type,
            claim.outcome.as_str(),
            at(&claim.claimed_at),
            claim.title
        ));
    }
    if history.current.is_empty() && history.past.is_empty() {
        out.push_str(&format!("{} has claimed no task\n", history.worker));
    }
    out
}

/// What `POST /join` answers. The token goes to a file, never the screen.
#[derive(Deserialize)]
struct JoinReply {
    worker: Worker,
    token: String,
}

/// Where a joined worker's token goes unless --token-file says: the
/// user's `.magent` folder, named after the worker.
fn default_token_path(worker: &Worker) -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    home.join(".magent").join(format!("{}.token", worker.id))
}

/// Where the pinned certificate authority goes: beside the token.
fn ca_path(token: &Path) -> PathBuf {
    token.with_extension("ca.pem")
}

pub async fn join(remote: &Remote, args: JoinArgs) -> anyhow::Result<ExitCode> {
    let url = net::check_url(&remote.url, remote.insecure)?;
    let base = url.as_str().trim_end_matches('/').to_owned();
    let https = url.scheme() == "https";

    // Which TLS to trust: a CA file given, a fingerprint to pin, or the
    // system's roots. With both a CA file and a fingerprint, the file must
    // have that fingerprint, and then it alone is trusted.
    let want = args.fingerprint.as_deref().map(net::normalise_fingerprint);
    if want.is_some() && !https {
        bail!("--fingerprint pins the board's TLS certificate; {base} is not https://");
    }
    let (http, pinned) = match (&remote.ca_cert, &want) {
        (Some(ca), Some(want)) => {
            let pem = std::fs::read(ca).with_context(|| {
                format!("could not read the certificate authority {}", ca.display())
            })?;
            let got = magent_server::pem_fingerprint(&pem)
                .ok_or_else(|| anyhow!("{}: not exactly one PEM certificate", ca.display()))?;
            if got != *want {
                bail!(
                    "the certificate authority {} has the fingerprint\n  {got}\nnot the one you \
                     were given. Check --ca-cert (or BOARD_CA_CERT) with the admin. The code was \
                     not used.",
                    ca.display()
                );
            }
            (net::pinned_client(&pem)?, None)
        }
        (Some(ca), None) => (net::client(&base, Some(ca))?, None),
        (None, Some(want)) => {
            let pem = net::fetch_root(&url).await?;
            let got = magent_server::pem_fingerprint(&pem).ok_or_else(|| {
                anyhow!(
                    "the board's certificate authority is not exactly one PEM certificate. \
                     Someone may be in the way: do not join, and check with the admin. The \
                     code was not used."
                )
            })?;
            if got != *want {
                bail!(
                    "the board's certificate authority has the fingerprint\n  {got}\nnot the one \
                     you were given. Someone may be in the way: do not join, and check with the \
                     admin. The code was not used."
                );
            }
            (net::pinned_client(&pem)?, Some(pem))
        }
        (None, None) => (net::client(&base, None)?, None),
    };

    let sent = http
        .post(format!("{base}/join"))
        .json(&json!({ "code": args.code.trim() }))
        .send()
        .await;
    let response = match sent {
        Ok(response) => response,
        // Most likely a certificate this machine does not trust: say what
        // the board's authority is, so the person can compare it with the
        // invite's and pin it. The code was not sent.
        Err(err) if https && pinned.is_none() && remote.ca_cert.is_none() && err.is_connect() => {
            if let Ok(pem) = net::fetch_root(&url).await
                && let Some(fp) = magent_server::pem_fingerprint(&pem)
            {
                bail!(
                    "this machine does not trust the board's TLS certificate. The board's \
                     certificate authority has the fingerprint\n  {fp}\nIf that is the one \
                     `board worker invite` showed, run the join again with --fingerprint {fp}. \
                     The code was not used."
                );
            }
            return Err(err).with_context(|| format!("could not reach the board at {base}"));
        }
        Err(err) => {
            return Err(err).with_context(|| format!("could not reach the board at {base}"));
        }
    };
    let status = response.status();
    let bytes = response.bytes().await?;
    if status != StatusCode::CREATED {
        return Err(ApiFailure::from_body(status, &bytes).into());
    }
    let reply: JoinReply =
        serde_json::from_slice(&bytes).context("unexpected answer from the board")?;

    let token_path = remote
        .token_file
        .clone()
        .unwrap_or_else(|| default_token_path(&reply.worker));
    if let Some(dir) = token_path.parent().filter(|d| !d.as_os_str().is_empty()) {
        create_private_dir(dir)?;
    }
    let file = SecretFile::new(&token_path);
    if let Err(err) = file.write(&reply.token) {
        // The board already rotated the token: without the file it is
        // lost, so say how to recover rather than print it.
        return Err(err.context(format!(
            "the board issued {}'s token but it could not be saved; ask the admin for a new \
             invite",
            reply.worker.id
        )));
    }
    let ca_file = match &pinned {
        Some(pem) => {
            let path = ca_path(&token_path);
            std::fs::write(&path, pem)
                .with_context(|| format!("could not write {}", path.display()))?;
            Some(path)
        }
        None => None,
    };

    if remote.json {
        println!(
            "{}",
            json!({
                "worker": reply.worker,
                "token_file": token_path,
                "ca_cert": ca_file,
            })
        );
        return Ok(ExitCode::SUCCESS);
    }
    let w = &reply.worker;
    println!(
        "joined as {} ({}, owner {}); its token is in {}, readable by you only",
        w.id,
        w.kind.as_str(),
        w.owner,
        token_path.display()
    );
    if let Some(ca) = &ca_file {
        println!(
            "pinned the board's certificate authority in {}",
            ca.display()
        );
    }
    println!("Run the worker with:");
    println!("  BOARD_URL={base}");
    println!("  BOARD_TOKEN_FILE={}", token_path.display());
    if let Some(ca) = ca_file.as_ref().or(remote.ca_cert.as_ref()) {
        println!("  BOARD_CA_CERT={}         (the board CLI)", ca.display());
        println!(
            "  NODE_EXTRA_CA_CERTS={}   (the Node workers)",
            ca.display()
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// Trade a join code for a worker's token and write the token to
/// `token_path`, never anywhere else: what a provider does for an instance
/// it starts (week 7, design decision 19). The code is not printed or
/// logged, and the caller drops it after this.
pub async fn join_to_file(
    url: &str,
    insecure: bool,
    ca_cert: Option<&Path>,
    code: &str,
    token_path: &Path,
) -> anyhow::Result<Worker> {
    let url = net::check_url(url, insecure)?;
    let base = url.as_str().trim_end_matches('/').to_owned();
    let http = net::client(&base, ca_cert)?;
    let response = http
        .post(format!("{base}/join"))
        .json(&json!({ "code": code.trim() }))
        .send()
        .await
        .with_context(|| format!("could not reach the board at {base}"))?;
    let status = response.status();
    let bytes = response.bytes().await?;
    if status != StatusCode::CREATED {
        return Err(ApiFailure::from_body(status, &bytes).into());
    }
    let reply: JoinReply =
        serde_json::from_slice(&bytes).context("unexpected answer from the board")?;
    if let Some(dir) = token_path.parent().filter(|d| !d.as_os_str().is_empty()) {
        create_private_dir(dir)?;
    }
    SecretFile::new(token_path).write(&reply.token)?;
    Ok(reply.worker)
}

/// Create the token's folder, private to its owner on Unix.
fn create_private_dir(dir: &Path) -> anyhow::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .with_context(|| format!("could not create {}", dir.display()))
}
