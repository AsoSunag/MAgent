use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use magent_core::{
    ADMIN_ID, Actor, Autonomy, ClaimTarget, Command, Ctx, Event, EventKind, Labels, LeaseId,
    NewTask, PolicyRecord, PoolRecord, Rejection, Task, TaskId, TaskState, TokenId, Worker,
    WorkerId, WorkerKind, WorkerStatus, child_key, decide, decide_worker, plan_children,
};
use magent_policy::{
    Decision, Denial, LoadError, Policy, PolicySet, PoolLoadError, PoolSet, Scope, authorize_as,
    check_scope, may_claim,
};
use magent_store::{
    Appended, AppendedWorker, ConcurrencyGuard, Guards, NewChild, NewEvent, SampleGuard, Store,
    StoreError, TokenOwner,
};
use time::{Duration, OffsetDateTime};
use ulid::Ulid;

use crate::clock::Clock;
use crate::limits::{Cidr, Limits};
use crate::presence::Presence;
use crate::tokens::{NewToken, hash_token};
use crate::trace::ClaimTrace;
use opentelemetry::trace::SpanContext;
use opentelemetry_sdk::trace::SdkTracer;
use std::time::SystemTime;

/// How many times [`App::handle`] runs a command that keeps losing races to
/// other writers on the same task. A lost race is decided again against the
/// task as the winner left it, which usually refuses or succeeds at once, so
/// a second attempt is nearly always the last.
pub const MAX_ATTEMPTS: usize = 5;

/// Where the server finds its files.
#[derive(Debug, Clone)]
pub struct Config {
    /// The SQLite database file, created if missing.
    pub database: PathBuf,
    /// The directory of policy files, one per task type. They seed the
    /// board: a type the log does not know yet is written to it as
    /// `policy_created` at startup, and from then on the log is the policy
    /// (week 6, design decision 16).
    pub policies: PathBuf,
    /// The directory of pool files, one per pool (week 7, design decision
    /// 19). They seed the board the same way: a pool the log does not know
    /// yet is written as `pool_created` at startup, and from then on the log
    /// is the pool. `None`, or a directory that does not exist, seeds none.
    pub pools: Option<PathBuf>,
    /// Where uploaded session transcripts are kept (D8), created on the
    /// first upload. `board serve` defaults it to the database's name with
    /// a `.data` extension.
    pub data_dir: PathBuf,
    /// The people who may create task types and change rungs (week 6,
    /// design decision 16), by the person id their human and copilot
    /// workers act as (`owner`). The admin token always may.
    pub admins: Vec<String>,
}

/// Why the server could not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Policies(#[from] LoadError),
    #[error(transparent)]
    Pools(#[from] PoolLoadError),
    /// The policies in the board's log do not load. Only a log written by a
    /// newer board, or a damaged one, gives this.
    #[error("the board's policies: {0}")]
    BoardPolicies(LoadError),
    #[error("database: {0}")]
    Store(#[from] StoreError),
}

/// A command the handler could not complete. Not a refusal: a refusal is a
/// normal [`Outcome`] and is recorded in the log.
#[derive(Debug, thiserror::Error)]
pub enum HandleError {
    /// A store call failed. [`App::handle`] already retries a command that
    /// lost a race to another writer ([`StoreError::VersionConflict`],
    /// [`StoreError::LeaseTaken`]) by reading the task again; one of those
    /// errors reaches the caller only after [`MAX_ATTEMPTS`] lost races in a
    /// row, and nothing was written. Any other store error is a fault (I/O,
    /// a damaged database), not something to retry.
    ///
    /// A lease that ends while a heartbeat is in flight is not an error: the
    /// heartbeat is refused as `lease_mismatch`, like any other lease command
    /// on a lease that is no longer live.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A transcript file could not be written or read (D8).
    #[error("data dir: {0}")]
    Io(#[from] std::io::Error),
}

/// Why a command was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The policy does not let this actor issue the command.
    Policy(Denial),
    /// The task's state, version or lease does not allow the command.
    State(Rejection),
}

impl Refusal {
    /// The rule `command_rejected` records.
    pub fn rule(&self) -> &str {
        match self {
            Refusal::Policy(denial) => denial.rule.as_str(),
            Refusal::State(rejection) => rejection.rule(),
        }
    }

    pub(crate) fn to_event(&self, command: &Command) -> EventKind {
        match self {
            Refusal::Policy(denial) => denial.to_event(command),
            Refusal::State(rejection) => rejection.to_event(command),
        }
    }
}

/// What a command did.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The command's events were appended. `events` is empty for a heartbeat
    /// after the first, which only moves the lease's expiry.
    Accepted {
        events: Vec<Event>,
        task: Option<Task>,
        /// What the same transaction wrote to other tasks: a pipeline run's
        /// children, the cancels of a cancelled task's open children, and
        /// `task_unblocked` for tasks whose deps are now done.
        cascade: Vec<Event>,
    },
    /// The command was refused and `event` (a `command_rejected`) is the only
    /// thing written; the task is as it was.
    Refused { refusal: Refusal, event: Event },
    /// A claim for the next task of a type found none queued. Nothing is
    /// written: an empty queue is not a refusal.
    NothingToClaim,
    /// A registry command's events were appended to the worker's stream.
    WorkerAccepted {
        events: Vec<Event>,
        worker: Worker,
        /// The `lease_released` events a disable wrote on the tasks the
        /// worker held.
        released: Vec<Event>,
        /// The token a register or a rotate issued: shown once, then only
        /// its hash is kept.
        token: Option<String>,
    },
    /// A create whose `idempotency_key` an earlier create already used.
    /// Nothing is written; `task` is that earlier task as it is now.
    Existing { task: Task },
    /// A policy command's event was appended to the type's policy stream,
    /// and the running board now works with the new policy.
    PolicyAccepted {
        events: Vec<Event>,
        policy: PolicyRecord,
    },
    /// A pool command's event was appended to the pool's stream (week 7).
    PoolAccepted {
        events: Vec<Event>,
        pool: PoolRecord,
    },
    /// A scaler started or stopped a pool's slot (week 7, design decision
    /// 19). `events` are what bringing the slot's worker in line wrote on
    /// its stream, if anything; `worker` is the slot's worker after them,
    /// `None` for a stop of a slot never registered. A start also issues
    /// the one-time code its instance joins with.
    SlotAccepted {
        events: Vec<Event>,
        worker: Option<Worker>,
        join: Option<crate::pools::SlotJoin>,
    },
    /// A scaler reported its provider's room for a pool (week 7, day 6).
    /// `events` is the `pool_capped` or `pool_uncapped` it set off, if the
    /// limit that binds the pool changed; `demand` the pool's share of
    /// demand with the report applied.
    CapacityAccepted {
        events: Vec<Event>,
        demand: crate::pools::PoolDemand,
    },
}

/// The id of the human an admin token acts as. Its commands are recorded
/// under this actor; its rights come from the admin scope, not the id.
pub const ADMIN_ACTOR_ID: &str = ADMIN_ID;

/// Who a request speaks for: the actor its token acts as, and what the
/// token may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    pub actor: Actor,
    pub scope: Scope,
}

impl Principal {
    /// The holder of an admin token.
    pub fn admin() -> Principal {
        Principal {
            actor: Actor::human(ADMIN_ACTOR_ID),
            scope: Scope::Admin,
        }
    }
}

/// The command handler, with the store, the policies and the clock it uses.
#[derive(Clone)]
pub struct App {
    store: Store,
    /// The policies the log holds. A policy command swaps in a new set, so
    /// a running board picks up a new type or rung at once; each command
    /// works on the set it read first.
    policies: Arc<RwLock<Arc<PolicySet>>>,
    /// Who may issue policy commands, besides the admin token.
    admins: Arc<Vec<String>>,
    /// Policy commands run one at a time: each checks the whole set as it
    /// would be after it, then swaps it in.
    policy_writes: Arc<tokio::sync::Mutex<()>>,
    clock: Arc<dyn Clock>,
    data_dir: Arc<PathBuf>,
    /// One monotonic generator for every task id the board mints, so ids
    /// keep creation order even within one millisecond: "newest first"
    /// (the inbox) and "oldest first" (the GitHub intake) sort by id.
    task_ids: Arc<Mutex<ulid::Generator>>,
    /// What startup found worth saying: the types it seeded and the files
    /// that differ from the board's policies.
    notes: Arc<Vec<String>>,
    /// The join and failed-token rate limits, and the proxies trusted to
    /// name the client (week 6, design decision 17).
    limits: Arc<Limits>,
    /// The certificate authority of the board's TLS proxy, if it has its
    /// own (`board serve --tls-root`): served at `GET /tls/root.pem` and
    /// named in invites, so a join can pin it.
    tls_root: Option<Arc<PathBuf>>,
    /// Where people view a run's trace, such as Jaeger's UI
    /// (`board serve --trace-ui`): the web UI's task page links there.
    trace_ui: Option<Arc<str>>,
    /// When each worker last reached the board, and from where: for the
    /// Workers tab, kept in memory only (week 6, day 5).
    presence: Arc<Presence>,
    /// The most scaled workers the board lets run at once, over every pool
    /// (`board serve --max-scaled`, week 7, day 6): a safety net, not
    /// board state.
    max_scaled: Option<u32>,
    /// Slot starts run one at a time: each counts the scaled workers and
    /// the pool's budget, then registers or enables its worker, and no
    /// other start may count in between (week 7, day 6).
    slot_starts: Arc<tokio::sync::Mutex<()>>,
    /// Capacity reports run one at a time: each reads the limit last
    /// recorded for its pool, then appends `pool_capped` or
    /// `pool_uncapped`, and no other report may read in between.
    capacity_reports: Arc<tokio::sync::Mutex<()>>,
    /// What each pool's provider last said it has room for, as its scaler
    /// reported it: a fact about a machine, kept in memory only.
    capacities: Arc<crate::pools::Capacities>,
    /// Wakes every reader waiting on a copilot chat when a message lands
    /// (week 7, day 7); each then reads its own claim's chat again.
    chat: Arc<tokio::sync::Notify>,
    /// The demand last computed for `GET /tasks/{id}/copilot`, so people
    /// polling their requests share one computation while the board stands
    /// still (week 7, day 7 follow-up).
    demand_cache: Arc<tokio::sync::Mutex<Option<crate::pools::CachedDemand>>>,
    /// The tracer of `board serve`, when `OTEL_EXPORTER_OTLP_ENDPOINT` is
    /// set (week 6, design decision 14); `None`, tracing is off.
    pub(crate) tracer: Option<SdkTracer>,
    /// Held while a span may start a run's trace, so a run gets one
    /// ([`crate::trace`]): a create that starts a run holds it from before
    /// its commit until its context is kept.
    pub(crate) trace_roots: Arc<tokio::sync::Mutex<()>>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("store", &self.store)
            .field("policies", &self.policies)
            .finish_non_exhaustive()
    }
}

impl App {
    /// Start up: load and check every policy file (failing fast, before
    /// the database is touched), open the database, seed the log with each
    /// type it does not know yet, then run on the policies the log holds
    /// (week 6, design decision 16). A file that differs from the log's
    /// policy of its type changes nothing: the log wins, and
    /// [`App::startup_notes`] says which files are behind. Workers are
    /// registered through the registry commands, with the admin token.
    pub async fn open(config: &Config, clock: Arc<dyn Clock>) -> Result<App, StartError> {
        let files = PolicySet::load_dir(&config.policies)?;
        let store = Store::open(&config.database).await?;
        let mut notes = Vec::new();
        let mut seeded = Vec::new();
        for policy in files.iter() {
            let task_type = policy.task_type();
            let source = files
                .source(task_type)
                .map(|path| path.display().to_string());
            let on_board = match store.policy(task_type).await? {
                Some(record) => Some(record),
                None => {
                    let event = NewEvent {
                        id: Ulid::generate(),
                        at: clock.now(),
                        actor: Actor::System,
                        kind: EventKind::PolicyCreated {
                            policy: policy.doc().clone(),
                            source: source.clone(),
                            reason: None,
                            channel: None,
                        },
                    };
                    match store.append_policy(task_type, None, vec![event]).await {
                        Ok(_) => {
                            seeded.push(task_type.to_owned());
                            None
                        }
                        // Another board on the same file seeded it first.
                        Err(StoreError::PolicyConflict { .. }) => store.policy(task_type).await?,
                        Err(err) => return Err(err.into()),
                    }
                }
            };
            if let Some(record) = on_board
                && record.policy != *policy.doc()
            {
                let file = source.unwrap_or_else(|| task_type.to_owned());
                let what = if record.autonomy == policy.autonomy() {
                    "other keys differ".to_owned()
                } else {
                    format!(
                        "{:?} in the file, {:?} on the board",
                        policy.autonomy(),
                        record.autonomy
                    )
                };
                notes.push(format!(
                    "{file} differs from the board's policy of {task_type} ({what}); \
                     the board keeps its own. `board policy export` writes the board's \
                     policies back to the files"
                ));
            }
        }
        if !seeded.is_empty() {
            notes.insert(
                0,
                format!(
                    "seeded {} task type(s) from {}: {}",
                    seeded.len(),
                    config.policies.display(),
                    seeded.join(", ")
                ),
            );
        }
        let records = store.policies().await?;
        let policies = PolicySet::from_docs(
            records
                .iter()
                .map(|record| (record.task_type.as_str(), &record.policy)),
        )
        .map_err(StartError::BoardPolicies)?;
        if let Some(dir) = &config.pools {
            seed_pools(&store, dir, &policies, clock.as_ref(), &mut notes).await?;
        }
        let mut app = App::new(store, policies, clock, config.data_dir.clone());
        app.notes = Arc::new(notes);
        app.admins = Arc::new(config.admins.clone());
        Ok(app)
    }

    /// What startup found worth saying, one line each: the types it seeded
    /// into the log, and the policy files that differ from the board's.
    pub fn startup_notes(&self) -> &[String] {
        &self.notes
    }

    /// Issue the bootstrap admin token if the board has no admin token yet.
    /// Returns the token, to show once; `None` if an admin token exists.
    pub async fn bootstrap_admin(&self) -> Result<Option<String>, StoreError> {
        let token = NewToken::generate();
        let stored = self
            .store
            .bootstrap_admin_token(TokenId(Ulid::generate()), &token.hash, self.clock.now())
            .await?;
        Ok(stored.then_some(token.secret))
    }

    /// Who a bearer token speaks for: `None` if the board never issued it,
    /// or revoked it.
    ///
    /// An admin token acts as the human [`ADMIN_ACTOR_ID`] with the admin
    /// scope. A worker token acts as its worker record says (see
    /// [`magent_core::Worker::actor`]), with the connector scope for a
    /// connector, the scaler scope for a scaler and the worker scope for the
    /// rest.
    pub async fn authenticate(&self, token: &str) -> Result<Option<Principal>, StoreError> {
        let Some(stored) = self.store.token(&hash_token(token)).await? else {
            return Ok(None);
        };
        Ok(match stored.owner {
            TokenOwner::Admin => Some(Principal::admin()),
            TokenOwner::Worker(id) => self.store.worker(&id).await?.map(|worker| Principal {
                actor: worker.actor(),
                scope: match worker.kind {
                    WorkerKind::Connector => Scope::Connector,
                    WorkerKind::Scaler => Scope::Scaler,
                    WorkerKind::Agent | WorkerKind::Human | WorkerKind::Copilot => Scope::Worker,
                },
            }),
        })
    }

    pub fn new(store: Store, policies: PolicySet, clock: Arc<dyn Clock>, data_dir: PathBuf) -> App {
        App {
            store,
            policies: Arc::new(RwLock::new(Arc::new(policies))),
            admins: Arc::new(Vec::new()),
            policy_writes: Arc::new(tokio::sync::Mutex::new(())),
            clock,
            data_dir: Arc::new(data_dir),
            task_ids: Arc::new(Mutex::new(ulid::Generator::new())),
            notes: Arc::new(Vec::new()),
            limits: Arc::new(Limits::default()),
            tls_root: None,
            trace_ui: None,
            presence: Arc::new(Presence::default()),
            max_scaled: None,
            slot_starts: Arc::new(tokio::sync::Mutex::new(())),
            capacity_reports: Arc::new(tokio::sync::Mutex::new(())),
            capacities: Arc::new(crate::pools::Capacities::default()),
            chat: Arc::new(tokio::sync::Notify::new()),
            demand_cache: Arc::new(tokio::sync::Mutex::new(None)),
            tracer: None,
            trace_roots: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// Trust these proxies to name the client in `X-Forwarded-For`, for
    /// the rate limits (`board serve --trusted-proxy`).
    #[must_use]
    pub fn with_trusted_proxies(mut self, proxies: Vec<Cidr>) -> App {
        self.limits = Arc::new(Limits {
            trusted_proxies: proxies,
            ..Limits::default()
        });
        self
    }

    /// Serve the TLS proxy's certificate authority from this file
    /// (`board serve --tls-root`).
    #[must_use]
    pub fn with_tls_root(mut self, path: Option<PathBuf>) -> App {
        self.tls_root = path.map(Arc::new);
        self
    }

    /// Link the web UI's task page to the run's trace at this trace
    /// viewer (`board serve --trace-ui`), such as Jaeger's UI at
    /// `http://127.0.0.1:16686`. The page opens `<url>/trace/<trace id>`.
    #[must_use]
    pub fn with_trace_ui(mut self, url: Option<String>) -> App {
        self.trace_ui = url.map(|u| Arc::from(u.trim_end_matches('/')));
        self
    }

    /// Let at most `max` scaled workers run at once over every pool
    /// (`board serve --max-scaled`, week 7, day 6).
    #[must_use]
    pub fn with_max_scaled(mut self, max: Option<u32>) -> App {
        self.max_scaled = max;
        self
    }

    /// The board-wide ceiling on scaled workers, if any.
    pub fn max_scaled(&self) -> Option<u32> {
        self.max_scaled
    }

    pub(crate) fn capacities(&self) -> &crate::pools::Capacities {
        &self.capacities
    }

    /// The signal a copilot chat's readers wait on (week 7, day 7).
    pub(crate) fn chat_signal(&self) -> &tokio::sync::Notify {
        &self.chat
    }

    /// The demand cache behind [`App::cached_demand`].
    pub(crate) fn demand_cache(&self) -> &tokio::sync::Mutex<Option<crate::pools::CachedDemand>> {
        &self.demand_cache
    }

    /// The trace viewer the web UI links to, if any.
    pub fn trace_ui(&self) -> Option<&str> {
        self.trace_ui.as_deref()
    }

    /// Record a span for each task command with this tracer (design
    /// decision 14, [`crate::trace`]). Without one, tracing is off.
    #[must_use]
    pub fn with_tracer(mut self, tracer: SdkTracer) -> App {
        self.tracer = Some(tracer);
        self
    }

    /// Whether the board records spans.
    pub fn tracing(&self) -> bool {
        self.tracer.is_some()
    }

    /// The rate limits and the trusted proxies.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// When each worker last reached the board, since it started.
    pub fn presence(&self) -> &Presence {
        &self.presence
    }

    /// Whether `person` is an admin person (`board serve --admin`).
    pub fn is_admin_person(&self, person: &str) -> bool {
        self.admins.iter().any(|admin| admin == person)
    }

    pub(crate) fn tls_root_path(&self) -> Option<&Path> {
        self.tls_root.as_deref().map(PathBuf::as_path)
    }

    /// A new task id, greater than every one this board minted before it.
    fn mint_task_id(&self) -> TaskId {
        let mut ids = self
            .task_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The generator fails only when one millisecond runs out of random
        // increments (2^80); a plain id is then still unique.
        TaskId(ids.generate().unwrap_or_else(|_| Ulid::generate()))
    }

    /// Where uploaded transcripts are kept.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The policies the board works with now. A policy command may swap in
    /// a new set at any time: hold on to this one for one request.
    pub fn policies(&self) -> Arc<PolicySet> {
        self.policies
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Swap in the set a policy command just wrote to the log.
    pub(crate) fn set_policies(&self, policies: PolicySet) {
        *self
            .policies
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(policies);
    }

    /// The people who may create task types and change rungs.
    pub fn admins(&self) -> &[String] {
        &self.admins
    }

    /// Serialise slot starts, so the ceiling and the budget they check
    /// still hold when they register.
    pub(crate) async fn slot_start_lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.slot_starts.lock().await
    }

    /// Serialise capacity reports, so each pool's `pool_capped` or
    /// `pool_uncapped` is recorded once.
    pub(crate) async fn capacity_report_lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.capacity_reports.lock().await
    }

    /// Serialise policy commands.
    pub(crate) async fn policy_write_lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.policy_writes.lock().await
    }

    /// The time on the handler's clock.
    pub fn now(&self) -> OffsetDateTime {
        self.clock.now()
    }

    /// Run one command: load its task, authorise, decide, append.
    ///
    /// If another writer changed the task between the read and the append,
    /// nothing was written and the command runs again from a fresh read, so
    /// it is decided against the task as it now is. Of 20 agents claiming one
    /// task at once, one claim lands and the other 19 are refused as
    /// `invalid_state` (the task is already claimed) instead of failing.
    ///
    /// The command runs with the scope a token of this actor's kind would
    /// carry: connector for a connector, worker for the rest. Use
    /// [`App::handle_as`] to run it with a token's own scope.
    pub async fn handle(&self, actor: Actor, command: Command) -> Result<Outcome, HandleError> {
        let scope = match actor {
            Actor::Connector { .. } => Scope::Connector,
            Actor::Scaler { .. } => Scope::Scaler,
            _ => Scope::Worker,
        };
        self.handle_as(Principal { actor, scope }, command).await
    }

    /// [`App::handle`] for the holder of a token: the scope is checked
    /// first, then the policy and the state machine as for any command.
    pub async fn handle_as(
        &self,
        principal: Principal,
        command: Command,
    ) -> Result<Outcome, HandleError> {
        Ok(self.handle_traced(principal, command, None).await?.0)
    }

    /// [`App::handle_as`], recording the command's span when tracing is on
    /// ([`crate::trace`]): `incoming` is the caller's own trace context, if
    /// it sent one. A claim also answers with its trace context.
    pub(crate) async fn handle_traced(
        &self,
        principal: Principal,
        command: Command,
        incoming: Option<SpanContext>,
    ) -> Result<(Outcome, Option<ClaimTrace>), HandleError> {
        if self.tracer.is_none() {
            return Ok((self.handle_untraced(principal, command).await?, None));
        }
        // A create that starts a run keeps its trace before any other
        // command on the run can: once it commits, a worker may claim the
        // task, and that claim's span must not start a second trace.
        let root = match &command {
            Command::Create(new) if new.parent.is_none() => {
                Some(self.trace_roots.clone().lock_owned().await)
            }
            _ => None,
        };
        let start = SystemTime::now();
        let actor = principal.actor.clone();
        let outcome = self.handle_untraced(principal, command.clone()).await?;
        let trace = self
            .trace_command(&command, &outcome, &actor, start, incoming, root)
            .await;
        Ok((outcome, trace))
    }

    async fn handle_untraced(
        &self,
        principal: Principal,
        command: Command,
    ) -> Result<Outcome, HandleError> {
        let Principal { actor, scope } = principal;
        let mut attempt = 1;
        loop {
            match self
                .handle_once(scope, actor.clone(), command.clone())
                .await
            {
                Err(HandleError::Store(
                    StoreError::VersionConflict { .. }
                    | StoreError::LeaseTaken { .. }
                    | StoreError::WorkerConflict { .. }
                    | StoreError::WorkerExists { .. }
                    | StoreError::PolicyConflict { .. }
                    | StoreError::PoolConflict { .. },
                )) if attempt < MAX_ATTEMPTS => attempt += 1,
                outcome => return outcome,
            }
        }
    }

    async fn handle_once(
        &self,
        scope: Scope,
        actor: Actor,
        command: Command,
    ) -> Result<Outcome, HandleError> {
        let now = self.clock.now();

        // 0. The token's scope, before anything is read: a command outside
        // it is refused whatever the task or the queue holds. The refusal
        // names the task the command names, if any.
        if let Err(denial) = check_scope(scope, &command) {
            let refusal = Refusal::Policy(denial);
            if command.is_registry() {
                return self.refuse_worker(&actor, &command, refusal, now).await;
            }
            if command.is_policy() {
                return self.refuse_policy(&actor, &command, refusal, now).await;
            }
            if command.is_pool() {
                return self.refuse_pool(&actor, &command, refusal, now).await;
            }
            return self
                .refuse(command.task_id(), None, &actor, &command, refusal, now)
                .await;
        }
        if command.is_registry() {
            return self.handle_registry(actor, command, now).await;
        }
        if command.is_policy() {
            return self.handle_policy(scope, actor, command, now).await;
        }
        if command.is_pool() {
            return self.handle_pool(scope, actor, command, now).await;
        }
        // The policies as they are now, for the whole command.
        let policies = self.policies();

        // The worker behind the actor, if any: a claim of the next task
        // looks for one its labels match.
        let worker = match actor.worker() {
            Some(id) => self.store.worker(id).await?,
            None => None,
        };

        // 1. The task the command acts on.
        let loaded = self
            .load_task(&command, &actor, worker.as_ref(), &policies)
            .await?;
        let (task_id, task_type, task) = match loaded {
            Loaded::Create { task_type } => (self.mint_task_id(), task_type, None),
            Loaded::Task(task) => (task.id, task.task_type.clone(), Some(*task)),
            Loaded::Missing { task_id, rejection } => {
                let refusal = Refusal::State(rejection);
                return self
                    .refuse(task_id, None, &actor, &command, refusal, now)
                    .await;
            }
            // An empty queue of a type the board does not know is a mistake
            // to report, not a queue to poll forever.
            Loaded::NothingQueued { ref task_types }
                if let Some(unknown) = task_types.iter().find(|t| policies.get(t).is_none()) =>
            {
                let refusal = Refusal::Policy(Denial::unknown_task_type(unknown));
                return self
                    .refuse(None, None, &actor, &command, refusal, now)
                    .await;
            }
            Loaded::NothingQueued { .. } => return Ok(Outcome::NothingToClaim),
            // Change C: the worker learns its task was cancelled (410), and
            // the refusal is filed under that task.
            Loaded::Cancelled { task, lease } => {
                let refusal = Refusal::State(Rejection::LeaseCancelled { lease });
                return self
                    .refuse(Some(task.id), Some(&task), &actor, &command, refusal, now)
                    .await;
            }
        };

        // 2. Its type's policy, and the actor's own rights under it.
        let Some(policy) = policies.get(&task_type) else {
            let refusal = Refusal::Policy(Denial::unknown_task_type(&task_type));
            let id = task.as_ref().map(|t| t.id);
            return self
                .refuse(id, task.as_ref(), &actor, &command, refusal, now)
                .await;
        };
        // Week 7, day 7: a person asking for a copilot from the web UI
        // acts through no worker record; their right to the task is that of
        // their own records, so the policy checks one of those.
        let worker = match (&command, &actor) {
            (Command::RequestCopilot { .. }, Actor::Human { id, worker: None }) => {
                self.claiming_record(id, policy).await?
            }
            _ => worker,
        };
        if let Decision::Deny(denial) = authorize_as(
            &command,
            &actor,
            scope,
            task.as_ref(),
            policy,
            worker.as_ref(),
        ) {
            // A refused create names no task: none was made. Nor does a
            // refused claim of the next task: the actor did not pick that
            // task, so its history should not fill with their refusals.
            let task = match command {
                Command::Claim {
                    target: ClaimTarget::Next { .. } | ClaimTarget::Any { .. },
                } => None,
                _ => task.as_ref(),
            };
            return self
                .refuse(
                    task.map(|t| t.id),
                    task,
                    &actor,
                    &command,
                    Refusal::Policy(denial),
                    now,
                )
                .await;
        }

        // 3. What the command does to the task. T2.3: an L3 submit is the
        // review sample when the type's L3 count says so; the append checks
        // the count again, so two submits racing cannot both skip review.
        let sample = match &command {
            Command::Submit { .. } if policy.autonomy() == Autonomy::L3 => Some(SampleGuard {
                task_type: task_type.clone(),
                prior: self.store.l3_results(&task_type).await?,
            }),
            _ => None,
        };
        // Week 7, day 6: a claim of a type with a limit is counted again
        // in the append's transaction, so racing claims cannot pass it.
        let concurrency = match (&command, policy.claim().max_concurrent) {
            (Command::Claim { .. }, Some(max)) => Some(ConcurrencyGuard {
                task_type: task_type.clone(),
                max,
            }),
            _ => None,
        };
        let mut ctx = self
            .context(
                &actor,
                &command,
                task.as_ref(),
                worker.as_ref(),
                policy,
                now,
            )
            .await?;
        if let Some(guard) = &sample {
            ctx.review = policy.review().samples(guard.prior + 1);
        }
        let guards = Guards {
            sample,
            concurrency,
        };
        let kinds = match decide(&command, task.as_ref(), &ctx) {
            Ok(kinds) => kinds,
            Err(rejection) => {
                let id = task.as_ref().map(|t| t.id);
                let refusal = Refusal::State(rejection);
                return self
                    .refuse(id, task.as_ref(), &actor, &command, refusal, now)
                    .await;
            }
        };

        // 3b. D9: a pipeline run's result is a plan. It is checked on submit
        // and again where the result is applied (on approve, or on submit
        // at L3 and L4), where the children are created with the result,
        // in the same transaction. A bad plan refuses the result.
        let children = match self
            .spawn(&command, task.as_ref(), policy, &kinds, now)
            .await?
        {
            Ok(children) => children,
            Err(rejection) => {
                let id = task.as_ref().map(|t| t.id);
                let refusal = Refusal::State(rejection);
                return self
                    .refuse(id, task.as_ref(), &actor, &command, refusal, now)
                    .await;
            }
        };

        // 4. Keep the lease alive on a heartbeat, before writing anything:
        // if the lease ended since it was read, the heartbeat is refused like
        // any command on a dead lease. If the append below then fails, the
        // lease has moved but the task is still claimed, and a retried
        // heartbeat writes task_started.
        if let Command::Heartbeat { lease } = command {
            let expires_at = now + Duration::seconds(policy.lease_seconds());
            match self.store.touch_lease(lease, now, expires_at).await {
                Ok(()) => {}
                Err(StoreError::NoSuchLease { .. }) => {
                    let refusal = Refusal::State(Rejection::LeaseMismatch { lease });
                    let id = task.as_ref().map(|t| t.id);
                    return self
                        .refuse(id, task.as_ref(), &actor, &command, refusal, now)
                        .await;
                }
                Err(err) => return Err(err.into()),
            }
        }

        // 5. A create that repeats an earlier one's idempotency key returns
        // that task. Checked only once the command is allowed and valid, so a
        // repeat is answered exactly like the first request was, and an actor
        // who may not create learns nothing from a key.
        if let Command::Create(NewTask {
            idempotency_key: Some(key),
            ..
        }) = &command
            && let Some(task) = self.store.task_by_idempotency_key(key).await?
        {
            return Ok(Outcome::Existing { task });
        }

        // 6. Append.
        let outcome = if kinds.is_empty() {
            Outcome::Accepted {
                events: Vec::new(),
                task,
                cascade: Vec::new(),
            }
        } else {
            let events = kinds
                .into_iter()
                .map(|kind| NewEvent {
                    id: Ulid::generate(),
                    at: now,
                    actor: actor.clone(),
                    kind,
                })
                .collect();
            let spawning = !children.is_empty();
            match self
                .store
                .append_guarded(
                    Some(task_id),
                    task.as_ref(),
                    events,
                    children,
                    Ulid::generate,
                    guards,
                )
                .await
            {
                Ok(Appended {
                    events,
                    task,
                    cascade,
                }) => {
                    self.lease_ended(&events).await;
                    self.lease_ended(&cascade).await;
                    Outcome::Accepted {
                        events,
                        task,
                        cascade,
                    }
                }
                // Another create with the same key won the race since the
                // lookup above: answer with its task.
                Err(StoreError::IdempotencyKeyTaken { key }) if !spawning => {
                    match self.store.task_by_idempotency_key(&key).await? {
                        Some(task) => Outcome::Existing { task },
                        None => return Err(StoreError::IdempotencyKeyTaken { key }.into()),
                    }
                }
                // Claims of the type landed since it was counted, and the
                // limit is reached: refused like the count would have.
                Err(StoreError::ConcurrencyCap { task_type, max }) => {
                    let refusal = Refusal::State(Rejection::Concurrency { task_type, max });
                    let id = task.as_ref().map(|t| t.id);
                    return self
                        .refuse(id, task.as_ref(), &actor, &command, refusal, now)
                        .await;
                }
                Err(err) => return Err(err.into()),
            }
        };
        Ok(outcome)
    }

    async fn load_task(
        &self,
        command: &Command,
        actor: &Actor,
        worker: Option<&Worker>,
        policies: &PolicySet,
    ) -> Result<Loaded, StoreError> {
        if let Command::Create(new) = command {
            return Ok(Loaded::Create {
                task_type: new.task_type.clone(),
            });
        }
        // Week 7: the next task is the first in the queue's order that the
        // worker's labels match; tasks it could never claim are skipped.
        if let Command::Claim {
            target: target @ (ClaimTarget::Next { .. } | ClaimTarget::Any { .. }),
        } = command
        {
            let task_types = target.task_types();
            // Only the types the actor may claim, so one it may not does
            // not hide the others. If it may claim none, the queue is read
            // over them all and the task found is refused as before.
            let claimable: Vec<String> = task_types
                .iter()
                .filter(|t| {
                    policies
                        .get(t)
                        .is_some_and(|policy| may_claim(actor, policy, worker).is_allowed())
                })
                .cloned()
                .collect();
            // Week 7, day 6: a type with as many claims as its
            // `claim.max_concurrent` allows has nothing to hand out now.
            let mut open = Vec::with_capacity(claimable.len());
            for task_type in &claimable {
                if !self.at_concurrency_limit(policies, task_type).await? {
                    open.push(task_type.clone());
                }
            }
            if !claimable.is_empty() && open.is_empty() {
                return Ok(Loaded::NothingQueued {
                    task_types: task_types.to_vec(),
                });
            }
            let queues = if claimable.is_empty() {
                task_types
            } else {
                &open
            };
            let none = Labels::new();
            let labels = worker.map_or(&none, |w| &w.labels);
            return Ok(
                match self.store.next_queued_matching(queues, labels).await? {
                    Some(task) => Loaded::Task(Box::new(task)),
                    None => Loaded::NothingQueued {
                        task_types: task_types.to_vec(),
                    },
                },
            );
        }
        if let Some(id) = command.task_id() {
            return Ok(match self.store.task(id).await? {
                Some(task) => Loaded::Task(Box::new(task)),
                None => Loaded::Missing {
                    task_id: Some(id),
                    rejection: Rejection::TaskNotFound,
                },
            });
        }
        let lease = command
            .lease()
            .expect("every command names a task, a type or a lease");
        // A lease that is not live (released, expired, submitted or never
        // issued) leaves no row to find its task by.
        let missing = Loaded::Missing {
            task_id: None,
            rejection: Rejection::LeaseMismatch { lease },
        };
        let Some((task_id, _)) = self.store.lease(lease).await? else {
            // A lease a cancel ended is gone for good, not mismatched.
            if let Some(task_id) = self.store.cancelled_lease(lease).await?
                && let Some(task) = self.store.task(task_id).await?
            {
                return Ok(Loaded::Cancelled {
                    task: Box::new(task),
                    lease,
                });
            }
            return Ok(missing);
        };
        Ok(match self.store.task(task_id).await? {
            Some(task) => Loaded::Task(Box::new(task)),
            None => missing,
        })
    }

    /// The person's own worker record that may claim tasks of the
    /// policy's type, for a copilot request made without one (week 7, day
    /// 7): an active `human` or `copilot` record they own, the first that
    /// passes the claim check, else the first they have, so the refusal
    /// says why it does not.
    async fn claiming_record(
        &self,
        person: &str,
        policy: &Policy,
    ) -> Result<Option<Worker>, StoreError> {
        let records: Vec<Worker> = self
            .store
            .workers()
            .await?
            .into_iter()
            .filter(|w| {
                w.owner == person
                    && matches!(w.kind, WorkerKind::Human | WorkerKind::Copilot)
                    && w.status == WorkerStatus::Active
            })
            .collect();
        let passes = |w: &Worker| {
            let actor = Actor::Human {
                id: person.to_owned(),
                worker: Some(w.id.clone()),
            };
            may_claim(&actor, policy, Some(w)).is_allowed()
        };
        let chosen = records
            .iter()
            .position(passes)
            .or((!records.is_empty()).then_some(0));
        Ok(chosen.map(|n| records[n].clone()))
    }

    /// Whether `task_type` has as many tasks claimed as its
    /// `claim.max_concurrent` allows (week 7, day 6).
    pub(crate) async fn at_concurrency_limit(
        &self,
        policies: &PolicySet,
        task_type: &str,
    ) -> Result<bool, StoreError> {
        let Some(max) = policies
            .get(task_type)
            .and_then(|policy| policy.claim().max_concurrent)
        else {
            return Ok(false);
        };
        Ok(self.store.held_of_type(task_type).await? >= u64::from(max))
    }

    /// Fill `Ctx` from the clock, the policy and the store.
    async fn context(
        &self,
        actor: &Actor,
        command: &Command,
        task: Option<&Task>,
        worker: Option<&Worker>,
        policy: &Policy,
        now: OffsetDateTime,
    ) -> Result<Ctx, StoreError> {
        let mut ctx = Ctx::new(
            actor.clone(),
            now,
            LeaseId(Ulid::generate()),
            policy.type_policy(),
        );
        // Claims and results record the version the registry holds for the
        // worker, as its last report left it.
        ctx.worker_version = worker.map(|w| w.version.clone());
        // Week 7, day 7: a copilot claim's result is the person's, from the
        // worker that worked it with them: it records that worker's version,
        // so the ladder counts how often people keep its proposals.
        if let (Command::Submit { .. }, Some(task)) = (command, task)
            && let Some(holder) = task.copilot.as_ref().and_then(|c| c.worker.as_ref())
            && actor.worker() != Some(holder)
        {
            ctx.worker_version = self.store.worker(holder).await?.map(|w| w.version);
        }
        // A claim meets the task's requirements with the labels the
        // registry holds for the worker (week 7).
        if let Some(worker) = worker {
            ctx.labels = worker.labels.clone();
        }
        // And no more claims of the type than its limit (week 7, day 6).
        if let (Command::Claim { .. }, Some(task)) = (command, task)
            && policy.claim().max_concurrent.is_some()
        {
            ctx.held_of_type = self.store.held_of_type(&task.task_type).await?;
        }
        if let Command::Create(new) = command {
            ctx.deps_met = self.deps_done(&new.deps).await?;
        }
        if let Some(task) = task {
            ctx.lease = self.store.task_lease(task.id).await?;
            // Cancelling a done pipeline run withdraws its open children.
            if matches!(command, Command::Cancel { .. }) && task.state == TaskState::Done {
                ctx.open_children = self.store.has_open_descendants(task.id).await?;
            }
            // T2.4: a transcript expires once attached to this task for
            // longer than the type keeps them.
            if let Command::ExpireTranscript { transcript, .. } = command
                && let Some(stored) = self.store.transcript(*transcript).await?
                && stored.task == task.id
                && let Some(attached_at) = stored.attached_at
            {
                let retain_days = policy.transcripts().retain_days;
                if now > attached_at + Duration::days(i64::from(retain_days)) {
                    ctx.expiring = Some((stored.id, attached_at, retain_days));
                }
            }
        }
        // D8: the transcripts a submit may attach are those still waiting
        // on its lease.
        if let Command::Submit {
            lease, transcripts, ..
        } = command
            && !transcripts.is_empty()
        {
            ctx.transcripts = self
                .store
                .lease_transcripts(*lease)
                .await?
                .iter()
                .filter(|t| t.attached_at.is_none())
                .map(|t| t.uploaded())
                .collect();
        }
        Ok(ctx)
    }

    /// The children a pipeline run's result creates, once checked (D9).
    ///
    /// Only for a type with a `spawn` rule, and only for a submit or an
    /// approve: a submit's result is checked as a plan whatever the
    /// autonomy, so a bad plan never waits for review, and its children are
    /// returned only when the result applies at once (L3, L4). An approve
    /// checks the submitted plan again and returns its children. Each child's
    /// inputs must meet its own type's `input_schema`.
    async fn spawn(
        &self,
        command: &Command,
        task: Option<&Task>,
        policy: &Policy,
        kinds: &[EventKind],
        now: OffsetDateTime,
    ) -> Result<Result<Vec<NewChild>, Rejection>, StoreError> {
        let (Some(rule), Some(run)) = (policy.spawn(), task) else {
            return Ok(Ok(Vec::new()));
        };
        // Applied: an approval, or an L3 or L4 result that needs no review.
        let applies = kinds.iter().any(|k| {
            matches!(
                k,
                EventKind::ResultApplied { .. } | EventKind::ResultApproved { .. }
            )
        });
        let result = match command {
            Command::Submit { result, .. } => result.clone(),
            Command::Approve { .. } if applies => match self.submitted_result(run.id).await? {
                Some(result) => result,
                None => {
                    return Ok(Err(Rejection::InvalidPlan {
                        reason: "the run has no submitted result".to_owned(),
                    }));
                }
            },
            _ => return Ok(Ok(Vec::new())),
        };
        let depth = self.depth(run).await?;
        // Monotonic ids, so the children sort in plan order.
        let mint = || self.mint_task_id();
        let mut children = match plan_children(run, &result, &rule.limits(), depth, mint) {
            Ok(children) => children,
            Err(rejection) => return Ok(Err(rejection)),
        };
        let policies = self.policies();
        for child in &mut children {
            let Some(child_policy) = policies.get(&child.task.task_type) else {
                return Ok(Err(Rejection::InvalidPlan {
                    reason: format!(
                        "step {:?}: no policy for task type {:?}",
                        child.step, child.task.task_type
                    ),
                }));
            };
            if let Err(reason) = child_policy.input_schema().check(&child.task.inputs) {
                return Ok(Err(Rejection::InvalidPlan {
                    reason: format!(
                        "step {:?}: inputs do not match the {} input_schema: {reason}",
                        child.step, child.task.task_type
                    ),
                }));
            }
            // Week 7: a child's requirements join its type's floor, as a
            // create's do.
            child.task.requires = child_policy.claim().requires.join(&child.task.requires);
        }
        if !applies {
            return Ok(Ok(Vec::new()));
        }
        // T2.1: a run applied again finds the children it already made.
        match self.existing_children(run, &children).await? {
            Existing::None => {}
            Existing::Same => return Ok(Ok(Vec::new())),
            Existing::Different(reason) => return Ok(Err(Rejection::InvalidPlan { reason })),
        }
        let actor = Actor::Pipeline { task: run.id };
        Ok(Ok(children
            .iter()
            .map(|child| NewChild {
                id: child.id,
                event: NewEvent {
                    id: Ulid::generate(),
                    at: now,
                    actor: actor.clone(),
                    kind: child.event(),
                },
            })
            .collect()))
    }

    /// Whether a run's children already exist, as a result applied a second
    /// time would find them (T2.1): looked up by their idempotency keys
    /// `<run>:<step>`. The same plan finds every child, made by this run,
    /// with the same type, title, inputs and deps, and no other child of the
    /// run: nothing more is created. A plan that differs, or a key held by a
    /// task this run did not make, is refused rather than merged.
    async fn existing_children(
        &self,
        run: &Task,
        plan: &[magent_core::Child],
    ) -> Result<Existing, StoreError> {
        let mut found = Vec::with_capacity(plan.len());
        for child in plan {
            found.push(
                self.store
                    .task_by_idempotency_key(&child_key(run.id, &child.step))
                    .await?,
            );
        }
        let made = self.store.children(run.id).await?;
        let by_run = Actor::Pipeline { task: run.id };
        let made_by_run = made.iter().filter(|t| t.created_by == by_run).count();
        if found.iter().all(Option::is_none) && made_by_run == 0 {
            return Ok(Existing::None);
        }
        let differ = |why: String| {
            Ok(Existing::Different(format!(
                "run {} already created children and this plan differs from them: {why}; \
                 a retried run must send the same plan",
                run.id
            )))
        };
        // The new ids the plan minted, mapped to the ids already in use.
        let mut ids = std::collections::BTreeMap::new();
        for (child, existing) in plan.iter().zip(&found) {
            match existing {
                Some(task) => {
                    ids.insert(child.id, task.id);
                }
                None => return differ(format!("step {:?} has no child", child.step)),
            }
        }
        for (child, existing) in plan.iter().zip(&found) {
            let task = existing.as_ref().expect("checked above");
            let deps: Vec<TaskId> = child.task.deps.iter().map(|d| ids[d]).collect();
            let same = task.created_by == by_run
                && task.parent == Some(run.id)
                && task.task_type == child.task.task_type
                && task.title == child.task.title
                && task.inputs == child.task.inputs
                && task.requires == child.task.requires
                && task.deps == deps;
            if !same {
                return differ(format!("step {:?} does not match its child", child.step));
            }
        }
        if made_by_run != plan.len() {
            return differ(format!(
                "the run has {made_by_run} children, the plan {}",
                plan.len()
            ));
        }
        Ok(Existing::Same)
    }

    /// What a claimed task's deps produced (T2.2): for each dep, in the
    /// task's order, its step name in the run's plan (for a pipeline child)
    /// and its applied result. The drafter reads the summaries this way and
    /// the translator the draft, with no extra route. A dep that is not done
    /// has no applied result, and shows `null`.
    pub async fn dep_results(&self, task: &Task) -> Result<Vec<DepResult>, StoreError> {
        let mut out = Vec::with_capacity(task.deps.len());
        for dep in &task.deps {
            let Some(dep) = self.store.task(*dep).await? else {
                continue;
            };
            let step = match (dep.parent, &dep.idempotency_key) {
                (Some(parent), Some(key)) if dep.source.system == magent_core::PIPELINE_SOURCE => {
                    key.strip_prefix(&format!("{parent}:")).map(str::to_owned)
                }
                _ => None,
            };
            let result = if dep.state == TaskState::Done {
                self.submitted_result(dep.id).await?
            } else {
                None
            };
            out.push(DepResult {
                task: dep.id,
                step,
                task_type: dep.task_type,
                result: result.unwrap_or(serde_json::Value::Null),
            });
        }
        Ok(out)
    }

    /// The result awaiting approval: the task's latest `result_submitted`.
    async fn submitted_result(&self, id: TaskId) -> Result<Option<serde_json::Value>, StoreError> {
        Ok(self
            .store
            .task_events(id)
            .await?
            .into_iter()
            .rev()
            .find_map(|e| match e.kind {
                EventKind::ResultSubmitted { result, .. } => Some(result),
                _ => None,
            }))
    }

    /// How many ancestors a task has: 0 for a task with no parent.
    async fn depth(&self, task: &Task) -> Result<u32, StoreError> {
        let mut depth = 0;
        let mut parent = task.parent;
        while let Some(id) = parent {
            depth += 1;
            parent = self.store.task(id).await?.and_then(|t| t.parent);
        }
        Ok(depth)
    }

    /// Every dep exists and is done. A dep that does not exist is not met,
    /// so the task waits as `blocked`.
    async fn deps_done(&self, deps: &[TaskId]) -> Result<bool, StoreError> {
        for dep in deps {
            match self.store.task(*dep).await? {
                Some(task) if task.state == TaskState::Done => {}
                _ => return Ok(false),
            }
        }
        Ok(true)
    }

    /// Record a refusal: one `command_rejected` event, nothing else.
    async fn refuse(
        &self,
        task_id: Option<TaskId>,
        task: Option<&Task>,
        actor: &Actor,
        command: &Command,
        refusal: Refusal,
        now: OffsetDateTime,
    ) -> Result<Outcome, HandleError> {
        let event = NewEvent {
            id: Ulid::generate(),
            at: now,
            actor: actor.clone(),
            kind: refusal.to_event(command),
        };
        let mut appended = self.store.append(task_id, task, vec![event]).await?;
        let event = appended
            .events
            .pop()
            .expect("append returns the event it wrote");
        Ok(Outcome::Refused { refusal, event })
    }

    /// Run a registry command: admin scope only (checked before this), its
    /// capabilities known task types, then `decide_worker` and one append to
    /// the worker's stream. A register or a rotate issues a token, kept as a
    /// hash and returned once.
    async fn handle_registry(
        &self,
        actor: Actor,
        command: Command,
        now: OffsetDateTime,
    ) -> Result<Outcome, HandleError> {
        let id = command
            .worker_id()
            .expect("a registry command names a worker")
            .clone();
        let current = self.store.worker(&id).await?;

        // A capability is a task type the board knows; a scaler's are the
        // pools it scales (week 7, design decision 19).
        let policies = self.policies();
        let capabilities = match &command {
            Command::RegisterWorker(new) => Some(&new.capabilities),
            Command::ChangeCapabilities { capabilities, .. } => Some(capabilities),
            _ => None,
        };
        let scaler = match &command {
            Command::RegisterWorker(new) => new.kind == WorkerKind::Scaler,
            _ => current
                .as_ref()
                .is_some_and(|w| w.kind == WorkerKind::Scaler),
        };
        if scaler {
            for pool in capabilities.into_iter().flatten() {
                if self.store.pool(pool).await?.is_none() {
                    let refusal = Refusal::Policy(Denial::unknown_pool(pool));
                    return self.refuse_worker(&actor, &command, refusal, now).await;
                }
            }
        } else if let Some(unknown) = capabilities
            .into_iter()
            .flatten()
            .find(|c| policies.get(c).is_none())
        {
            let refusal = Refusal::Policy(Denial::unknown_task_type(unknown));
            return self.refuse_worker(&actor, &command, refusal, now).await;
        }

        let token = NewToken::generate();
        let kinds = match decide_worker(&command, current.as_ref(), TokenId(Ulid::generate())) {
            Ok(kinds) => kinds,
            Err(rejection) => {
                let refusal = Refusal::State(rejection);
                return self.refuse_worker(&actor, &command, refusal, now).await;
            }
        };
        let issues = kinds
            .iter()
            .any(|k| matches!(k, EventKind::WorkerTokenRotated { .. }));
        let events = kinds
            .into_iter()
            .map(|kind| NewEvent {
                id: Ulid::generate(),
                at: now,
                actor: actor.clone(),
                kind,
            })
            .collect();
        let hash = issues.then_some(token.hash.as_str());
        let AppendedWorker {
            events,
            worker,
            released,
        } = self
            .store
            .append_worker(&id, current.as_ref(), events, hash, Ulid::generate)
            .await?;
        self.lease_ended(&released).await;
        Ok(Outcome::WorkerAccepted {
            events,
            worker: worker.expect("an accepted registry command leaves a worker"),
            released,
            token: issues.then_some(token.secret),
        })
    }

    /// Record a refused registry command on the worker's stream.
    async fn refuse_worker(
        &self,
        actor: &Actor,
        command: &Command,
        refusal: Refusal,
        now: OffsetDateTime,
    ) -> Result<Outcome, HandleError> {
        let id = command
            .worker_id()
            .expect("a registry command names a worker");
        let current = self.store.worker(id).await?;
        let event = NewEvent {
            id: Ulid::generate(),
            at: now,
            actor: actor.clone(),
            kind: refusal.to_event(command),
        };
        let mut appended = self
            .store
            .append_worker(id, current.as_ref(), vec![event], None, Ulid::generate)
            .await?;
        let event = appended
            .events
            .pop()
            .expect("append returns the event it wrote");
        Ok(Outcome::Refused { refusal, event })
    }

    /// A worker reports the version it runs, on a claim or a heartbeat. A
    /// version that differs from the registry's writes
    /// `worker_version_changed` first, and the principal returned acts at
    /// the new version. A caller with no worker record is returned as it is.
    pub async fn report_version(
        &self,
        principal: Principal,
        version: &str,
    ) -> Result<Principal, HandleError> {
        let Some(id) = principal.actor.worker().cloned() else {
            return Ok(principal);
        };
        let mut attempt = 1;
        loop {
            match self.change_version(&id, &principal.actor, version).await {
                Err(StoreError::WorkerConflict { .. }) if attempt < MAX_ATTEMPTS => attempt += 1,
                Err(err) => return Err(err.into()),
                Ok(Some(worker)) => {
                    return Ok(Principal {
                        actor: worker.actor(),
                        scope: principal.scope,
                    });
                }
                Ok(None) => return Ok(principal),
            }
        }
    }

    /// Write `worker_version_changed` if the version differs. Returns the
    /// worker after it, or `None` if nothing changed.
    async fn change_version(
        &self,
        id: &WorkerId,
        actor: &Actor,
        version: &str,
    ) -> Result<Option<Worker>, StoreError> {
        let Some(worker) = self.store.worker(id).await? else {
            return Ok(None);
        };
        if worker.version == version {
            return Ok(None);
        }
        let event = NewEvent {
            id: Ulid::generate(),
            at: self.clock.now(),
            actor: actor.clone(),
            kind: EventKind::WorkerVersionChanged {
                from: worker.version.clone(),
                to: version.to_owned(),
            },
        };
        let appended = self
            .store
            .append_worker(id, Some(&worker), vec![event], None, Ulid::generate)
            .await?;
        Ok(appended.worker)
    }
}

/// One dep's applied result, as a claim returns it (T2.2).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DepResult {
    pub task: TaskId,
    /// The dep's step name in its run's plan; absent for a dep that no
    /// pipeline created.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    pub task_type: String,
    /// The result that was approved or applied; `null` if the dep is not
    /// done.
    pub result: serde_json::Value,
}

/// What a run's plan finds when it is applied (T2.1).
enum Existing {
    /// No child yet: create them all.
    None,
    /// Every child already exists as the plan describes it.
    Same,
    /// Some exist, and the plan does not match them.
    Different(String),
}

enum Loaded {
    Create {
        task_type: String,
    },
    Task(Box<Task>),
    Missing {
        task_id: Option<TaskId>,
        rejection: Rejection,
    },
    NothingQueued {
        task_types: Vec<String>,
    },
    /// A lease command on a lease that a cancel ended (change C).
    Cancelled {
        task: Box<Task>,
        lease: LeaseId,
    },
}

/// Seed the log with each pool file it does not know yet, as
/// `pool_created` by the system (week 7, design decision 19), and note the
/// files that differ from the board's pools: the log wins, as for policies.
async fn seed_pools(
    store: &Store,
    dir: &Path,
    policies: &PolicySet,
    clock: &dyn Clock,
    notes: &mut Vec<String>,
) -> Result<(), StartError> {
    let files = PoolSet::load_dir(dir, policies)?;
    let mut seeded = Vec::new();
    for pool in files.iter() {
        let name = pool.name();
        let source = files.source(name).map(|path| path.display().to_string());
        let on_board = match store.pool(name).await? {
            Some(record) => Some(record),
            None => {
                let event = NewEvent {
                    id: Ulid::generate(),
                    at: clock.now(),
                    actor: Actor::System,
                    kind: EventKind::PoolCreated {
                        pool: pool.doc().clone(),
                        source: source.clone(),
                    },
                };
                match store.append_pool(name, None, vec![event]).await {
                    Ok(_) => {
                        seeded.push(name.to_owned());
                        None
                    }
                    Err(StoreError::PoolConflict { .. }) => store.pool(name).await?,
                    Err(err) => return Err(err.into()),
                }
            }
        };
        if let Some(record) = on_board
            && record.pool != *pool.doc()
        {
            let file = source.unwrap_or_else(|| name.to_owned());
            notes.push(format!(
                "{file} differs from the board's pool {name}; the board keeps its own. \
                 `board pool export` writes the board's pools back to the files"
            ));
        }
    }
    if !seeded.is_empty() {
        notes.push(format!(
            "seeded {} pool(s) from {}: {}",
            seeded.len(),
            dir.display(),
            seeded.join(", ")
        ));
    }
    Ok(())
}
