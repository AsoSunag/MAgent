//! The command line, as clap parses it.

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{ArgGroup, Args, Parser, Subcommand};
use magent_core::{LeaseId, TaskId, WorkerId};
use serde_json::Value;

/// A task board where agents and humans are interchangeable workers.
#[derive(Debug, Parser)]
#[command(name = "board", version)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Top,
}

#[derive(Debug, Subcommand)]
pub enum Top {
    /// Run the board: the HTTP API and the lease sweeper.
    Serve(ServeArgs),
    /// Create, read and change tasks.
    Task(TaskArgs),
    /// What this token may do next: tasks to claim, results to review.
    Inbox(Remote),
    /// Claim a task, as an agent or a person; prints the lease.
    Claim(ClaimArgs),
    /// Keep a lease alive; the first heartbeat starts the task.
    Heartbeat(HeartbeatArgs),
    /// Hand a claimed task back to the queue.
    Release(LeaseArgs),
    /// Submit a claimed task's result.
    Submit(SubmitArgs),
    /// Accept a result awaiting approval: the task is done.
    Approve(ApproveArgs),
    /// Send a result awaiting approval back to the queue, with feedback.
    Reject(RejectArgs),
    /// Redact and upload Claude Code session transcripts to a claim.
    Transcript(TranscriptArgs),
    /// Mask secrets in any text: reads stdin, writes it to stdout with the
    /// transcript redaction's rules applied.
    Redact(RedactStdinArgs),
    /// Register workers and change them: the admin token's commands.
    Worker(WorkerArgs),
    /// Check the tasks, workers, policies and pools tables against the
    /// event log, or rebuild them.
    Replay(ReplayArgs),
    /// The task types' policies, as the board's event log holds them.
    Policy(PolicyArgs),
    /// The pools of workers a scaler may start, as the board's event log
    /// holds them.
    Pool(PoolArgs),
    /// The queued and claimed work, grouped by task type and requirements,
    /// with the workers and pools that could take it.
    Demand(Remote),
    /// Approval and rework rates per task type and worker version, read
    /// from the event log.
    Metrics(MetricsArgs),
    /// Whether a board answers at its URL: exits 0 if it does. Needs no
    /// token; the Compose health check runs it.
    Health(HealthArgs),
    /// Run the autoscaler: start and stop the pools' workers from the
    /// queue, through their providers, with a scaler's token.
    Scale(ScaleArgs),
    /// Run the board and the autoscaler together on this machine, with the
    /// process provider: `board up` and pools/*.yaml run every role, and
    /// nothing idles when the queue is empty.
    Up(Box<UpArgs>),
    /// Answer one provider request on stdin: the providers built into the
    /// board, which the scaler runs.
    #[command(hide = true)]
    Provider(ProviderArgs),
}

/// The limits and settings the scaler takes, for `board scale` and `board
/// up` alike.
#[derive(Debug, Clone, Args)]
pub struct ScaleOptions {
    /// What this machine lets the scaler use: scale.yaml in the current
    /// folder by default, if it is there.
    #[arg(long = "scale-config", value_name = "PATH")]
    pub config: Option<PathBuf>,
    /// The most instances the process provider runs, all pools together.
    /// Lowers scale.yaml's figure, never raises it.
    #[arg(long, value_name = "N")]
    pub max_instances: Option<u32>,
    /// The CPUs the process provider may use. Lowers what was detected.
    #[arg(long, value_name = "N")]
    pub cpus: Option<f64>,
    /// The memory the process provider may use, such as 6G. Lowers what was
    /// detected.
    #[arg(long, value_name = "AMOUNT")]
    pub memory: Option<String>,
    /// Where the providers keep their state: the instances they run, their
    /// logs and their tokens.
    #[arg(long, value_name = "DIR")]
    pub state_dir: Option<PathBuf>,
    /// How often the scaler looks at the queue, in milliseconds.
    #[arg(long, default_value_t = 2000, value_parser = clap::value_parser!(u64).range(100..))]
    pub interval_ms: u64,
    /// How long a stopped instance has to finish, in seconds, before it is
    /// killed.
    #[arg(long, default_value_t = 10)]
    pub grace_seconds: u64,
    /// Scale only this pool. Repeatable; every pool the token may scale if
    /// none is given.
    #[arg(long = "pool", value_name = "NAME")]
    pub scale_pools: Vec<String>,
}

#[derive(Debug, Args)]
pub struct ScaleArgs {
    #[command(flatten)]
    pub remote: Remote,
    #[command(flatten)]
    pub options: ScaleOptions,
    /// The board URL instances join and work through, when it is not the
    /// one the scaler uses.
    #[arg(long, value_name = "URL")]
    pub instance_url: Option<String>,
    /// Look once, make the changes it calls for, and exit.
    #[arg(long)]
    pub once: bool,
    /// Stop every instance and disable its slot on the way out.
    #[arg(long)]
    pub stop_on_exit: bool,
}

#[derive(Debug, Args)]
pub struct UpArgs {
    #[command(flatten)]
    pub serve: ServeArgs,
    #[command(flatten)]
    pub scale: ScaleOptions,
    /// The scaler's worker id. `board up` registers it if it is new, lets
    /// it scale every pool, and gives it a new token at each start.
    #[arg(long, default_value = "scaler")]
    pub scaler_id: String,
}

#[derive(Debug, Args)]
pub struct ProviderArgs {
    /// The built-in provider: process, docker or fake.
    pub name: String,
}

/// Where the board is and who is asking. Global, so it may come before or
/// after the subcommand.
#[derive(Debug, Clone, Args)]
pub struct Remote {
    /// The board's base URL.
    #[arg(
        long,
        env = "BOARD_URL",
        default_value = "http://127.0.0.1:7700",
        global = true
    )]
    pub url: String,
    /// Bearer token: the admin token `board serve` printed, or a worker's.
    #[arg(long, env = "BOARD_TOKEN", hide_env_values = true, global = true)]
    pub token: Option<String>,
    /// Read the token from this file instead of --token; `board worker
    /// join` writes the worker's token to it.
    #[arg(long, env = "BOARD_TOKEN_FILE", value_name = "PATH", global = true)]
    pub token_file: Option<PathBuf>,
    /// Allow a plain http:// board URL that is not this machine. Tokens
    /// then cross the network in the clear: only for a network private to
    /// you, such as Docker Compose's.
    #[arg(long, env = "BOARD_INSECURE", global = true, action = clap::ArgAction::SetTrue, value_parser = clap::builder::BoolishValueParser::new())]
    pub insecure: bool,
    /// Also trust this certificate authority (PEM) for the board's TLS, as
    /// `board worker join` pinned it.
    #[arg(long, env = "BOARD_CA_CERT", value_name = "PATH", global = true)]
    pub ca_cert: Option<PathBuf>,
    /// Print the API's JSON answer, one line, instead of a summary.
    #[arg(long, global = true)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// The SQLite database file, created if missing.
    #[arg(long, default_value = "board.sqlite")]
    pub db: PathBuf,
    /// The directory of task type policies.
    #[arg(long, default_value = "policies")]
    pub policies: PathBuf,
    /// The directory of pool files, one per pool. They seed the board's
    /// pools the way policy files seed its types; a missing directory
    /// seeds none.
    #[arg(long, default_value = "pools")]
    pub pools: PathBuf,
    /// Where uploaded session transcripts are kept. Defaults to the
    /// database's name with a .data extension, such as board.data.
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    /// Address to listen on; port 0 picks a free one.
    #[arg(long, default_value = "127.0.0.1:7700")]
    pub addr: SocketAddr,
    /// How often the lease sweeper looks for expired leases, in milliseconds.
    #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u64).range(1..))]
    pub sweep_ms: u64,
    /// Write the admin token a new database issues to this file, readable
    /// only by this user, instead of printing it. Docker Compose uses it;
    /// a later start, which issues no token, leaves the file as it is.
    #[arg(long, value_name = "PATH")]
    pub admin_token_file: Option<PathBuf>,
    /// A person who may create task types and change rungs, by the person
    /// id their human and copilot workers act as (the worker's owner).
    /// Repeatable, or comma-separated in BOARD_ADMINS. The admin token
    /// always may.
    #[arg(
        long = "admin",
        value_name = "PERSON",
        env = "BOARD_ADMINS",
        value_delimiter = ','
    )]
    pub admins: Vec<String>,
    /// A TLS proxy in front of the board, by address or network, trusted
    /// to name the client in X-Forwarded-For for the rate limits; it must
    /// overwrite that header and X-Forwarded-Proto, not pass on the
    /// client's. Repeatable, or comma-separated in BOARD_TRUSTED_PROXIES.
    #[arg(
        long = "trusted-proxy",
        value_name = "CIDR",
        env = "BOARD_TRUSTED_PROXIES",
        value_delimiter = ','
    )]
    pub trusted_proxies: Vec<magent_server::Cidr>,
    /// The certificate authority of the TLS proxy in front of the board,
    /// as PEM, when it has its own (Caddy's on a LAN). Served at
    /// GET /tls/root.pem, and its fingerprint is shown with each invite so
    /// `board worker join` can pin it. Read when asked, so the proxy may
    /// create it after the board starts.
    #[arg(long, value_name = "PATH", env = "BOARD_TLS_ROOT")]
    pub tls_root: Option<PathBuf>,
    /// Where people view traces, such as Jaeger's UI at
    /// http://127.0.0.1:16686: the web UI's task page links a traced run
    /// to <URL>/trace/<trace id>. An http:// or https:// URL.
    #[arg(long, value_name = "URL", env = "BOARD_TRACE_UI", value_parser = trace_ui_url)]
    pub trace_ui: Option<String>,
    /// The most scaled workers that may run at once over every pool: a
    /// safety net under each pool's own limits. A slot start past it is
    /// refused, and demand shows it as the `board` limit.
    #[arg(long, value_name = "N", env = "BOARD_MAX_SCALED")]
    pub max_scaled: Option<u32>,
}

/// `--trace-ui`: an absolute http or https URL, so the page never links
/// to a `javascript:` or other scheme.
fn trace_ui_url(value: &str) -> Result<String, String> {
    let value = value.trim();
    let rest = value
        .strip_prefix("http://")
        .or_else(|| value.strip_prefix("https://"))
        .ok_or("the trace UI must be an http:// or https:// URL")?;
    if rest.is_empty() || rest.starts_with('/') || value.chars().any(char::is_whitespace) {
        return Err("the trace UI must be an http:// or https:// URL with a host".into());
    }
    Ok(value.trim_end_matches('/').to_owned())
}

#[derive(Debug, Args)]
pub struct TaskArgs {
    #[command(flatten)]
    pub remote: Remote,
    #[command(subcommand)]
    pub command: TaskCommand,
}

#[derive(Debug, Subcommand)]
pub enum TaskCommand {
    /// Create a task.
    Create(CreateArgs),
    /// List tasks, oldest first.
    List {
        /// Only tasks in this state.
        #[arg(long, value_parser = STATES)]
        state: Option<String>,
        /// Only tasks of this type.
        #[arg(long = "type")]
        task_type: Option<String>,
    },
    /// Show one task.
    Show { id: TaskId },
    /// Show a task's events, refusals included.
    Events { id: TaskId },
    /// Show a pipeline run and every task below it, with their states.
    Tree { id: TaskId },
    /// Change a task's title, inputs or priority while it is not claimed.
    Update(UpdateArgs),
    /// Cancel a task; a claimed one loses its lease.
    Cancel {
        id: TaskId,
        #[arg(long)]
        reason: Option<String>,
        /// The version the cancel is based on; a stale one is refused (409).
        /// Without it the task is cancelled whatever its version.
        #[arg(long)]
        expected_version: Option<u64>,
    },
    /// Add a comment to a task.
    Comment { id: TaskId, body: String },
}

const STATES: [&str; 7] = [
    "blocked",
    "queued",
    "claimed",
    "in_progress",
    "awaiting_approval",
    "done",
    "cancelled",
];

#[derive(Debug, Args)]
pub struct Inputs {
    /// An input as a string: `--input range=v1.2..v1.3`. Repeatable.
    #[arg(long = "input", value_name = "KEY=VALUE", value_parser = string_input)]
    pub string_inputs: Vec<(String, Value)>,
    /// An input as JSON: `--input-json langs='["fr","de"]'`. Repeatable.
    #[arg(long = "input-json", value_name = "KEY=JSON", value_parser = json_input)]
    pub json_inputs: Vec<(String, Value)>,
}

impl Inputs {
    pub fn is_empty(&self) -> bool {
        self.string_inputs.is_empty() && self.json_inputs.is_empty()
    }

    /// Every input, `--input` first, in the order given.
    pub fn pairs(&self) -> impl Iterator<Item = &(String, Value)> {
        self.string_inputs.iter().chain(&self.json_inputs)
    }
}

#[derive(Debug, Args)]
pub struct CreateArgs {
    /// The task type; names a policy file.
    #[arg(long = "type")]
    pub task_type: String,
    /// Defaults to the type followed by the inputs.
    #[arg(long)]
    pub title: Option<String>,
    #[command(flatten)]
    pub inputs: Inputs,
    /// Higher is claimed first within a type.
    #[arg(long, default_value_t = 0, allow_negative_numbers = true)]
    pub priority: i32,
    /// A task that must be done first. Repeatable.
    #[arg(long = "dep", value_name = "TASK")]
    pub deps: Vec<TaskId>,
    /// The pipeline task that spawned this one.
    #[arg(long, value_name = "TASK")]
    pub parent: Option<TaskId>,
    /// A repeated key returns the task the first create made.
    #[arg(long)]
    pub idempotency_key: Option<String>,
    /// The `source.system` recorded on the task.
    #[arg(long, default_value = "cli")]
    pub source: String,
    /// A requirement on the claiming worker's labels, added to the type's
    /// own (week 7): gpu=true, "region in (eu, fr)", gpu or !gpu.
    /// Repeatable; it can only narrow who may claim.
    #[arg(long = "require", value_name = "REQUIREMENT", value_parser = requirement)]
    pub requires: Vec<String>,
}

#[derive(Debug, Args)]
pub struct UpdateArgs {
    pub id: TaskId,
    /// The version the change is based on; a stale one is refused (409).
    /// Defaults to the version read just before the update.
    #[arg(long)]
    pub expected_version: Option<u64>,
    #[arg(long)]
    pub title: Option<String>,
    /// Inputs given here are merged into the task's current inputs.
    #[command(flatten)]
    pub inputs: Inputs,
    #[arg(long, allow_negative_numbers = true)]
    pub priority: Option<i32>,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("target").required(true).args(["id", "task_type"])))]
pub struct ClaimArgs {
    #[command(flatten)]
    pub remote: Remote,
    /// Claim this task.
    pub id: Option<TaskId>,
    /// Or claim the next queued task of this type, highest priority first,
    /// that the worker's labels match. Repeatable: the next of any of them.
    #[arg(long = "type")]
    pub task_type: Vec<String>,
    /// Keep the lease alive with heartbeats until interrupted, then release
    /// it. Starts the task with the first heartbeat.
    #[arg(long)]
    pub hold: bool,
    #[command(flatten)]
    pub version: VersionArg,
}

/// The version a worker runs, reported with a claim or a heartbeat.
#[derive(Debug, Clone, Args)]
pub struct VersionArg {
    /// Report the version this worker runs; one that differs from the
    /// registry's is recorded (`worker_version_changed`) before the command.
    #[arg(long = "worker-version", value_name = "VERSION")]
    pub worker_version: Option<String>,
}

#[derive(Debug, Args)]
pub struct LeaseArgs {
    #[command(flatten)]
    pub remote: Remote,
    pub lease: LeaseId,
}

#[derive(Debug, Args)]
pub struct HeartbeatArgs {
    #[command(flatten)]
    pub remote: Remote,
    pub lease: LeaseId,
    #[command(flatten)]
    pub version: VersionArg,
}

#[derive(Debug, Args)]
pub struct WorkerArgs {
    #[command(flatten)]
    pub remote: Remote,
    #[command(subcommand)]
    pub command: WorkerCommand,
}

#[derive(Debug, Subcommand)]
pub enum WorkerCommand {
    /// Register a worker; prints its token, once.
    Register(RegisterArgs),
    /// List the workers.
    List,
    /// Show one worker and its events.
    Show { id: WorkerId },
    /// Disable a worker: revokes its token and releases its claims.
    Disable {
        id: WorkerId,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Enable a disabled worker. It needs a new token: rotate-token.
    Enable { id: WorkerId },
    /// Replace a worker's capabilities with the task types given.
    Can {
        id: WorkerId,
        /// A task type the worker may claim. Repeatable; none clears them.
        #[arg(value_name = "TYPE")]
        capabilities: Vec<String>,
    },
    /// Replace a worker's labels with the ones given (week 7). Labels
    /// decide which tasks it may claim, so the change needs a reason.
    Labels {
        id: WorkerId,
        /// A label, such as gpu=true. Repeatable; none clears them.
        #[arg(value_name = "KEY=VALUE", value_parser = label)]
        labels: Vec<(String, String)>,
        /// Why, for the worker's history.
        #[arg(long)]
        reason: String,
    },
    /// Issue a worker a new token, revoking the old; prints it, once.
    RotateToken { id: WorkerId },
    /// Invite a worker on another machine: prints a one-time join code,
    /// valid 15 minutes, instead of a token. Registers the worker first
    /// when --kind and --owner are given.
    Invite(InviteArgs),
    /// On the worker's machine: trade a join code for the worker's token
    /// and write it to a file only you can read. The token is never shown.
    Join(JoinArgs),
    /// The tasks a worker holds now, and the ones it held before with how
    /// they ended.
    Tasks {
        id: WorkerId,
        /// How many past claims to show, newest first.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

#[derive(Debug, Args)]
pub struct InviteArgs {
    pub id: WorkerId,
    /// Register a new worker of this kind first.
    #[arg(long, value_parser = ["agent", "human", "copilot", "connector"], requires = "owner")]
    pub kind: Option<String>,
    /// The person responsible for the new worker.
    #[arg(long, requires = "kind")]
    pub owner: Option<String>,
    /// A task type the new worker may claim. Repeatable.
    #[arg(long = "can", value_name = "TYPE", requires = "kind")]
    pub capabilities: Vec<String>,
    /// A label of the new worker, such as gpu=true. Repeatable.
    #[arg(long = "label", value_name = "KEY=VALUE", value_parser = label, requires = "kind")]
    pub labels: Vec<(String, String)>,
    /// The version the new worker runs.
    #[arg(long, default_value = "0.1.0")]
    pub version: String,
    /// The board's address as the worker's machine reaches it, for the
    /// join command printed; defaults to --url.
    #[arg(long, value_name = "URL")]
    pub join_url: Option<String>,
}

#[derive(Debug, Args)]
pub struct JoinArgs {
    /// The join code `board worker invite` printed. Works once.
    #[arg(long, env = "BOARD_JOIN_CODE", hide_env_values = true)]
    pub code: String,
    /// The SHA-256 fingerprint of the board's certificate authority, as
    /// the invite showed it: pins a board whose TLS proxy has its own
    /// authority (Caddy on a LAN).
    #[arg(long, value_name = "SHA256")]
    pub fingerprint: Option<String>,
}

#[derive(Debug, Args)]
pub struct RegisterArgs {
    /// The worker's id: letters, digits, dots, dashes and underscores.
    /// Defaults to OWNER-KIND, such as gautier-agent.
    #[arg(long)]
    pub id: Option<WorkerId>,
    #[arg(long, value_parser = ["agent", "human", "copilot", "connector", "scaler"])]
    pub kind: String,
    /// The person responsible; a human or copilot worker acts as them.
    #[arg(long)]
    pub owner: String,
    /// A task type the worker may claim, or for a scaler a pool it may
    /// scale. Repeatable.
    #[arg(long = "can", value_name = "TYPE")]
    pub capabilities: Vec<String>,
    /// A label, such as gpu=true or net=internal: a fact about the worker
    /// that tasks can require. Repeatable.
    #[arg(long = "label", value_name = "KEY=VALUE", value_parser = label)]
    pub labels: Vec<(String, String)>,
    /// The version the worker runs.
    #[arg(long, default_value = "0.1.0")]
    pub version: String,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("payload").required(true).args(["result", "result_file"])))]
pub struct SubmitArgs {
    #[command(flatten)]
    pub remote: Remote,
    pub lease: LeaseId,
    /// The result, as JSON; checked against the type's output schema.
    #[arg(long, value_parser = json_value)]
    pub result: Option<Value>,
    /// Or read the result's JSON from a file.
    #[arg(long, visible_alias = "file")]
    pub result_file: Option<PathBuf>,
    /// Attach every transcript uploaded on this claim without asking.
    #[arg(long, conflicts_with = "no_transcripts")]
    pub yes: bool,
    /// Attach none of them: they are deleted from the board.
    #[arg(long)]
    pub no_transcripts: bool,
}

#[derive(Debug, Args)]
pub struct TranscriptArgs {
    #[command(subcommand)]
    pub command: TranscriptCommand,
}

#[derive(Debug, Subcommand)]
pub enum TranscriptCommand {
    /// For Claude Code's SessionEnd hook: read the hook JSON on stdin,
    /// redact the session's transcript and upload it to the claim found
    /// from the session's directory. No claim there: does nothing.
    Hook,
    /// Redact and upload a transcript file to the claim found from here.
    Attach(AttachArgs),
    /// Print a transcript as it would be uploaded, redacted; the counts go
    /// to stderr.
    Redact(RedactArgs),
}

#[derive(Debug, Args)]
pub struct AttachArgs {
    /// The transcript, JSON lines as Claude Code writes them.
    pub file: PathBuf,
    /// The session's name; defaults to the file name without extension.
    #[arg(long)]
    pub session: Option<String>,
    /// The claim context to use instead of the nearest .magent/claim.json.
    #[arg(long)]
    pub claim: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct RedactArgs {
    pub file: PathBuf,
}

#[derive(Debug, Args)]
pub struct RedactStdinArgs {
    /// Also print how many secrets of each kind came out, to stderr.
    #[arg(long)]
    pub summary: bool,
}

#[derive(Debug, Args)]
pub struct ApproveArgs {
    #[command(flatten)]
    pub remote: Remote,
    pub id: TaskId,
}

#[derive(Debug, Args)]
pub struct RejectArgs {
    #[command(flatten)]
    pub remote: Remote,
    pub id: TaskId,
    /// Why, for the next attempt: shown on the task until the next review.
    #[arg(long)]
    pub feedback: String,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("mode").required(true).args(["check", "rebuild"])))]
pub struct ReplayArgs {
    /// The SQLite database file.
    #[arg(long, default_value = "board.sqlite")]
    pub db: PathBuf,
    /// Compare the tasks table with the fold of the log; exit 1 if they differ.
    #[arg(long)]
    pub check: bool,
    /// Throw the tasks table away and fold it again from the log.
    #[arg(long)]
    pub rebuild: bool,
}

#[derive(Debug, Args)]
pub struct PolicyArgs {
    #[command(subcommand)]
    pub command: PolicyCommand,
}

#[derive(Debug, Subcommand)]
pub enum PolicyCommand {
    /// Write the board's policies as policy files, one per task type, so
    /// git keeps a copy of what the log holds. Reads the database
    /// read-only, so it runs beside the server.
    Export(PolicyExportArgs),
    /// Create a task type on a running board from the chore template:
    /// people create it, a person or their copilot claims it, and another
    /// person approves it. Admin people only (`board serve --admin`).
    Create(PolicyCreateArgs),
    /// Move a task type to another rung of the autonomy ladder on a running
    /// board. The board records your reason and the type's approval and
    /// rework counts. Admin people only.
    Rung(PolicyRungArgs),
    /// Set how many tasks of a type may be claimed at once, whoever claims
    /// them, or `none` for no limit: for a type that calls a rate-limited
    /// API, say. Admin people only.
    MaxConcurrent(PolicyMaxConcurrentArgs),
}

#[derive(Debug, Args)]
pub struct PolicyCreateArgs {
    #[command(flatten)]
    pub remote: Remote,
    /// The new type's name: lowercase letters, digits, `-`, `_` and `.`.
    #[arg(value_name = "TYPE")]
    pub name: String,
    /// The rung it starts on. L0 to L2 wait for a person's approval; L3
    /// and L4 need --output-schema.
    #[arg(long, value_parser = RUNGS, default_value = "L0")]
    pub rung: String,
    /// What the type is for, in a sentence.
    #[arg(long)]
    pub description: Option<String>,
    /// A file holding the JSON Schema of a task's inputs. Defaults to any
    /// object.
    #[arg(long, value_name = "FILE")]
    pub input_schema: Option<PathBuf>,
    /// A file holding the JSON Schema of a result.
    #[arg(long, value_name = "FILE")]
    pub output_schema: Option<PathBuf>,
    /// Why, for the type's history.
    #[arg(long)]
    pub reason: String,
}

#[derive(Debug, Args)]
pub struct PolicyRungArgs {
    #[command(flatten)]
    pub remote: Remote,
    #[arg(value_name = "TYPE")]
    pub task_type: String,
    /// The rung to move it to.
    #[arg(value_name = "RUNG", value_parser = RUNGS)]
    pub to: String,
    /// Why, for the type's history: what the ladder shows, say.
    #[arg(long)]
    pub reason: String,
    /// The policy's revision you decided on (`GET /policies`): refused if
    /// someone changed the type since.
    #[arg(long)]
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Args)]
pub struct PolicyMaxConcurrentArgs {
    #[command(flatten)]
    pub remote: Remote,
    #[arg(value_name = "TYPE")]
    pub task_type: String,
    /// Claims at once, from 1, or `none` to take the limit away.
    #[arg(value_name = "MAX")]
    pub max: String,
    /// Why, for the type's history.
    #[arg(long)]
    pub reason: String,
    /// The policy's revision you decided on: refused if someone changed the
    /// type since.
    #[arg(long)]
    pub expected_revision: Option<u64>,
}

const RUNGS: [&str; 5] = ["L0", "L1", "L2", "L3", "L4"];

#[derive(Debug, Args)]
pub struct PoolArgs {
    #[command(subcommand)]
    pub command: PoolCommand,
}

#[derive(Debug, Subcommand)]
pub enum PoolCommand {
    /// Every pool on the board, with its provider, capabilities, labels
    /// and size limits.
    List(Remote),
    /// One pool as the board holds it, and its history.
    Show(PoolShowArgs),
    /// Change a pool on a running board: its size limits, or any field with
    /// --set. The board records who, why and the channel. Admin people only
    /// (`board serve --admin`).
    Change(PoolChangeArgs),
    /// Write the board's pools as pool files, one per pool, so git keeps a
    /// copy of what the log holds. Reads the database read-only, so it
    /// runs beside the server.
    Export(PoolExportArgs),
}

#[derive(Debug, Args)]
pub struct PoolShowArgs {
    #[command(flatten)]
    pub remote: Remote,
    #[arg(value_name = "POOL")]
    pub name: String,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("change").required(true).multiple(true)
    .args(["min", "max", "tasks_per_worker", "idle_seconds", "set"])))]
pub struct PoolChangeArgs {
    #[command(flatten)]
    pub remote: Remote,
    #[arg(value_name = "POOL")]
    pub name: String,
    /// The fewest instances to keep running (scale.min).
    #[arg(long)]
    pub min: Option<u32>,
    /// The most instances (scale.max).
    #[arg(long)]
    pub max: Option<u32>,
    /// Queued tasks one instance takes on (scale.tasks_per_worker).
    #[arg(long)]
    pub tasks_per_worker: Option<u32>,
    /// Stop an instance idle this long (scale.idle_seconds).
    #[arg(long)]
    pub idle_seconds: Option<u64>,
    /// Any other field, by its dotted path in the pool file, as
    /// PATH=VALUE: `worker.labels.gpu=true`, `scale.cooldown_seconds=60`.
    /// VALUE is read as JSON when it is valid JSON, else as text; `null`
    /// removes the field. Repeatable.
    #[arg(long, value_name = "PATH=VALUE")]
    pub set: Vec<String>,
    /// Why, for the pool's history.
    #[arg(long)]
    pub reason: String,
    /// The pool's revision you decided on (`board pool show`): refused if
    /// someone changed the pool since.
    #[arg(long)]
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Args)]
pub struct PoolExportArgs {
    /// The SQLite database file.
    #[arg(long, default_value = "board.sqlite")]
    pub db: PathBuf,
    /// Where to write `<pool>.yaml`, replacing a file of that name; `-`
    /// prints every pool to stdout instead, as YAML documents.
    #[arg(long, default_value = "pools")]
    pub dir: PathBuf,
    /// Only this pool.
    #[arg(long = "pool", value_name = "POOL")]
    pub pool: Option<String>,
}

#[derive(Debug, Args)]
pub struct PolicyExportArgs {
    /// The SQLite database file.
    #[arg(long, default_value = "board.sqlite")]
    pub db: PathBuf,
    /// Where to write `<type>.yaml`, replacing a file of that name; `-`
    /// prints every policy to stdout instead, as YAML documents.
    #[arg(long, default_value = "policies")]
    pub dir: PathBuf,
    /// Only this task type.
    #[arg(long = "type", value_name = "TYPE")]
    pub task_type: Option<String>,
}

#[derive(Debug, Args)]
pub struct MetricsArgs {
    /// The SQLite database file.
    #[arg(long, default_value = "board.sqlite")]
    pub db: PathBuf,
    /// Only this task type.
    #[arg(long = "type", value_name = "TYPE")]
    pub task_type: Option<String>,
    /// Print the report as one line of JSON instead of tables.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct HealthArgs {
    /// The board's base URL.
    #[arg(long, env = "BOARD_URL", default_value = "http://127.0.0.1:7700")]
    pub url: String,
    /// Allow a plain http:// URL that is not this machine.
    #[arg(long, env = "BOARD_INSECURE", action = clap::ArgAction::SetTrue, value_parser = clap::builder::BoolishValueParser::new())]
    pub insecure: bool,
    /// Also trust this certificate authority (PEM) for the board's TLS.
    #[arg(long, env = "BOARD_CA_CERT", value_name = "PATH")]
    pub ca_cert: Option<PathBuf>,
}

fn split(raw: &str) -> Result<(&str, &str), String> {
    match raw.split_once('=') {
        Some((key, value)) if !key.is_empty() => Ok((key, value)),
        _ => Err(format!("expected KEY=VALUE, got {raw:?}")),
    }
}

fn string_input(raw: &str) -> Result<(String, Value), String> {
    let (key, value) = split(raw)?;
    Ok((key.to_owned(), Value::String(value.to_owned())))
}

fn json_input(raw: &str) -> Result<(String, Value), String> {
    let (key, value) = split(raw)?;
    Ok((key.to_owned(), json_value(value)?))
}

fn json_value(raw: &str) -> Result<Value, String> {
    serde_json::from_str(raw).map_err(|e| format!("not valid JSON: {e}"))
}

/// A requirement such as `gpu=true`, checked as the board checks it and
/// passed on as written.
fn requirement(raw: &str) -> Result<String, String> {
    raw.parse::<magent_core::Requirement>()?;
    Ok(raw.trim().to_owned())
}

/// A `KEY=VALUE` label, checked as the board checks it.
fn label(raw: &str) -> Result<(String, String), String> {
    magent_core::parse_label(raw)
}

/// The labels given on the command line, as the board takes them: each
/// key once.
pub fn labels(pairs: &[(String, String)]) -> anyhow::Result<magent_core::Labels> {
    let mut labels = magent_core::Labels::new();
    for (key, value) in pairs {
        if labels.insert(key.clone(), value.clone()).is_some() {
            anyhow::bail!("label {key} is given twice");
        }
    }
    Ok(labels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use serde_json::json;

    #[test]
    fn the_command_line_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn the_trace_ui_is_an_http_url_with_a_host() {
        assert_eq!(
            trace_ui_url("http://127.0.0.1:16686/").unwrap(),
            "http://127.0.0.1:16686"
        );
        assert_eq!(
            trace_ui_url("https://jaeger.example.com/jaeger").unwrap(),
            "https://jaeger.example.com/jaeger"
        );
        for bad in [
            "javascript:alert(1)",
            "ftp://host",
            "127.0.0.1:16686",
            "http://",
            "https:///x",
            "http://a b",
        ] {
            assert!(trace_ui_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn inputs_split_on_the_first_equals_sign() {
        assert_eq!(
            string_input("range=v1.2..v1.3").unwrap(),
            ("range".to_owned(), json!("v1.2..v1.3"))
        );
        assert_eq!(
            string_input("expr=a=b").unwrap(),
            ("expr".to_owned(), json!("a=b"))
        );
        assert_eq!(string_input("empty=").unwrap().1, json!(""));
        assert!(string_input("noequals").is_err());
        assert!(string_input("=value").is_err());
    }

    #[test]
    fn json_inputs_are_parsed() {
        assert_eq!(
            json_input(r#"langs=["fr","de"]"#).unwrap().1,
            json!(["fr", "de"])
        );
        assert_eq!(json_input("n=3").unwrap().1, json!(3));
        assert!(json_input("n=not json").is_err());
    }

    #[test]
    fn claim_needs_a_task_or_a_type() {
        assert!(Cli::try_parse_from(["board", "claim"]).is_err());
        assert!(Cli::try_parse_from(["board", "claim", "--type", "t"]).is_ok());
        let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        assert!(Cli::try_parse_from(["board", "claim", id, "--type", "t"]).is_err());
    }

    #[test]
    fn reject_needs_feedback_and_submit_takes_a_file() {
        let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        assert!(Cli::try_parse_from(["board", "reject", id]).is_err());
        assert!(Cli::try_parse_from(["board", "reject", id, "--feedback", "why"]).is_ok());
        assert!(Cli::try_parse_from(["board", "approve", id]).is_ok());
        let cli = Cli::try_parse_from(["board", "submit", id, "--file", "r.json"]).unwrap();
        let Top::Submit(submit) = cli.command else {
            panic!("not a submit")
        };
        assert_eq!(submit.result_file, Some(PathBuf::from("r.json")));
    }

    #[test]
    fn transcript_commands_parse() {
        assert!(Cli::try_parse_from(["board", "transcript", "hook"]).is_ok());
        assert!(Cli::try_parse_from(["board", "transcript", "attach", "s.jsonl"]).is_ok());
        assert!(Cli::try_parse_from(["board", "transcript", "redact", "s.jsonl"]).is_ok());
        let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let both = [
            "board",
            "submit",
            id,
            "--result",
            "{}",
            "--yes",
            "--no-transcripts",
        ];
        assert!(Cli::try_parse_from(both).is_err());
    }

    #[test]
    fn replay_needs_check_or_rebuild() {
        assert!(Cli::try_parse_from(["board", "replay"]).is_err());
        assert!(Cli::try_parse_from(["board", "replay", "--check"]).is_ok());
        assert!(Cli::try_parse_from(["board", "replay", "--check", "--rebuild"]).is_err());
    }

    #[test]
    fn remote_options_go_before_or_after_the_subcommand() {
        let cli =
            Cli::try_parse_from(["board", "task", "--json", "list", "--url", "http://x"]).unwrap();
        let Top::Task(args) = cli.command else {
            panic!("not a task command")
        };
        assert!(args.remote.json);
        assert_eq!(args.remote.url, "http://x");
    }

    #[test]
    fn create_takes_both_kinds_of_input_next_to_json_output() {
        let cli = Cli::try_parse_from([
            "board",
            "task",
            "create",
            "--type",
            "t",
            "--input",
            "a=1",
            "--input-json",
            "b=1",
            "--json",
        ])
        .unwrap();
        let Top::Task(TaskArgs {
            remote,
            command: TaskCommand::Create(create),
        }) = cli.command
        else {
            panic!("not a create")
        };
        assert!(remote.json);
        let inputs: Vec<_> = create.inputs.pairs().cloned().collect();
        assert_eq!(
            inputs,
            [("a".to_owned(), json!("1")), ("b".to_owned(), json!(1))]
        );
    }
}
