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
        }
    }

    /// The command was malformed (400), rather than forbidden to this actor
    /// (403).
    pub fn is_invalid_input(self) -> bool {
        matches!(
            self,
            DenyRule::UnknownTaskType | DenyRule::InputSchema | DenyRule::OutputSchema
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
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Admin => "admin",
            Scope::Worker => "worker",
            Scope::Connector => "connector",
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
        // The registry is the admin's alone: no worker can register another
        // or widen its own capabilities.
        _ if command.is_registry() => false,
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
        Command::Claim { .. }
        | Command::Heartbeat { .. }
        | Command::Release { .. }
        | Command::Submit { .. } => &policy.claim().kinds,
        Command::ExpireLease { .. } => &[ActorKind::System],
        Command::Approve { .. } | Command::Reject { .. } => &policy.approve().kinds,
        // check_scope keeps these to admins; they name no task type.
        Command::RegisterWorker(_)
        | Command::ChangeCapabilities { .. }
        | Command::DisableWorker { .. }
        | Command::EnableWorker { .. }
        | Command::RotateToken { .. } => return check_scope(scope, command),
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
        Command::Claim { .. } => {
            // Agents and people claim (change A); either acts through a
            // worker record, checked both ways. A person with no record
            // cannot claim.
            let worker = worker.ok_or_else(|| {
                Denial::new(DenyRule::UnknownWorker, "a claim needs a registered worker")
            })?;
            check_claim(policy, worker)
        }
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
        // Update and cancel returned after the creator check.
        Command::Update { .. }
        | Command::Cancel { .. }
        | Command::Comment { .. }
        | Command::Heartbeat { .. }
        | Command::Release { .. }
        | Command::ExpireLease { .. } => Ok(()),
        // Registry commands returned after the scope check above.
        Command::RegisterWorker(_)
        | Command::ChangeCapabilities { .. }
        | Command::DisableWorker { .. }
        | Command::EnableWorker { .. }
        | Command::RotateToken { .. } => Ok(()),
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
/// worker; never the one who submitted the result; and, when the policy
/// lists reviewers, one of them (an admin is always one).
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
    if let Some(submission) = &task.submission
        && submission.by.same_principal(actor)
    {
        return Err(Denial::new(
            DenyRule::SelfApproval,
            format!("the submitter of a result cannot {} it", command.name()),
        ));
    }
    if scope == Scope::Admin {
        return Ok(());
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
