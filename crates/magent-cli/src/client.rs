//! The commands that talk to a running board over its HTTP API.

use std::fmt;
use std::pin::pin;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use magent_core::{Event, EventKind, Task, Worker};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use time::OffsetDateTime;

use crate::args::{
    ApproveArgs, ClaimArgs, CreateArgs, HealthArgs, HeartbeatArgs, Inputs, LeaseArgs,
    PolicyCreateArgs, PolicyMaxConcurrentArgs, PolicyRungArgs, PoolChangeArgs, PoolShowArgs,
    RegisterArgs, RejectArgs, Remote, SubmitArgs, TaskArgs, TaskCommand, UpdateArgs, WorkerArgs,
    WorkerCommand,
};
use crate::claim::{self, ClaimFile};
use crate::net;
use crate::output::{
    self, CommandReply, InboxView, Lease, TranscriptView, WorkerReply, WorkerView,
};

/// An error answer from the API: `{"error": {"rule", "reason", "event"}}`.
#[derive(Debug)]
pub struct ApiFailure {
    pub status: StatusCode,
    pub rule: String,
    pub reason: String,
    /// The `command_rejected` event a refused command wrote.
    pub event: Option<String>,
}

impl fmt::Display for ApiFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}: {}", self.status.as_u16(), self.rule, self.reason)?;
        if let Some(event) = &self.event {
            write!(f, " (recorded as event {event})")?;
        }
        Ok(())
    }
}

impl std::error::Error for ApiFailure {}

impl ApiFailure {
    pub fn from_body(status: StatusCode, body: &[u8]) -> Self {
        let parsed: Option<Value> = serde_json::from_slice(body).ok();
        let error = parsed.as_ref().and_then(|v| v.get("error"));
        let text = |key: &str| {
            error
                .and_then(|e| e.get(key))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        ApiFailure {
            status,
            rule: text("rule").unwrap_or_else(|| "http".to_owned()),
            reason: text("reason")
                .unwrap_or_else(|| String::from_utf8_lossy(body).trim().to_owned()),
            event: text("event"),
        }
    }
}

/// The token `--token` gives, or else the one in `--token-file`.
fn token_of(remote: &Remote) -> anyhow::Result<String> {
    if let Some(token) = remote.token.as_deref().filter(|t| !t.trim().is_empty()) {
        return Ok(token.trim().to_owned());
    }
    if let Some(path) = &remote.token_file {
        let token = std::fs::read_to_string(path)
            .with_context(|| format!("could not read the token file {}", path.display()))?;
        let token = token.trim();
        if token.is_empty() {
            bail!("the token file {} is empty", path.display());
        }
        return Ok(token.to_owned());
    }
    bail!("no token: pass --token or --token-file, or set BOARD_TOKEN or BOARD_TOKEN_FILE")
}

pub(crate) struct Client {
    http: reqwest::Client,
    base: String,
    token: String,
    json: bool,
}

impl Client {
    pub(crate) fn new(remote: &Remote) -> anyhow::Result<Client> {
        net::check_url(&remote.url, remote.insecure)?;
        let token = token_of(remote)?;
        Ok(Client {
            http: net::client(&remote.url, remote.ca_cert.as_deref())?,
            base: remote.url.trim_end_matches('/').to_owned(),
            token,
            json: remote.json,
        })
    }

    /// Send one request. `None` for a 204; an [`ApiFailure`] for any
    /// answer that is not a success.
    pub(crate) async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> anyhow::Result<Option<Value>> {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token);
        if !query.is_empty() {
            request = request.query(query);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("could not reach the board at {}", self.base))?;
        let status = response.status();
        let bytes = response.bytes().await?;
        if status == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(ApiFailure::from_body(status, &bytes).into());
        }
        let value = serde_json::from_slice(&bytes)
            .with_context(|| format!("the board answered {status} with a body that is not JSON"))?;
        Ok(Some(value))
    }

    /// Send a request that must answer with a body.
    pub(crate) async fn fetch(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> anyhow::Result<Value> {
        self.send(method, path, query, body)
            .await?
            .ok_or_else(|| anyhow!("the board answered with no body"))
    }

    /// Print the raw answer under `--json`, or the summary `human` makes of it.
    fn print<T: DeserializeOwned>(
        &self,
        value: &Value,
        human: impl FnOnce(T) -> String,
    ) -> anyhow::Result<()> {
        if self.json {
            println!("{value}");
        } else {
            let parsed = T::deserialize(value).context("unexpected answer from the board")?;
            let text = human(parsed);
            print!("{text}");
            if !text.ends_with('\n') {
                println!();
            }
        }
        Ok(())
    }
}

fn task_path(id: impl fmt::Display) -> String {
    format!("/tasks/{id}")
}

fn lease_path(id: impl fmt::Display, action: &str) -> String {
    format!("/leases/{id}/{action}")
}

/// What an accepted command did to its task, in one line, then one line
/// per event it set off in other tasks, each under that task's id.
fn command_summary(verb: &str) -> impl FnOnce(CommandReply) -> String + '_ {
    move |reply| {
        let mut text = match &reply.task {
            Some(task) => format!("{verb} {}", output::task_line(task)),
            None => verb.to_owned(),
        };
        for event in &reply.cascade {
            let task = event.task_id.map(|id| id.to_string()).unwrap_or_default();
            text.push_str(&format!("\n  {task}  {}", output::event_line(event)));
        }
        text
    }
}

// ---- board task ... ----------------------------------------------------------

pub async fn task(args: TaskArgs) -> anyhow::Result<ExitCode> {
    let client = Client::new(&args.remote)?;
    match args.command {
        TaskCommand::Create(create) => task_create(&client, create).await?,
        TaskCommand::List { state, task_type } => {
            let mut query = Vec::new();
            if let Some(state) = &state {
                query.push(("state", state.as_str()));
            }
            if let Some(task_type) = &task_type {
                query.push(("type", task_type.as_str()));
            }
            let tasks = client.fetch(Method::GET, "/tasks", &query, None).await?;
            client.print(&tasks, |tasks: Vec<Task>| output::task_table(&tasks))?;
        }
        TaskCommand::Show { id } => {
            let task = client.fetch(Method::GET, &task_path(id), &[], None).await?;
            client.print(&task, |task: Task| output::task_details(&task))?;
        }
        TaskCommand::Events { id } => {
            let path = format!("{}/events", task_path(id));
            let events = client.fetch(Method::GET, &path, &[], None).await?;
            client.print(&events, |events: Vec<Event>| {
                events
                    .iter()
                    .map(|e| output::event_line(e) + "\n")
                    .collect()
            })?;
        }
        TaskCommand::Tree { id } => {
            // Every task, then the run's subtree: the board has no tree
            // route, and a run's children are found by their parent.
            let root: Task =
                serde_json::from_value(client.fetch(Method::GET, &task_path(id), &[], None).await?)
                    .context("unexpected answer from the board")?;
            let all: Vec<Task> =
                serde_json::from_value(client.fetch(Method::GET, "/tasks", &[], None).await?)
                    .context("unexpected answer from the board")?;
            let mut tree = vec![root.clone()];
            let mut n = 0;
            while n < tree.len() {
                let parent = tree[n].id;
                tree.extend(all.iter().filter(|t| t.parent == Some(parent)).cloned());
                n += 1;
            }
            let value = serde_json::to_value(&tree)?;
            client.print(&value, |_: Vec<Task>| output::task_tree(&root, &tree))?;
        }
        TaskCommand::Update(update) => task_update(&client, update).await?,
        TaskCommand::Cancel {
            id,
            reason,
            expected_version,
        } => {
            let path = format!("{}/cancel", task_path(id));
            let mut body = json!({ "reason": reason });
            if let Some(version) = expected_version {
                body["expected_version"] = version.into();
            }
            let reply = client.fetch(Method::POST, &path, &[], Some(body)).await?;
            client.print(&reply, command_summary("cancelled"))?;
        }
        TaskCommand::Comment { id, body } => {
            let path = format!("{}/comments", task_path(id));
            let reply = client
                .fetch(Method::POST, &path, &[], Some(json!({ "body": body })))
                .await?;
            client.print(&reply, command_summary("commented on"))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn inputs_object(inputs: &Inputs, mut base: Map<String, Value>) -> Value {
    for (key, value) in inputs.pairs() {
        base.insert(key.clone(), value.clone());
    }
    Value::Object(base)
}

async fn task_create(client: &Client, args: CreateArgs) -> anyhow::Result<()> {
    let title = args.title.unwrap_or_else(|| {
        let mut title = args.task_type.clone();
        for (key, value) in args.inputs.pairs() {
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            title.push_str(&format!(" {key}={value}"));
        }
        title
    });
    let body = json!({
        "task_type": args.task_type,
        "title": title,
        "inputs": inputs_object(&args.inputs, Map::new()),
        "deps": args.deps,
        "parent": args.parent,
        "priority": args.priority,
        "source": { "system": args.source },
        "idempotency_key": args.idempotency_key,
        "requires": args.requires,
    });
    let reply = client
        .fetch(Method::POST, "/tasks", &[], Some(body))
        .await?;
    client.print(&reply, |reply: CommandReply| {
        // A repeated idempotency key answers with the earlier task and no events.
        let verb = if reply.events.is_empty() {
            "existing"
        } else {
            "created"
        };
        command_summary(verb)(reply)
    })
}

async fn task_update(client: &Client, args: UpdateArgs) -> anyhow::Result<()> {
    if args.title.is_none() && args.priority.is_none() && args.inputs.is_empty() {
        bail!("nothing to update: give --title, --priority, --input or --input-json");
    }
    let path = task_path(args.id);
    let mut patch = Map::new();
    let mut expected_version = args.expected_version;
    if !args.inputs.is_empty() || expected_version.is_none() {
        // Read the task to merge inputs into, or for the version to expect.
        // If it changes before the update lands, the update is refused (409).
        let current: Task =
            serde_json::from_value(client.fetch(Method::GET, &path, &[], None).await?)
                .context("unexpected answer from the board")?;
        expected_version.get_or_insert(current.version);
        if !args.inputs.is_empty() {
            let base = match current.inputs {
                Value::Object(map) => map,
                _ => Map::new(),
            };
            patch.insert("inputs".into(), inputs_object(&args.inputs, base));
        }
    }
    if let Some(title) = args.title {
        patch.insert("title".into(), Value::String(title));
    }
    if let Some(priority) = args.priority {
        patch.insert("priority".into(), priority.into());
    }
    patch.insert("expected_version".into(), expected_version.into());
    let reply = client
        .fetch(Method::PATCH, &path, &[], Some(Value::Object(patch)))
        .await?;
    client.print(&reply, command_summary("updated"))
}

// ---- board claim | heartbeat | release | submit --------------------------------

pub async fn claim(args: ClaimArgs) -> anyhow::Result<ExitCode> {
    let client = Client::new(&args.remote)?;
    let version = args.version.worker_version.clone();
    let answer = match (&args.id, args.task_type.as_slice()) {
        (Some(id), _) => {
            let path = format!("{}/claim", task_path(id));
            let body = version_body(version.as_deref());
            client.send(Method::POST, &path, &[], body).await?
        }
        (None, []) => unreachable!("clap requires a task id or --type"),
        (None, types) => {
            let mut body = match types {
                [task_type] => json!({ "task_type": task_type }),
                _ => json!({ "task_types": types }),
            };
            if let Some(version) = &version {
                body["version"] = json!(version);
            }
            client
                .send(Method::POST, "/tasks/claim", &[], Some(body))
                .await?
        }
    };
    let Some(reply) = answer else {
        // 204: nothing of that type is queued. Not an error: a worker polls.
        eprintln!("nothing to claim");
        return Ok(ExitCode::SUCCESS);
    };
    client.print(&reply, |reply: CommandReply| match &reply.lease {
        Some(lease) => output::lease_line(lease),
        None => "claimed".to_owned(),
    })?;
    let parsed: CommandReply =
        serde_json::from_value(reply).context("unexpected answer from the board")?;
    write_claim_context(&client, &parsed)?;
    if args.hold {
        let lease = parsed
            .lease
            .ok_or_else(|| anyhow!("the claim answered with no lease"))?;
        let claimed_at = parsed
            .events
            .iter()
            .find(|e| matches!(e.kind, EventKind::TaskClaimed { .. }))
            .map(|e| e.at);
        hold(&client, lease, claimed_at, version.as_deref()).await?;
    }
    Ok(ExitCode::SUCCESS)
}

/// A person's claim comes with an upload token: leave the claim context in
/// `.magent/claim.json` here, for the SessionEnd hook (D8).
fn write_claim_context(client: &Client, reply: &CommandReply) -> anyhow::Result<()> {
    let (Some(upload), Some(lease)) = (&reply.upload, &reply.lease) else {
        return Ok(());
    };
    let context = ClaimFile {
        board: client.base.clone(),
        task: lease.task,
        lease: lease.id,
        upload_token: upload.token.clone(),
        expires_at: upload.expires_at,
    };
    let path = claim::write(&std::env::current_dir()?, &context)?;
    eprintln!(
        "board: claim context in {}; Claude Code sessions here upload their transcripts to it",
        path.display()
    );
    Ok(())
}

/// The claim ended: remove its context, if it is the one found from here.
fn forget_claim_context(lease: magent_core::LeaseId) {
    if let Ok(here) = std::env::current_dir()
        && let Some(path) = claim::forget(&here, lease)
    {
        eprintln!("board: removed {}", path.display());
    }
}

/// How long to wait before the next heartbeat: a third of the lease's
/// length, measured on the server's clock (expiry minus the last heartbeat,
/// or minus the claim), so a skewed local clock does not matter.
fn heartbeat_every(lease: &Lease, claimed_at: Option<OffsetDateTime>) -> Duration {
    let from = lease.last_heartbeat.or(claimed_at);
    let length: time::Duration =
        from.map_or(time::Duration::seconds(3), |from| lease.expires_at - from);
    let every = (length / 3_i32).max(time::Duration::milliseconds(100));
    Duration::try_from(every).unwrap_or(Duration::from_secs(1))
}

/// Heartbeat until Ctrl-C, then release. A worker killed outright sends
/// nothing: its lease runs out and the sweeper returns the task to the queue.
async fn hold(
    client: &Client,
    mut lease: Lease,
    claimed_at: Option<OffsetDateTime>,
    version: Option<&str>,
) -> anyhow::Result<()> {
    let mut stop = pin!(tokio::signal::ctrl_c());
    loop {
        tokio::select! {
            _ = tokio::time::sleep(heartbeat_every(&lease, claimed_at)) => {
                let reply = client
                    .fetch(
                        Method::POST,
                        &lease_path(lease.id, "heartbeat"),
                        &[],
                        version_body(version),
                    )
                    .await
                    .context("heartbeat failed; the lease is lost")?;
                let reply: CommandReply = serde_json::from_value(reply)
                    .context("unexpected answer from the board")?;
                if let Some(next) = reply.lease {
                    lease = next;
                }
            }
            _ = &mut stop => {
                client
                    .fetch(Method::POST, &lease_path(lease.id, "release"), &[], None)
                    .await
                    .context("release failed")?;
                eprintln!("released lease {}", lease.id);
                forget_claim_context(lease.id);
                return Ok(());
            }
        }
    }
}

/// The body of a claim of one task or a heartbeat: the version, if any.
fn version_body(version: Option<&str>) -> Option<Value> {
    version.map(|v| json!({ "version": v }))
}

pub async fn heartbeat(args: HeartbeatArgs) -> anyhow::Result<ExitCode> {
    let client = Client::new(&args.remote)?;
    let path = lease_path(args.lease, "heartbeat");
    let body = version_body(args.version.worker_version.as_deref());
    let reply = client.fetch(Method::POST, &path, &[], body).await?;
    client.print(&reply, |reply: CommandReply| {
        match (&reply.lease, &reply.task) {
            (Some(lease), Some(task)) => {
                format!("{}  ({})", output::lease_line(lease), task.state)
            }
            _ => "heartbeat".to_owned(),
        }
    })?;
    Ok(ExitCode::SUCCESS)
}

pub async fn release(args: LeaseArgs) -> anyhow::Result<ExitCode> {
    let client = Client::new(&args.remote)?;
    let path = lease_path(args.lease, "release");
    let reply = client.fetch(Method::POST, &path, &[], None).await?;
    client.print(&reply, command_summary("released"))?;
    forget_claim_context(args.lease);
    Ok(ExitCode::SUCCESS)
}

pub async fn submit(args: SubmitArgs) -> anyhow::Result<ExitCode> {
    let client = Client::new(&args.remote)?;
    let result = match (args.result.clone(), &args.result_file) {
        (Some(result), _) => result,
        (None, Some(file)) => {
            let text = std::fs::read_to_string(file)
                .with_context(|| format!("{}: could not read", file.display()))?;
            serde_json::from_str(&text)
                .with_context(|| format!("{}: not valid JSON", file.display()))?
        }
        (None, None) => unreachable!("clap requires --result or --result-file"),
    };
    let transcripts = confirm_transcripts(&client, &args).await?;
    let path = lease_path(args.lease, "submit");
    let body = json!({ "result": result, "transcripts": transcripts });
    let reply = client.fetch(Method::POST, &path, &[], Some(body)).await?;
    client.print(&reply, command_summary("submitted"))?;
    forget_claim_context(args.lease);
    Ok(ExitCode::SUCCESS)
}

/// T6.3: the transcripts uploaded on this claim, and which of them the
/// person confirms: all with `--yes`, none with `--no-transcripts`, else
/// asked one by one on stderr, an answer read from stdin. No answer (end of
/// input) is a no: an unconfirmed transcript is deleted, never attached.
async fn confirm_transcripts(
    client: &Client,
    args: &SubmitArgs,
) -> anyhow::Result<Vec<magent_core::TranscriptId>> {
    let path = lease_path(args.lease, "transcripts");
    let listed = client.fetch(Method::GET, &path, &[], None).await?;
    let waiting: Vec<TranscriptView> = serde_json::from_value::<Vec<TranscriptView>>(listed)
        .context("unexpected answer from the board")?
        .into_iter()
        .filter(|t| t.attached_at.is_none())
        .collect();
    if waiting.is_empty() {
        return Ok(Vec::new());
    }
    eprintln!(
        "board: {} session transcript(s) uploaded on this claim:",
        waiting.len()
    );
    let mut lines = std::io::stdin().lines();
    let mut confirmed = Vec::new();
    for t in &waiting {
        let about = format!(
            "  {} session {} ({} bytes, {} redacted)",
            t.id, t.session, t.bytes, t.redactions
        );
        let yes = if args.yes {
            eprintln!("{about}: attached (--yes)");
            true
        } else if args.no_transcripts {
            eprintln!("{about}: dropped (--no-transcripts)");
            false
        } else {
            eprint!(
                "{about}
  attach it to the result? [y/N] "
            );
            let answer = lines.next().transpose()?.unwrap_or_default();
            let yes = matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
            eprintln!("{}", if yes { "  attached" } else { "  dropped" });
            yes
        };
        if yes {
            confirmed.push(t.id);
        }
    }
    eprintln!(
        "board: attaching {} of {}; the board deletes the rest",
        confirmed.len(),
        waiting.len()
    );
    Ok(confirmed)
}

// ---- board inbox | approve | reject --------------------------------------------

pub async fn inbox(remote: Remote) -> anyhow::Result<ExitCode> {
    let client = Client::new(&remote)?;
    let inbox = client.fetch(Method::GET, "/inbox", &[], None).await?;
    client.print(&inbox, |inbox: InboxView| output::inbox(&inbox))?;
    Ok(ExitCode::SUCCESS)
}

/// `board health`: `GET /health`, which needs no token. Exits 0 on a 200,
/// 1 otherwise, with the reason on stderr.
pub async fn health(args: HealthArgs) -> anyhow::Result<ExitCode> {
    net::check_url(&args.url, args.insecure)?;
    let base = args.url.trim_end_matches('/');
    let response = net::client(&args.url, args.ca_cert.as_deref())?
        .get(format!("{base}/health"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .with_context(|| format!("could not reach the board at {base}"))?;
    let status = response.status();
    if status != StatusCode::OK {
        bail!("the board at {base} answered {status}");
    }
    println!("board: {base} is up");
    Ok(ExitCode::SUCCESS)
}

pub async fn approve(args: ApproveArgs) -> anyhow::Result<ExitCode> {
    let client = Client::new(&args.remote)?;
    let path = format!("{}/approve", task_path(args.id));
    let reply = client.fetch(Method::POST, &path, &[], None).await?;
    client.print(&reply, command_summary("approved"))?;
    Ok(ExitCode::SUCCESS)
}

pub async fn reject(args: RejectArgs) -> anyhow::Result<ExitCode> {
    let client = Client::new(&args.remote)?;
    let path = format!("{}/reject", task_path(args.id));
    let body = json!({ "feedback": args.feedback });
    let reply = client.fetch(Method::POST, &path, &[], Some(body)).await?;
    client.print(&reply, command_summary("rejected"))?;
    Ok(ExitCode::SUCCESS)
}

// ---- board worker ... ------------------------------------------------------------

fn worker_path(id: impl fmt::Display, action: &str) -> String {
    format!("/workers/{id}/{action}")
}

pub async fn worker(args: WorkerArgs) -> anyhow::Result<ExitCode> {
    // A join has no token yet: it is how the worker gets one.
    if let WorkerCommand::Join(join) = args.command {
        return crate::remote::join(&args.remote, join).await;
    }
    let client = Client::new(&args.remote)?;
    match args.command {
        WorkerCommand::Join(_) => unreachable!("handled above"),
        WorkerCommand::Invite(invite) => {
            let (path, body) = crate::remote::invite_request(&invite)?;
            let reply = client.fetch(Method::POST, &path, &[], body).await?;
            let join_url = invite.join_url.as_deref().unwrap_or(&client.base);
            client.print(&reply, |r: crate::remote::InviteReply| {
                crate::remote::invite_summary(&r, join_url)
            })?;
        }
        WorkerCommand::Tasks { id, limit } => {
            let limit = limit.to_string();
            let path = format!("/workers/{id}/tasks");
            let reply = client
                .fetch(Method::GET, &path, &[("limit", limit.as_str())], None)
                .await?;
            client.print(&reply, |h: magent_core::WorkerHistory| {
                crate::remote::history_table(&h)
            })?;
        }
        WorkerCommand::Register(register) => worker_register(&client, register).await?,
        WorkerCommand::List => {
            let workers = client.fetch(Method::GET, "/workers", &[], None).await?;
            client.print(&workers, |workers: Vec<Worker>| {
                output::worker_table(&workers)
            })?;
        }
        WorkerCommand::Show { id } => {
            let path = format!("/workers/{id}");
            let view = client.fetch(Method::GET, &path, &[], None).await?;
            client.print(&view, |view: WorkerView| output::worker_details(&view))?;
        }
        WorkerCommand::Disable { id, reason } => {
            let body = json!({ "reason": reason });
            let reply = client
                .fetch(Method::POST, &worker_path(&id, "disable"), &[], Some(body))
                .await?;
            client.print(&reply, |r: WorkerReply| {
                output::worker_reply("disabled", &r)
            })?;
        }
        WorkerCommand::Enable { id } => {
            let reply = client
                .fetch(Method::POST, &worker_path(&id, "enable"), &[], None)
                .await?;
            client.print(&reply, |r: WorkerReply| output::worker_reply("enabled", &r))?;
        }
        WorkerCommand::Can { id, capabilities } => {
            let body = json!({ "capabilities": capabilities });
            let reply = client
                .fetch(
                    Method::POST,
                    &worker_path(&id, "capabilities"),
                    &[],
                    Some(body),
                )
                .await?;
            client.print(&reply, |r: WorkerReply| output::worker_reply("changed", &r))?;
        }
        WorkerCommand::Labels { id, labels, reason } => {
            let body = json!({ "labels": crate::args::labels(&labels)?, "reason": reason });
            let reply = client
                .fetch(Method::POST, &worker_path(&id, "labels"), &[], Some(body))
                .await?;
            client.print(&reply, |r: WorkerReply| output::worker_reply("changed", &r))?;
        }
        WorkerCommand::RotateToken { id } => {
            let reply = client
                .fetch(Method::POST, &worker_path(&id, "rotate-token"), &[], None)
                .await?;
            client.print(&reply, |r: WorkerReply| output::worker_reply("rotated", &r))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn worker_register(client: &Client, args: RegisterArgs) -> anyhow::Result<()> {
    let id = args
        .id
        .map_or_else(|| format!("{}-{}", args.owner, args.kind), |id| id.0);
    let body = json!({
        "id": id,
        "kind": args.kind,
        "owner": args.owner,
        "capabilities": args.capabilities,
        "labels": crate::args::labels(&args.labels)?,
        "version": args.version,
    });
    let reply = client
        .fetch(Method::POST, "/workers", &[], Some(body))
        .await?;
    client.print(&reply, |r: WorkerReply| {
        output::worker_reply("registered", &r)
    })
}

// ---- board policy create / rung (week 6, design decision 16) ---------------

/// What the board answers to a policy command.
#[derive(serde::Deserialize)]
struct PolicyReply {
    policy: magent_core::PolicyRecord,
}

fn read_schema(path: &std::path::Path) -> anyhow::Result<Value> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{}: not JSON", path.display()))
}

pub async fn policy_create(args: PolicyCreateArgs) -> anyhow::Result<ExitCode> {
    let client = Client::new(&args.remote)?;
    let mut body = json!({
        "type": args.name,
        "autonomy": args.rung,
        "reason": args.reason,
        "channel": "cli",
    });
    let fields = body.as_object_mut().expect("an object");
    if let Some(description) = args.description {
        fields.insert("description".into(), description.into());
    }
    if let Some(path) = &args.input_schema {
        fields.insert("input_schema".into(), read_schema(path)?);
    }
    if let Some(path) = &args.output_schema {
        fields.insert("output_schema".into(), read_schema(path)?);
    }
    let reply = client
        .fetch(Method::POST, "/policies", &[], Some(body))
        .await?;
    client.print(&reply, |r: PolicyReply| {
        format!(
            "created task type {} at {:?} (revision {})",
            r.policy.task_type, r.policy.autonomy, r.policy.revision
        )
    })?;
    Ok(ExitCode::SUCCESS)
}

pub async fn policy_rung(args: PolicyRungArgs) -> anyhow::Result<ExitCode> {
    let client = Client::new(&args.remote)?;
    let mut body = json!({
        "to": args.to,
        "reason": args.reason,
        "channel": "cli",
    });
    if let Some(revision) = args.expected_revision {
        body["expected_revision"] = revision.into();
    }
    let path = format!("/policies/{}/rung", args.task_type);
    let reply = client.fetch(Method::POST, &path, &[], Some(body)).await?;
    client.print(&reply, |r: PolicyReply| {
        format!(
            "{} is now at {:?} (revision {})",
            r.policy.task_type, r.policy.autonomy, r.policy.revision
        )
    })?;
    Ok(ExitCode::SUCCESS)
}

/// `board policy max-concurrent TYPE N|none --reason`.
pub async fn policy_max_concurrent(args: PolicyMaxConcurrentArgs) -> anyhow::Result<ExitCode> {
    let client = Client::new(&args.remote)?;
    let max: Option<u32> =
        match args.max.as_str() {
            "none" => None,
            n => Some(n.parse().map_err(|_| {
                anyhow::anyhow!("MAX: a number of claims from 1, or none, not {n:?}")
            })?),
        };
    let mut body = json!({
        "max": max,
        "reason": args.reason,
        "channel": "cli",
    });
    if let Some(revision) = args.expected_revision {
        body["expected_revision"] = revision.into();
    }
    let path = format!("/policies/{}/max-concurrent", args.task_type);
    let reply = client.fetch(Method::POST, &path, &[], Some(body)).await?;
    client.print(&reply, |r: PolicyReply| {
        let limit = r.policy.policy["claim"]["max_concurrent"]
            .as_u64()
            .map_or_else(|| "any number of".to_owned(), |n| n.to_string());
        format!(
            "{} now lets {limit} claim(s) run at once (revision {})",
            r.policy.task_type, r.policy.revision
        )
    })?;
    Ok(ExitCode::SUCCESS)
}

// ---- pools and demand (week 7, design decision 19) -------------------------

#[derive(serde::Deserialize)]
struct PoolView {
    name: String,
    pool: Value,
    revision: u64,
}

/// One line per pool: name, provider, size limits, capabilities, labels.
fn pool_line(view: &PoolView) -> String {
    let pool = &view.pool;
    let text = |v: &Value| v.as_str().unwrap_or("?").to_owned();
    let list = |v: &Value| {
        v.as_array()
            .map(|a| a.iter().map(text).collect::<Vec<_>>().join(","))
            .unwrap_or_default()
    };
    let scale = &pool["scale"];
    let mut line = format!(
        "{:<20} {:<8} min {} max {}  {}",
        view.name,
        text(&pool["provider"]),
        scale["min"],
        scale["max"],
        list(&pool["worker"]["capabilities"]),
    );
    if let Some(labels) = pool["worker"]["labels"].as_object()
        && !labels.is_empty()
    {
        let labels = labels
            .iter()
            .map(|(k, v)| format!("{k}={}", text(v)))
            .collect::<Vec<_>>()
            .join(",");
        line.push_str(&format!("  [{labels}]"));
    }
    line
}

pub async fn pool_list(remote: Remote) -> anyhow::Result<ExitCode> {
    let client = Client::new(&remote)?;
    let reply = client.fetch(Method::GET, "/pools", &[], None).await?;
    client.print(&reply, |pools: Vec<PoolView>| {
        if pools.is_empty() {
            return "no pools".to_owned();
        }
        pools.iter().map(pool_line).collect::<Vec<_>>().join("\n")
    })?;
    Ok(ExitCode::SUCCESS)
}

#[derive(serde::Deserialize)]
struct PoolDetail {
    #[serde(flatten)]
    view: PoolView,
    events: Vec<Event>,
}

pub async fn pool_show(args: PoolShowArgs) -> anyhow::Result<ExitCode> {
    let client = Client::new(&args.remote)?;
    let path = format!("/pools/{}", args.name);
    let reply = client.fetch(Method::GET, &path, &[], None).await?;
    client.print(&reply, |detail: PoolDetail| {
        let mut out = format!(
            "{}\nrevision {}\n{}\n",
            pool_line(&detail.view),
            detail.view.revision,
            serde_json::to_string_pretty(&detail.view.pool).unwrap_or_default()
        );
        for event in &detail.events {
            out.push_str(&output::event_line(event));
            out.push('\n');
        }
        out
    })?;
    Ok(ExitCode::SUCCESS)
}

#[derive(serde::Deserialize)]
struct PoolReply {
    pool: PoolView,
}

pub async fn pool_change(args: PoolChangeArgs) -> anyhow::Result<ExitCode> {
    let client = Client::new(&args.remote)?;
    let changes = crate::pool::changes(
        args.min,
        args.max,
        args.tasks_per_worker,
        args.idle_seconds,
        &args.set,
    )?;
    let mut body = json!({
        "changes": changes,
        "reason": args.reason,
        "channel": "cli",
    });
    if let Some(revision) = args.expected_revision {
        body["expected_revision"] = revision.into();
    }
    let path = format!("/pools/{}", args.name);
    let reply = client.fetch(Method::PATCH, &path, &[], Some(body)).await?;
    client.print(&reply, |r: PoolReply| {
        format!("{}\nrevision {}", pool_line(&r.pool), r.pool.revision)
    })?;
    Ok(ExitCode::SUCCESS)
}

#[derive(serde::Deserialize)]
struct DemandView {
    groups: Vec<DemandGroupView>,
    pools: Vec<PoolDemandView>,
}

#[derive(serde::Deserialize)]
struct DemandGroupView {
    task_type: String,
    requires: Vec<String>,
    queued: u64,
    claimed: u64,
    #[serde(default)]
    oldest_wait_seconds: Option<i64>,
    workers: Vec<String>,
    pools: Vec<String>,
    #[serde(default)]
    unmatched: bool,
}

#[derive(serde::Deserialize)]
struct PoolDemandView {
    pool: String,
    min: u32,
    max: u32,
    queued: u64,
    #[serde(default)]
    running: u32,
    #[serde(default)]
    asked: u32,
    #[serde(default)]
    size: u32,
    #[serde(default)]
    capped_by: Option<String>,
}

/// How a limit reads in a sentence: "capped by provider capacity".
pub fn limit_words(limit: &str) -> &str {
    match limit {
        "max" => "the pool's max",
        "max_concurrent" => "a task type's claim.max_concurrent",
        "provider" => "provider capacity",
        "budget" => "the pool's daily budget",
        "board" => "the board's --max-scaled",
        other => other,
    }
}

pub async fn demand(remote: Remote) -> anyhow::Result<ExitCode> {
    let client = Client::new(&remote)?;
    let reply = client.fetch(Method::GET, "/demand", &[], None).await?;
    client.print(&reply, |d: DemandView| {
        let mut lines = Vec::new();
        if d.groups.is_empty() {
            lines.push("nothing queued or claimed".to_owned());
        }
        for g in &d.groups {
            let requires = if g.requires.is_empty() {
                String::new()
            } else {
                format!(" [{}]", g.requires.join(", "))
            };
            let wait = g
                .oldest_wait_seconds
                .map(|s| format!(", oldest {s}s"))
                .unwrap_or_default();
            let who = if g.unmatched {
                "unmatched: no worker or pool can take these".to_owned()
            } else {
                let mut who = Vec::new();
                if !g.workers.is_empty() {
                    who.push(format!("workers {}", g.workers.join(",")));
                }
                if !g.pools.is_empty() {
                    who.push(format!("pools {}", g.pools.join(",")));
                }
                who.join("; ")
            };
            lines.push(format!(
                "{}{requires}: {} queued, {} claimed{wait}  {who}",
                g.task_type, g.queued, g.claimed
            ));
        }
        for p in &d.pools {
            let capped = p
                .capped_by
                .as_deref()
                .map(|limit| format!(", capped by {} at {}", limit_words(limit), p.size))
                .unwrap_or_default();
            lines.push(format!(
                "pool {}: {} queued, {} wanted, {} running (min {}, max {}){capped}",
                p.pool, p.queued, p.asked, p.running, p.min, p.max
            ));
        }
        lines.join("\n")
    })?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use magent_core::{LeaseId, TaskId, WorkerId};
    use time::macros::datetime;

    fn lease(last: Option<OffsetDateTime>) -> Lease {
        Lease {
            id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".parse::<LeaseId>().unwrap(),
            task: "01ARZ3NDEKTSV4RRFFQ69G5FAW".parse::<TaskId>().unwrap(),
            worker: WorkerId::from("w"),
            expires_at: datetime!(2026-12-08 10:05 UTC),
            last_heartbeat: last,
        }
    }

    #[test]
    fn heartbeats_come_at_a_third_of_the_lease() {
        let claimed = Some(datetime!(2026-12-08 10:00 UTC));
        assert_eq!(
            heartbeat_every(&lease(None), claimed),
            Duration::from_secs(100)
        );
        let beat = Some(datetime!(2026-12-08 10:04 UTC));
        assert_eq!(
            heartbeat_every(&lease(beat), claimed),
            Duration::from_secs(20)
        );
    }

    #[test]
    fn api_errors_read_the_error_body() {
        let body = br#"{"error":{"rule":"version_conflict","reason":"stale","event":"E1"}}"#;
        let failure = ApiFailure::from_body(StatusCode::CONFLICT, body);
        assert_eq!(
            failure.to_string(),
            "409 version_conflict: stale (recorded as event E1)"
        );
        let failure = ApiFailure::from_body(StatusCode::BAD_GATEWAY, b"upstream down");
        assert_eq!(failure.to_string(), "502 http: upstream down");
    }
}
