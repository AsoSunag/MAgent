use magent_core::{Actor, ActorKind, Command, EventKind, Task, Worker, WorkerStatus};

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

/// May `actor` issue `command` under the task type's `policy`?
///
/// `task` is the task the command acts on (`None` for a create), and
/// `worker` is the registered worker behind an agent actor, as the handler
/// read it (`None` if there is none). This checks only who may do what;
/// whether the task's state allows it, and whether a lease command comes
/// from the lease holder, is `magent_core::decide`'s job.
///
/// The checks run in a fixed order so a refusal names a predictable rule:
/// the policy fits the task, then the worker behind an agent is known and
/// active, then the actor kind, then (for a claim) the worker both ways, then
/// the inputs or the result against their schema.
pub fn authorize(
    command: &Command,
    actor: &Actor,
    task: Option<&Task>,
    policy: &Policy,
    worker: Option<&Worker>,
) -> Decision {
    match check(command, actor, task, policy, worker) {
        Ok(()) => Decision::Allow,
        Err(denial) => Decision::Deny(denial),
    }
}

fn check(
    command: &Command,
    actor: &Actor,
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
        Command::Create(_) | Command::Update { .. } | Command::Cancel { .. } => {
            &policy.create().kinds
        }
        // Any actor the board knows may comment; an agent's worker was
        // checked above.
        Command::Comment { .. } => return Ok(()),
        Command::Claim { .. }
        | Command::Heartbeat { .. }
        | Command::Release { .. }
        | Command::Submit { .. } => &policy.claim().kinds,
        Command::ExpireLease { .. } => &[ActorKind::System],
    };
    if !allowed.contains(&kind) {
        return Err(Denial::new(
            DenyRule::ActorKind,
            format!(
                "{} actors cannot {} {task_type} tasks",
                kind_label(kind),
                command.name()
            ),
        ));
    }

    match command {
        Command::Create(new) => check_inputs(policy, &new.inputs),
        Command::Update { patch, .. } => match &patch.inputs {
            Some(inputs) => check_inputs(policy, inputs),
            None => Ok(()),
        },
        Command::Claim { .. } => {
            // Only agents reach here (the loader allows no other claim
            // kind), so known_worker has returned their worker.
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
        Command::Cancel { .. }
        | Command::Comment { .. }
        | Command::Heartbeat { .. }
        | Command::Release { .. }
        | Command::ExpireLease { .. } => Ok(()),
    }
}

/// An agent acts only through a registered, active worker. Other actors
/// have no worker.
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

fn kind_label(kind: ActorKind) -> &'static str {
    match kind {
        ActorKind::Human => "human",
        ActorKind::Agent => "agent",
        ActorKind::Connector => "connector",
        ActorKind::Pipeline => "pipeline",
        ActorKind::System => "system",
    }
}
