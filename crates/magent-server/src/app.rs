use std::path::PathBuf;
use std::sync::Arc;

use magent_core::{
    Actor, ClaimTarget, Command, Ctx, Event, EventKind, LeaseId, NewTask, NewWorker, Rejection,
    Task, TaskId, TaskState, TokenId, WorkerKind, decide,
};
use magent_policy::{
    Decision, Denial, LoadError, Policy, PolicySet, Scope, WorkersError, authorize, check_scope,
    load_workers,
};
use magent_store::{Appended, NewEvent, Store, StoreError, TokenOwner};
use time::{Duration, OffsetDateTime};
use ulid::Ulid;

use crate::clock::Clock;
use crate::tokens::{DevToken, NewToken, TokensError, hash_token, load_dev_tokens};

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
    /// The directory of policy files, one per task type.
    pub policies: PathBuf,
    /// The dev workers fixture: each worker it lists is registered at
    /// startup if it is not yet.
    pub workers: Option<PathBuf>,
    /// The dev tokens fixture: each token it lists is issued to its worker
    /// at startup if it is not yet.
    pub tokens: Option<PathBuf>,
}

/// Why the server could not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Policies(#[from] LoadError),
    #[error("workers fixture: {0}")]
    Workers(#[from] WorkersError),
    #[error("tokens fixture: {0}")]
    Tokens(#[from] TokensError),
    #[error("dev fixtures: {0}")]
    Seed(String),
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

    fn to_event(&self, command: &Command) -> EventKind {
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
    },
    /// The command was refused and `event` (a `command_rejected`) is the only
    /// thing written; the task is as it was.
    Refused { refusal: Refusal, event: Event },
    /// A claim for the next task of a type found none queued. Nothing is
    /// written: an empty queue is not a refusal.
    NothingToClaim,
    /// A create whose `idempotency_key` an earlier create already used.
    /// Nothing is written; `task` is that earlier task as it is now.
    Existing { task: Task },
}

/// The id of the human an admin token acts as. Its commands are recorded
/// under this actor; its rights come from the admin scope, not the id.
pub const ADMIN_ACTOR_ID: &str = "admin";

/// Who a request speaks for: the actor its token acts as, and what the
/// token may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    pub actor: Actor,
    pub scope: Scope,
}

/// The command handler, with the store, the policies and the clock it uses.
#[derive(Clone)]
pub struct App {
    store: Store,
    policies: Arc<PolicySet>,
    clock: Arc<dyn Clock>,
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
    /// Start up: load and check every policy and fixture (failing fast,
    /// before the database is touched), open the database, then register
    /// the dev workers and issue the dev tokens that are not there yet.
    pub async fn open(config: &Config, clock: Arc<dyn Clock>) -> Result<App, StartError> {
        let policies = PolicySet::load_dir(&config.policies)?;
        let workers = config.workers.as_ref().map(load_workers).transpose()?;
        let tokens = config.tokens.as_ref().map(load_dev_tokens).transpose()?;
        let store = Store::open(&config.database).await?;
        let app = App::new(store, policies, clock);
        app.seed_workers(&workers.unwrap_or_default()).await?;
        app.seed_tokens(&tokens.unwrap_or_default()).await?;
        Ok(app)
    }

    /// Register each worker that is not registered yet, as System: the dev
    /// fixture at startup, and tests. A worker already registered is left as
    /// it is, so a restart never undoes a change made since (a disable, new
    /// capabilities). Day 2's registry commands are the real way in.
    pub async fn seed_workers(&self, workers: &[NewWorker]) -> Result<(), StoreError> {
        for new in workers {
            if self.store.worker(&new.id).await?.is_some() {
                continue;
            }
            let event = self.system_event(EventKind::WorkerRegistered {
                worker: new.clone(),
            });
            match self
                .store
                .append_worker(&new.id, None, vec![event], None)
                .await
            {
                // Another server on the same database registered it first.
                Ok(_)
                | Err(StoreError::WorkerExists { .. } | StoreError::WorkerConflict { .. }) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    /// Issue each dev token that is not issued yet to its worker, as System,
    /// through a `worker_token_rotated` event.
    async fn seed_tokens(&self, tokens: &[DevToken]) -> Result<(), StartError> {
        for dev in tokens {
            let hash = hash_token(&dev.token);
            match self.store.token(&hash).await? {
                Some(stored) if stored.owner == TokenOwner::Worker(dev.worker.clone()) => continue,
                Some(_) => {
                    return Err(StartError::Seed(format!(
                        "the token for {} is already issued to someone else",
                        dev.worker
                    )));
                }
                None => {}
            }
            let Some(worker) = self.store.worker(&dev.worker).await? else {
                return Err(StartError::Seed(format!(
                    "a token is listed for {}, which is not registered",
                    dev.worker
                )));
            };
            let event = self.system_event(EventKind::WorkerTokenRotated {
                token: TokenId(Ulid::generate()),
            });
            self.store
                .append_worker(&worker.id, Some(&worker), vec![event], Some(&hash))
                .await?;
        }
        Ok(())
    }

    fn system_event(&self, kind: EventKind) -> NewEvent {
        NewEvent {
            id: Ulid::generate(),
            at: self.clock.now(),
            actor: Actor::System,
            kind,
        }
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
    /// connector and the worker scope for the rest.
    pub async fn authenticate(&self, token: &str) -> Result<Option<Principal>, StoreError> {
        let Some(stored) = self.store.token(&hash_token(token)).await? else {
            return Ok(None);
        };
        Ok(match stored.owner {
            TokenOwner::Admin => Some(Principal {
                actor: Actor::human(ADMIN_ACTOR_ID),
                scope: Scope::Admin,
            }),
            TokenOwner::Worker(id) => self.store.worker(&id).await?.map(|worker| Principal {
                actor: worker.actor(),
                scope: match worker.kind {
                    WorkerKind::Connector => Scope::Connector,
                    WorkerKind::Agent | WorkerKind::Human | WorkerKind::Copilot => Scope::Worker,
                },
            }),
        })
    }

    pub fn new(store: Store, policies: PolicySet, clock: Arc<dyn Clock>) -> App {
        App {
            store,
            policies: Arc::new(policies),
            clock,
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn policies(&self) -> &PolicySet {
        &self.policies
    }

    /// The time on the handler's clock.
    pub(crate) fn now(&self) -> OffsetDateTime {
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
        let Principal { actor, scope } = principal;
        let mut attempt = 1;
        loop {
            match self
                .handle_once(scope, actor.clone(), command.clone())
                .await
            {
                Err(HandleError::Store(
                    StoreError::VersionConflict { .. } | StoreError::LeaseTaken { .. },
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
            return self
                .refuse(command.task_id(), None, &actor, &command, refusal, now)
                .await;
        }

        // 1. The task the command acts on.
        let (task_id, task_type, task) = match self.load_task(&command).await? {
            Loaded::Create { task_type } => (TaskId(Ulid::generate()), task_type, None),
            Loaded::Task(task) => (task.id, task.task_type.clone(), Some(*task)),
            Loaded::Missing { task_id, rejection } => {
                let refusal = Refusal::State(rejection);
                return self
                    .refuse(task_id, None, &actor, &command, refusal, now)
                    .await;
            }
            // An empty queue of a type the board does not know is a mistake
            // to report, not a queue to poll forever.
            Loaded::NothingQueued { task_type } if self.policies.get(&task_type).is_none() => {
                let refusal = Refusal::Policy(Denial::unknown_task_type(&task_type));
                return self
                    .refuse(None, None, &actor, &command, refusal, now)
                    .await;
            }
            Loaded::NothingQueued { .. } => return Ok(Outcome::NothingToClaim),
        };

        // 2. Its type's policy, and the actor's own rights under it.
        let Some(policy) = self.policies.get(&task_type) else {
            let refusal = Refusal::Policy(Denial::unknown_task_type(&task_type));
            let id = task.as_ref().map(|t| t.id);
            return self
                .refuse(id, task.as_ref(), &actor, &command, refusal, now)
                .await;
        };
        let worker = match actor.worker() {
            Some(id) => self.store.worker(id).await?,
            None => None,
        };
        if let Decision::Deny(denial) =
            authorize(&command, &actor, task.as_ref(), policy, worker.as_ref())
        {
            // A refused create names no task: none was made. Nor does a
            // refused claim of the next task: the actor did not pick that
            // task, so its history should not fill with their refusals.
            let task = match command {
                Command::Claim {
                    target: ClaimTarget::Next { .. },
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

        // 3. What the command does to the task.
        let ctx = self
            .context(&actor, &command, task.as_ref(), policy, now)
            .await?;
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
            match self
                .store
                .append(Some(task_id), task.as_ref(), events)
                .await
            {
                Ok(Appended { events, task }) => Outcome::Accepted { events, task },
                // Another create with the same key won the race since the
                // lookup above: answer with its task.
                Err(StoreError::IdempotencyKeyTaken { key }) => {
                    match self.store.task_by_idempotency_key(&key).await? {
                        Some(task) => Outcome::Existing { task },
                        None => return Err(StoreError::IdempotencyKeyTaken { key }.into()),
                    }
                }
                Err(err) => return Err(err.into()),
            }
        };
        Ok(outcome)
    }

    async fn load_task(&self, command: &Command) -> Result<Loaded, StoreError> {
        if let Command::Create(new) = command {
            return Ok(Loaded::Create {
                task_type: new.task_type.clone(),
            });
        }
        if let Command::Claim {
            target: ClaimTarget::Next { task_type },
        } = command
        {
            return Ok(match self.store.next_queued(task_type).await? {
                Some(task) => Loaded::Task(Box::new(task)),
                None => Loaded::NothingQueued {
                    task_type: task_type.clone(),
                },
            });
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
            return Ok(missing);
        };
        Ok(match self.store.task(task_id).await? {
            Some(task) => Loaded::Task(Box::new(task)),
            None => missing,
        })
    }

    /// Fill `Ctx` from the clock, the policy and the store.
    async fn context(
        &self,
        actor: &Actor,
        command: &Command,
        task: Option<&Task>,
        policy: &Policy,
        now: OffsetDateTime,
    ) -> Result<Ctx, StoreError> {
        let mut ctx = Ctx::new(
            actor.clone(),
            now,
            LeaseId(Ulid::generate()),
            policy.type_policy(),
        );
        if let Command::Create(new) = command {
            ctx.deps_met = self.deps_done(&new.deps).await?;
        }
        if let Some(task) = task {
            ctx.lease = self.store.task_lease(task.id).await?;
        }
        Ok(ctx)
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
        task_type: String,
    },
}
