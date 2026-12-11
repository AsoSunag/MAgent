//! Week 2, T6.2: `board transcript hook | attach | redact`.
//!
//! `hook` is meant for Claude Code's SessionEnd hook: it reads the hook's
//! JSON on stdin, finds the claim context from the session's directory,
//! redacts the transcript and uploads it with the claim's upload token.
//! `attach` does the same for a file named on the command line, and
//! `redact` only prints what would be uploaded. Redaction fails closed: a
//! transcript that cannot be read or redacted is not sent.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, anyhow, bail};
use serde::Deserialize;
use serde_json::Value;

use crate::args::{AttachArgs, RedactArgs, RedactStdinArgs, TranscriptArgs, TranscriptCommand};
use crate::claim::{self, ClaimFile};
use crate::client::ApiFailure;
use crate::redact::{Redacted, Redactor};

pub async fn transcript(args: TranscriptArgs) -> anyhow::Result<ExitCode> {
    match args.command {
        TranscriptCommand::Hook => hook().await,
        TranscriptCommand::Attach(args) => attach(args).await,
        TranscriptCommand::Redact(args) => redact(&args),
    }
}

/// The fields of Claude Code's hook input this command reads; the rest
/// (`hook_event_name`, `reason`...) are ignored, so it also works from a
/// Stop hook.
#[derive(Debug, Deserialize)]
struct HookInput {
    session_id: String,
    transcript_path: PathBuf,
    #[serde(default)]
    cwd: Option<PathBuf>,
}

async fn hook() -> anyhow::Result<ExitCode> {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .context("could not read the hook input on stdin")?;
    let input: HookInput =
        serde_json::from_str(&input).context("the hook input is not SessionEnd hook JSON")?;
    let start = match &input.cwd {
        Some(cwd) => cwd.clone(),
        None => std::env::current_dir()?,
    };
    // Most sessions are not board work: no claim here is not an error.
    let Some((path, claim)) = claim::find(&start)? else {
        eprintln!(
            "board: no claim under {}; transcript not uploaded",
            start.display()
        );
        return Ok(ExitCode::SUCCESS);
    };
    upload(&claim, &path, &input.session_id, &input.transcript_path).await?;
    Ok(ExitCode::SUCCESS)
}

async fn attach(args: AttachArgs) -> anyhow::Result<ExitCode> {
    let (path, claim) = match &args.claim {
        Some(path) => (path.clone(), claim::read(path)?),
        None => {
            let here = std::env::current_dir()?;
            claim::find(&here)?.ok_or_else(|| {
                anyhow!(
                    "no {}/{} at or above {}: claim the task here first",
                    claim::DIR,
                    claim::FILE,
                    here.display()
                )
            })?
        }
    };
    let session = match &args.session {
        Some(session) => session.clone(),
        None => args
            .file
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("name the session with --session"))?,
    };
    upload(&claim, &path, &session, &args.file).await?;
    Ok(ExitCode::SUCCESS)
}

fn redact(args: &RedactArgs) -> anyhow::Result<ExitCode> {
    let redacted = redact_file(&args.file)?;
    print!("{}", redacted.text);
    let redactor = Redactor::from_process_env();
    let names: Vec<&str> = redactor.env_names().collect();
    if !names.is_empty() {
        eprintln!("board: also hunted the values of {}", names.join(", "));
    }
    eprintln!("board: {} redactions", redacted.summary());
    Ok(ExitCode::SUCCESS)
}

/// Week 4, T2.1: `board redact`. The demo scripts pipe every result they
/// print through it, so a token in a result is masked by the same rules as
/// a transcript, with no regex of their own. Fails closed: input that is
/// not UTF-8 prints nothing.
pub fn redact_stdin(args: &RedactStdinArgs) -> anyhow::Result<ExitCode> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .read_to_end(&mut bytes)
        .context("could not read stdin")?;
    let text = String::from_utf8(bytes).map_err(|_| anyhow!("stdin is not UTF-8 text"))?;
    let redacted = Redactor::from_process_env().redact(&text);
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(redacted.text.as_bytes())?;
    stdout.flush()?;
    if args.summary {
        eprintln!("board: {} redactions", redacted.summary());
    }
    Ok(ExitCode::SUCCESS)
}

/// Read a transcript and redact it, with this process's environment.
fn redact_file(file: &Path) -> anyhow::Result<Redacted> {
    let bytes =
        std::fs::read(file).with_context(|| format!("{}: could not read", file.display()))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| anyhow!("{}: not UTF-8 text; nothing was uploaded", file.display()))?;
    Ok(Redactor::from_process_env().redact(&text))
}

/// Redact, then upload to the claim's board with its upload token.
async fn upload(
    claim: &ClaimFile,
    claim_path: &Path,
    session: &str,
    file: &Path,
) -> anyhow::Result<()> {
    let redacted = redact_file(file)?;
    if redacted.text.trim().is_empty() {
        bail!(
            "{}: the transcript is empty; nothing was uploaded",
            file.display()
        );
    }
    let url = format!(
        "{}/leases/{}/transcripts",
        claim.board.trim_end_matches('/'),
        claim.lease
    );
    let redactions = redacted.total().to_string();
    let summary = redacted.summary();
    // The claim's board was checked when it was claimed; its TLS is
    // checked here as for any command, with BOARD_CA_CERT if set.
    let response = crate::net::client(&claim.board, crate::net::ca_from_env().as_deref())?
        .post(&url)
        .bearer_auth(&claim.upload_token)
        .query(&[("session", session), ("redactions", redactions.as_str())])
        .header(reqwest::header::CONTENT_TYPE, "application/x-ndjson")
        .body(redacted.text.into_bytes())
        .send()
        .await
        .with_context(|| format!("could not reach the board at {}", claim.board))?;
    let status = response.status();
    let body = response.bytes().await?;
    if !status.is_success() {
        let failure = ApiFailure::from_body(status, &body);
        return Err(anyhow!(failure))
            .with_context(|| format!("upload refused for the claim in {}", claim_path.display()));
    }
    let reply: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let bytes = reply["transcript"]["bytes"].as_u64().unwrap_or_default();
    eprintln!(
        "board: uploaded session {session} to task {} ({bytes} bytes, {summary} redactions); \
         confirm it when you submit",
        claim.task,
    );
    Ok(())
}
