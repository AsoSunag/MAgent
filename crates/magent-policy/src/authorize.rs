use magent_core::{
    Actor, ActorKind, Command, EventKind, Task, TaskPatch, Worker, WorkerKind, WorkerStatus,
};

use crate::policy::Policy;

/// The policy's answer to one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny(Denial),
}

impl Decision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Decision::Allow)
    }
}

/// Why the policy refused a command; recorded as `command_rejected`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{reason}")]
pub struct Denial {
    pub rule: DenyRule,
    pub reason: String,
}

/// The policy rule a refusal names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DenyRule {
    /// No policy file for the task's type.
    UnknownTaskType,
    /// The actor's kind is not in the rule for this command.
    ActorKind,
    /// An agent actor whose worker is not registered.
    UnknownWorker,
    /// A registered worker that is disabled.
    WorkerDisabled,
    /// The type's `claim.workers` does not list the worker.
    WorkerNotInPolicy,
    /// The worker's capabilities do not list the type.
    WorkerLacksCapability,
    /// Task inputs that fail the type's `input_schema`.
    InputSchema,
    /// A submitted result that fails the type's `output_schema`.
    OutputSchema,
    /// The token's scope does not cover the command.
    Scope,
    /// Update or cancel by someone other than the task's creator or an admin.
    NotCreator,
    /// Approve or reject by the actor who submitted the result.
    SelfApproval,
    /// The type's `approve.workers` does not list the reviewer's worker.
    NotApprover,
    /// A read of a task's session transcripts by someone the type's
    /// `transcripts.read` rule does not allow (week 3, T2.4).
    TranscriptReader,
    /// A policy command (create a type, change a rung) by anyone but an
    /// admin person (week 6, design decision 16).
    NotAdmin,
    /// A policy command whose result would not be a valid policy: a bad
    /// name, a bad schema, a rung above L2 with no output schema.
    InvalidPolicy,
    /// A pool change that leaves a pool no file could hold (week 7).
    InvalidPool,
    /// A pool command names a pool the board does not have (week 7).
    UnknownPool,
    /// A scaler's command (start or stop a slot, record a scale step) by
    /// anyone but the admin token or a scaler whose capabilities name the
    /// pool (week 7, design decision 19).
    NotScaler,
    /// A slot the scaler may not use: past the pool's `max`, or a worker
    /// of that id that is not the pool's (week 7).
    InvalidSlot,
    /// A slot start that a limit forbids: the pool's daily budget is spent,
    /// or the board runs as many scaled workers as `--max-scaled` allows
    /// (week 7, day 6).
    PoolCapped,
    /// A copilot request's cancel by anyone but the person who made it or
    /// an admin (week 7, day 7).
    NotRequester,
}

impl DenyRule {
    /// The `rule` written into `command_rejected`.
    pub fn as_str(self) -> &'static str {
        match self {
            DenyRule::UnknownTaskType => "policy.unknown_task_type",
            DenyRule::ActorKind => "policy.actor_kind",
            DenyRule::UnknownWorker => "policy.unknown_worker",
            DenyRule::WorkerDisabled => "policy.worker_disabled",
            DenyRule::WorkerNotInPolicy => "policy.claim_workers",
            DenyRule::WorkerLacksCapability => "policy.worker_capabilities",
            DenyRule::InputSchema => "policy.input_schema",
            DenyRule::OutputSchema => "policy.output_schema",
            DenyRule::Scope => "policy.scope",
            DenyRule::NotCreator => "policy.not_creator",
            DenyRule::SelfApproval => "policy.self_approval",
            DenyRule::NotApprover => "policy.approve_workers",
            DenyRule::TranscriptReader => "policy.transcript_read",
            DenyRule::NotAdmin => "policy.admin_only",
            DenyRule::InvalidPolicy => "policy.invalid_policy",
            DenyRule::InvalidPool => "pool.invalid",
            DenyRule::UnknownPool => "pool.unknown",
            DenyRule::NotScaler => "pool.not_scaler",
            DenyRule::InvalidSlot => "pool.slot",
            DenyRule::PoolCapped => "pool.capped",
            DenyRule::NotRequester => "copilot.not_requester",
        }
    }

    /// The command was malformed (400), rather than forbidden to this actor
    /// (403).
    pub fn is_invalid_input(self) -> bool {
        matches!(
            self,
            DenyRule::UnknownTaskType
                | DenyRule::InputSchema
                | DenyRule::OutputSchema
                | DenyRule::InvalidPolicy
                | DenyRule::InvalidPool
                | DenyRule::UnknownPool
                | DenyRule::InvalidSlot
        )
    }
}

impl Denial {
    fn new(rule: DenyRule, reason: impl Into<String>) -> Self {
        Denial {
            rule,
            reason: reason.into(),
        }
    }

    /// The refusal for a task type with no policy file.
    pub fn unknown_task_type(task_type: &str) -> Self {
        Denial::new(
            DenyRule::UnknownTaskType,
            format!("no policy for task type {task_type:?}"),
        )
    }

    /// The refusal for a policy command whose result is not a valid policy.
    pub fn invalid_policy(reason: impl Into<String>) -> Self {
        Denial::new(DenyRule::InvalidPolicy, reason)
    }

    /// A pool change that would leave a pool no file could hold.
    pub fn invalid_pool(reason: impl Into<String>) -> Self {
        Denial::new(DenyRule::InvalidPool, reason)
    }

    /// A pool command for a pool the board does not have.
    pub fn unknown_pool(pool: &str) -> Self {
        Denial::new(DenyRule::UnknownPool, format!("no pool named {pool:?}"))
    }

    /// A slot the scaler may not use.
    pub fn invalid_slot(reason: impl Into<String>) -> Self {
        Denial::new(DenyRule::InvalidSlot, reason)
    }

    /// A slot start a limit forbids (week 7, day 6).
    pub fn pool_capped(reason: impl Into<String>) -> Self {
        Denial::new(DenyRule::PoolCapped, reason)
    }

    /// The `command_rejected` event that records this refusal.
    pub fn to_event(&self, command: &Command) -> EventKind {
        EventKind::CommandRejected {
            command: command.clone(),
            rule: self.rule.as_str().to_owned(),
            reason: self.reason.clone(),
        }
    }
}

/// What a bearer token may do, whichever actor it acts as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// The admin role: every command. Day 2 adds the registry commands,
    /// which need it.
    Admin,
    /// A worker's token (agent, human or copilot): task commands as its
    /// actor kind, and claims and lease commands as its own worker. Its
    /// actor is built from its worker record, so it cannot name another.
    Worker,
    /// A connector's token: create, update, cancel and comment only.
    Connector,
    /// A scaler's token (week 7, design decision 19): start and stop its
    /// pools' slots and record scale steps, and read demand and pools. It
    /// never claims, submits, approves, creates a task or changes a policy
    /// or a pool.
    Scaler,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Admin => "admin",
            Scope::Worker => "worker",
            Scope::Connector => "connector",
            Scope::Scaler => "scaler",
        }
    }
}

/// Does the token's `scope` cover `command`? The first check on every
/// command, before its task is read: a command outside the scope is
/// refused the same way whatever the task, or the queue, holds.
///
/// Scope is about the token; [`authorize`] then checks the actor against
/// the task type's policy. Both must allow a command.
pub fn check_scope(scope: Scope, command: &Command) -> Result<(), Denial> {
    let allowed = match scope {
        Scope::Admin => true,
        // A scaler's token issues a scaler's commands and nothing else.
        Scope::Scaler => command.is_scaler(),
        // The registry is the admin's alone: no worker can register another
        // or widen its own capabilities.
        _ if command.is_registry() => false,
        // Nor does any other token start or stop a pool's workers.
        _ if command.is_scaler() => false,
        Scope::Worker => true,
        Scope::Connector => matches!(
            command,
            Command::Create(_)
                | Command::Update { .. }
                | Command::Cancel { .. }
                | Command::Comment { .. }
        ),
    };
    if allowed {
        Ok(())
    } else {
        Err(Denial::new(
            DenyRule::Scope,
            format!("a {} token cannot {}", scope.as_str(), command.name()),
        ))
    }
}

/// May `actor`, holding a token of `scope`, issue a policy command: create
/// a task type or move one to another rung (week 6, design decision 16)?
///
/// Only an admin person may: the admin token, or a person named in
/// `admins` (`board serve --admin`), whether at the CLI, signed in to the
/// UI, or through their copilot, which acts as its owner. Never an agent, a
/// connector or a pipeline, however the policy reads.
pub fn authorize_policy(actor: &Actor, scope: Scope, admins: &[String]) -> Result<(), Denial> {
    authorize_admin_person(actor, scope, admins, "change task types")
}

/// May `actor`, holding a token of `scope`, change a pool (week 7, design
/// decision 19)? The same rule as [`authorize_policy`]: only an admin
/// person, at the CLI, in the UI, or through their copilot over MCP with a
/// confirm. Never an agent, a connector, or the scaler.
pub fn authorize_pool(actor: &Actor, scope: Scope, admins: &[String]) -> Result<(), Denial> {
    authorize_admin_person(actor, scope, admins, "change pools")
}

/// May `actor`, holding a token of `scope`, issue a scaler's command on
/// `pool` (week 7, design decision 19)? `scaler` is the worker record
/// behind a scaler's token, as the handler read it.
///
/// The admin token may, and a scaler whose capabilities name the pool. No
/// one else: not an admin person, an agent or a connector, so starting a
/// worker stays with the process people set up to do it.
pub fn authorize_scaler(
    actor: &Actor,
    scope: Scope,
    scaler: Option<&Worker>,
    pool: &str,
) -> Result<(), Denial> {
    if scope == Scope::Admin {
        return Ok(());
    }
    match (actor, scaler) {
        (Actor::Scaler { name }, Some(worker))
            if scope == Scope::Scaler
                && worker.id.as_str() == name
                && worker.kind == WorkerKind::Scaler
                && worker.status == WorkerStatus::Active =>
        {
            if worker.can_do(pool) {
                Ok(())
            } else {
                Err(Denial::new(
                    DenyRule::NotScaler,
                    format!("scaler {name} does not scale pool {pool}"),
                ))
            }
        }
        _ => Err(Denial::new(
            DenyRule::NotScaler,
            format!(
                "only the admin token or a scaler of pool {pool} starts or stops its workers, \
                 and this {} is neither",
                actor.kind().as_str()
            ),
        )),
    }
}

fn authorize_admin_person(
    actor: &Actor,
    scope: Scope,
    admins: &[String],
    what: &str,
) -> Result<(), Denial> {
    if scope == Scope::Admin {
        return Ok(());
    }
    match actor {
        Actor::Human { id, .. } if admins.iter().any(|admin| admin == id) => Ok(()),
        Actor::Human { id, .. } => Err(Denial::new(
            DenyRule::NotAdmin,
            format!("only an admin person can {what}, and {id} is not one"),
        )),
        other => Err(Denial::new(
            DenyRule::NotAdmin,
            format!(
                "only an admin person can {what}, and this {} is not a person",
                other.kind().as_str()
            ),
        )),
    }
}

/// May `actor` issue `command` under the task type's `policy`?
///
/// `task` is the task the command acts on (`None` for a create), and
/// `worker` is the registered worker behind the actor ([`Actor::worker`]),
/// as the handler read it (`None` if there is none). This checks only who may do what;
/// whether the task's state allows it, and whether a lease command comes
/// from the lease holder, is `magent_core::decide`'s job.
///
/// The checks run in a fixed order so a refusal names a predictable rule:
/// the policy fits the task, then the worker behind the actor (an agent, or
/// a person acting through a worker record) is known and active, then the
/// actor kind, then (for a claim) the worker both ways, then the inputs or
/// the result against their schema. The token's scope ([`check_scope`]) is
/// checked before all of these.
pub fn authorize(
    command: &Command,
    actor: &Actor,
    task: Option<&Task>,
    policy: &Policy,
    worker: Option<&Worker>,
) -> Decision {
    authorize_as(command, actor, Scope::Worker, task, policy, worker)
}

/// [`authorize`] for the holder of a token with `scope`. The scope matters
/// to change B: an admin may update or cancel any task, anyone else only
/// the tasks they created.
pub fn authorize_as(
    command: &Command,
    actor: &Actor,
    scope: Scope,
    task: Option<&Task>,
    policy: &Policy,
    worker: Option<&Worker>,
) -> Decision {
    match check(command, actor, scope, task, policy, worker) {
        Ok(()) => Decision::Allow,
        Err(denial) => Decision::Deny(denial),
    }
}

fn check(
    command: &Command,
    actor: &Actor,
    scope: Scope,
    task: Option<&Task>,
    policy: &Policy,
    worker: Option<&Worker>,
) -> Result<(), Denial> {
    let task_type = match (command, task) {
        (Command::Create(new), _) => new.task_type.as_str(),
        (_, Some(task)) => task.task_type.as_str(),
        // Nothing to judge: decide() refuses a command on a missing task.
        (_, None) => return Ok(()),
    };
    if task_type != policy.task_type() {
        return Err(Denial::new(
            DenyRule::UnknownTaskType,
            format!(
                "task type {task_type:?} was checked against the {:?} policy",
                policy.task_type()
            ),
        ));
    }
    // Week 7, day 7: any active agent worker may take a person's copilot
    // request; its labels are matched against the task by `decide`, and
    // the person's right to the task was checked when they asked.
    if let Command::Claim { target } = command
        && target.is_copilot()
    {
        return check_copilot_claim(actor, worker);
    }
    // A claim's rights depend on the type, not on which task of it.
    if let Command::Claim { .. } = command {
        return check_may_claim(actor, policy, worker);
    }
    if let Command::RequestCopilot { .. } = command {
        return check_copilot_request(actor, policy, worker);
    }
    if let Command::CancelCopilotRequest { .. } = command {
        let task = task.expect("a task command reaches here with its task");
        let requester = task.copilot.as_ref().map(|c| c.person.as_str());
        return match (actor, requester) {
            _ if scope == Scope::Admin => Ok(()),
            (Actor::Human { id, .. }, Some(person)) if id == person => Ok(()),
            // No request to cancel: decide says so.
            (_, None) => Ok(()),
            _ => Err(Denial::new(
                DenyRule::NotRequester,
                "only the person who asked for a copilot, or an admin, cancels the request",
            )),
        };
    }

    let worker = known_worker(actor, worker)?;
    let kind = actor.kind();
    let allowed: &[ActorKind] = match command {
        Command::Create(_) => &policy.create().kinds,
        // Change B: only the task's creator (the same person, whichever
        // worker they act through, or the same agent) or an admin.
        Command::Update { .. } | Command::Cancel { .. } => {
            let task = task.expect("a task command reaches here with its task");
            if scope != Scope::Admin && !actor.same_principal(&task.created_by) {
                return Err(Denial::new(
                    DenyRule::NotCreator,
                    format!("only the task's creator or an admin can {}", command.name()),
                ));
            }
            return match command {
                Command::Update {
                    patch:
                        TaskPatch {
                            inputs: Some(inputs),
                            ..
                        },
                    ..
                } => check_inputs(policy, inputs),
                _ => Ok(()),
            };
        }
        // Any actor the board knows may comment; an agent's worker was
        // checked above.
        Command::Comment { .. } => return Ok(()),
        // Week 7, day 7: the agent working a person's task as their
        // copilot keeps the lease and may end it, whatever kinds the type
        // lets claim; its submit is refused by `decide`, which says why.
        Command::Heartbeat { .. } | Command::Release { .. } | Command::Submit { .. }
            if copilot_holder(actor, task) =>
        {
            return Ok(());
        }
        // A claim returned above, through check_may_claim.
        Command::Claim { .. }
        | Command::Heartbeat { .. }
        | Command::Release { .. }
        | Command::Submit { .. } => &policy.claim().kinds,
        // Copilot requests returned above.
        Command::RequestCopilot { .. } | Command::CancelCopilotRequest { .. } => {
            unreachable!("returned above")
        }
        Command::ExpireLease { .. } | Command::ExpireTranscript { .. } => &[ActorKind::System],
        Command::Approve { .. } | Command::Reject { .. } => &policy.approve().kinds,
        // check_scope keeps these to admins; they name no task type.
        Command::RegisterWorker(_)
        | Command::ChangeCapabilities { .. }
        | Command::ChangeLabels { .. }
        | Command::DisableWorker { .. }
        | Command::EnableWorker { .. }
        | Command::RotateToken { .. } => return check_scope(scope, command),
        // A policy command names no task's policy: see authorize_policy.
        Command::CreateTaskType { .. }
        | Command::SetRung { .. }
        | Command::SetMaxConcurrent { .. }
        | Command::ChangePool { .. } => {
            return Err(Denial::new(
                DenyRule::NotAdmin,
                "a policy command is authorised by authorize_policy, against the board's admins",
            ));
        }
        // A scaler's command names no task's policy: see authorize_scaler.
        Command::StartSlot { .. }
        | Command::StopSlot { .. }
        | Command::RecordScale { .. }
        | Command::ReportCapacity { .. } => {
            return Err(Denial::new(
                DenyRule::NotScaler,
                "a scaler's command is authorised by authorize_scaler, against its pools",
            ));
        }
    };
    if !allowed.contains(&kind) {
        return Err(Denial::new(
            DenyRule::ActorKind,
            format!(
                "{} actors cannot {} {task_type} tasks",
                kind.as_str(),
                command.name()
            ),
        ));
    }

    match command {
        Command::Create(new) => check_inputs(policy, &new.inputs),
        Command::Submit { result, .. } => match policy.output_schema() {
            Some(schema) => schema.check(result).map_err(|reason| {
                Denial::new(
                    DenyRule::OutputSchema,
                    format!("result does not match the {task_type} output_schema: {reason}"),
                )
            }),
            None => Ok(()),
        },
        Command::Approve { .. } | Command::Reject { .. } => {
            let task = task.expect("a task command reaches here with its task");
            check_review(command, actor, scope, task, policy, worker)
        }
        // Update and cancel returned after the creator check, a claim
        // before the actor kind.
        Command::Claim { .. }
        | Command::RequestCopilot { .. }
        | Command::CancelCopilotRequest { .. }
        | Command::Update { .. }
        | Command::Cancel { .. }
        | Command::Comment { .. }
        | Command::Heartbeat { .. }
        | Command::Release { .. }
        | Command::ExpireLease { .. }
        | Command::ExpireTranscript { .. } => Ok(()),
        // Registry commands returned after the scope check above.
        Command::RegisterWorker(_)
        | Command::ChangeCapabilities { .. }
        | Command::ChangeLabels { .. }
        | Command::DisableWorker { .. }
        | Command::EnableWorker { .. }
        | Command::RotateToken { .. }
        | Command::CreateTaskType { .. }
        | Command::SetRung { .. }
        | Command::SetMaxConcurrent { .. }
        | Command::ChangePool { .. }
        | Command::StartSlot { .. }
        | Command::StopSlot { .. }
        | Command::RecordScale { .. }
        | Command::ReportCapacity { .. } => Ok(()),
    }
}

/// An agent, or a person acting through a worker record, acts only through a
/// registered, active worker. Other actors have no worker.
///
/// This holds for every command, lease commands included: a disabled worker
/// cannot heartbeat, release or submit. Disabling it also releases its
/// leases, so its tasks go back to the queue at once.
fn known_worker<'w>(
    actor: &Actor,
    worker: Option<&'w Worker>,
) -> Result<Option<&'w Worker>, Denial> {
    let Some(id) = actor.worker() else {
        return Ok(None);
    };
    let worker = worker.filter(|w| w.id == *id).ok_or_else(|| {
        Denial::new(
            DenyRule::UnknownWorker,
            format!("worker {id} is not registered"),
        )
    })?;
    if worker.status != WorkerStatus::Active {
        return Err(Denial::new(
            DenyRule::WorkerDisabled,
            format!("worker {id} is {}", worker.status.as_str()),
        ));
    }
    Ok(Some(worker))
}

/// May `actor`, through `worker`, claim tasks of the policy's type? The
/// rights [`authorize`] checks on a claim, which depend on the type alone:
/// a claim of the next task over several types asks this of each type
/// before it reads the queue, so a type the actor may not claim does not
/// hide the others.
pub fn may_claim(actor: &Actor, policy: &Policy, worker: Option<&Worker>) -> Decision {
    match check_may_claim(actor, policy, worker) {
        Ok(()) => Decision::Allow,
        Err(denial) => Decision::Deny(denial),
    }
}

fn check_may_claim(actor: &Actor, policy: &Policy, worker: Option<&Worker>) -> Result<(), Denial> {
    let worker = known_worker(actor, worker)?;
    let kind = actor.kind();
    if !policy.claim().kinds.contains(&kind) {
        return Err(Denial::new(
            DenyRule::ActorKind,
            format!(
                "{} actors cannot claim {} tasks",
                kind.as_str(),
                policy.task_type()
            ),
        ));
    }
    // Agents and people claim (change A); either acts through a worker
    // record, checked both ways. A person with no record cannot claim.
    let worker = worker
        .ok_or_else(|| Denial::new(DenyRule::UnknownWorker, "a claim needs a registered worker"))?;
    check_claim(policy, worker)
}

/// Is `actor` the agent working `task` as a person's copilot (week 7, day
/// 7)?
fn copilot_holder(actor: &Actor, task: Option<&Task>) -> bool {
    let holder = task
        .and_then(|t| t.copilot.as_ref())
        .and_then(|c| c.worker.as_ref());
    matches!(actor, Actor::Agent { worker, .. } if Some(worker) == holder)
}

/// A claim of a person's copilot request (week 7, day 7): an active agent
/// worker, whatever its capabilities; `decide` matches its labels.
fn check_copilot_claim(actor: &Actor, worker: Option<&Worker>) -> Result<(), Denial> {
    known_worker(actor, worker)?;
    if actor.kind() != ActorKind::Agent {
        return Err(Denial::new(
            DenyRule::ActorKind,
            format!(
                "{} actors cannot take a copilot request: only an agent worker can",
                actor.kind().as_str()
            ),
        ));
    }
    Ok(())
}

/// May the person `actor` ask for a copilot on a task of the policy's type
/// (week 7, day 7)? Only if they may claim it themselves: the type lets
/// people claim, and `worker`, one of their own `human` or `copilot`
/// records, passes the claim check both ways. A person signed in to the
/// web UI acts through no record, so the handler passes theirs.
fn check_copilot_request(
    actor: &Actor,
    policy: &Policy,
    worker: Option<&Worker>,
) -> Result<(), Denial> {
    let Actor::Human { id, .. } = actor else {
        return Err(Denial::new(
            DenyRule::ActorKind,
            format!(
                "{} actors cannot ask for a copilot: only a person can",
                actor.kind().as_str()
            ),
        ));
    };
    let record = match actor.worker() {
        Some(_) => known_worker(actor, worker)?,
        None => worker.filter(|w| {
            w.owner == *id
                && matches!(w.kind, WorkerKind::Human | WorkerKind::Copilot)
                && w.status == WorkerStatus::Active
        }),
    };
    if !policy.claim().kinds.contains(&ActorKind::Human) {
        return Err(Denial::new(
            DenyRule::ActorKind,
            format!(
                "people cannot claim {} tasks, so no one can ask for a copilot on one",
                policy.task_type()
            ),
        ));
    }
    let record = record.ok_or_else(|| {
        Denial::new(
            DenyRule::UnknownWorker,
            format!(
                "a copilot request needs a person who may claim {} tasks themselves: \
                 {id} has no active human worker record",
                policy.task_type()
            ),
        )
    })?;
    check_claim(policy, record)
}

/// A claim is checked both ways: the type's policy must allow the worker,
/// and the worker must list the type among its capabilities.
fn check_claim(policy: &Policy, worker: &Worker) -> Result<(), Denial> {
    let task_type = policy.task_type();
    if let Some(allowed) = &policy.claim().workers
        && !allowed.contains(&worker.id)
    {
        return Err(Denial::new(
            DenyRule::WorkerNotInPolicy,
            format!(
                "the {task_type} policy does not let worker {} claim",
                worker.id
            ),
        ));
    }
    if !worker.can_do(task_type) {
        return Err(Denial::new(
            DenyRule::WorkerLacksCapability,
            format!(
                "worker {} does not list {task_type} in its capabilities",
                worker.id
            ),
        ));
    }
    Ok(())
}

/// The approval gate, past the actor kind: a person, not through a copilot
/// worker; never the one who submitted the result, unless they review with
/// the admin token; and, when the policy lists reviewers, one of them (an
/// admin is always one).
///
/// Admins may approve their own work (decided 9 December 2026): on a
/// one-person board the admin is also the only person who can sign off.
/// Everyone else still cannot review a result they submitted.
fn check_review(
    command: &Command,
    actor: &Actor,
    scope: Scope,
    task: &Task,
    policy: &Policy,
    worker: Option<&Worker>,
) -> Result<(), Denial> {
    let task_type = policy.task_type();
    if let Some(worker) = worker
        && worker.kind == WorkerKind::Copilot
    {
        return Err(Denial::new(
            DenyRule::ActorKind,
            format!(
                "a person must {} {task_type} results themselves, not through copilot worker {}",
                command.name(),
                worker.id
            ),
        ));
    }
    if scope == Scope::Admin {
        return Ok(());
    }
    if let Some(submission) = &task.submission
        && submission.by.same_principal(actor)
    {
        return Err(Denial::new(
            DenyRule::SelfApproval,
            format!("the submitter of a result cannot {} it", command.name()),
        ));
    }
    if let Some(allowed) = &policy.approve().workers
        && !worker.is_some_and(|w| allowed.contains(&w.id))
    {
        let who = worker.map_or_else(|| "this actor".to_owned(), |w| format!("worker {}", w.id));
        return Err(Denial::new(
            DenyRule::NotApprover,
            format!(
                "the {task_type} policy does not let {who} {}",
                command.name()
            ),
        ));
    }
    Ok(())
}

fn check_inputs(policy: &Policy, inputs: &serde_json::Value) -> Result<(), Denial> {
    policy.input_schema().check(inputs).map_err(|reason| {
        Denial::new(
            DenyRule::InputSchema,
            format!(
                "inputs do not match the {} input_schema: {reason}",
                policy.task_type()
            ),
        )
    })
}

/// May the holder of a token read `task`'s session transcripts (week 3,
/// T2.4)? Reading is not a command and writes no event; the routes that
/// serve transcripts ask this first.
///
/// Admins always may. Otherwise only a person, not through a copilot
/// worker: the task's creator, someone who submitted a result with a
/// transcript (`submitters`, read from the task's history), or whoever the
/// type's `transcripts.read` rule allows, which defaults to its `approve`
/// rule. Agents and connectors are refused, even as the task's creator.
pub fn check_transcript_read(
    actor: &Actor,
    scope: Scope,
    task: &Task,
    policy: &Policy,
    worker: Option<&Worker>,
    submitters: &[Actor],
) -> Result<(), Denial> {
    if scope == Scope::Admin {
        return Ok(());
    }
    let task_type = policy.task_type();
    let refuse = |why: String| Err(Denial::new(DenyRule::TranscriptReader, why));
    if actor.kind() != ActorKind::Human {
        return refuse(format!(
            "{} actors cannot read {task_type} transcripts",
            actor.kind().as_str()
        ));
    }
    if let Some(worker) = worker
        && worker.kind == WorkerKind::Copilot
    {
        return refuse(format!(
            "a person reads {task_type} transcripts themselves, not through copilot worker {}",
            worker.id
        ));
    }
    if actor.same_principal(&task.created_by)
        || task
            .submission
            .as_ref()
            .is_some_and(|s| s.by.same_principal(actor))
        || submitters.iter().any(|s| s.same_principal(actor))
    {
        return Ok(());
    }
    let (kinds, workers) = match &policy.transcripts().read {
        Some(read) => (&read.kinds, &read.workers),
        None => (&policy.approve().kinds, &policy.approve().workers),
    };
    if !kinds.contains(&actor.kind()) {
        return refuse(format!(
            "the {task_type} policy does not let {} actors read its transcripts",
            actor.kind().as_str()
        ));
    }
    if let Some(allowed) = workers
        && !worker.is_some_and(|w| allowed.contains(&w.id))
    {
        let who = worker.map_or_else(|| "this person".to_owned(), |w| format!("worker {}", w.id));
        return refuse(format!(
            "the {task_type} policy does not let {who} read its transcripts"
        ));
    }
    Ok(())
}
