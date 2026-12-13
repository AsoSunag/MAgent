//! The inbox (week 2, T4.1): what one token's holder may do next. A person
//! at the CLI sees the queued tasks they may claim and the results they may
//! review; an agent sees its claimable work. Both lists come from the same
//! checks a command would meet ([`check_scope`] then [`authorize_as`]), so
//! the inbox never offers what the board would refuse.

use magent_core::{ClaimTarget, Command, Task, TaskState, Worker};
use magent_policy::{PolicySet, PoolSet, authorize_as, check_scope};
use magent_store::StoreError;
use serde::Serialize;

use crate::app::{App, Principal};
use crate::pools::{could_claim, pool_could_claim};

/// The tasks a principal may act on, newest first.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Inbox {
    /// The worker the token acts through, if any.
    pub worker: Option<Worker>,
    /// Queued tasks the worker may claim: the type is in its capabilities,
    /// the type's policy lets it claim, and its labels meet the task's
    /// requirements.
    pub claim: Vec<Task>,
    /// Results awaiting approval that the principal may approve or reject:
    /// a person the type's approve rule allows, never the submitter.
    pub review: Vec<Task>,
}

/// A task as `GET /tasks` and `GET /tasks/{id}` show it (week 7): the task,
/// and whether it is `unmatched`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskView {
    #[serde(flatten)]
    pub task: Task,
    /// A blocked or queued task with requirements that no active worker
    /// and no pool's worker may claim: none is allowed by the type's
    /// policy, lists the type and has labels that meet them. It would wait
    /// silently, so the view says so. Absent when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unmatched: bool,
}

/// Whether `task` waits for a worker that does not exist: see
/// [`TaskView::unmatched`]. `workers` is every registered worker and
/// `pools` every pool on the board (week 7, day 3): a pool whose worker
/// could claim the task means the scaler can start one.
pub fn unmatched(task: &Task, policies: &PolicySet, workers: &[Worker], pools: &PoolSet) -> bool {
    if task.requires.is_empty() || !matches!(task.state, TaskState::Blocked | TaskState::Queued) {
        return false;
    }
    if policies.get(&task.task_type).is_none() {
        return false;
    }
    !workers
        .iter()
        .any(|worker| could_claim(task, policies, worker))
        && !pools
            .iter()
            .any(|pool| pool_could_claim(task, policies, pool))
}

impl App {
    /// Tasks as the API shows them, with `unmatched` worked out against the
    /// registry as it is now.
    pub async fn task_views(&self, tasks: Vec<Task>) -> Result<Vec<TaskView>, StoreError> {
        let policies = self.policies();
        let (workers, pools) = if tasks.iter().any(|t| !t.requires.is_empty()) {
            (self.store().workers().await?, self.pool_set().await?)
        } else {
            (Vec::new(), PoolSet::default())
        };
        Ok(tasks
            .into_iter()
            .map(|task| TaskView {
                unmatched: unmatched(&task, &policies, &workers, &pools),
                task,
            })
            .collect())
    }

    /// The inbox of the holder of `principal`'s token.
    pub async fn inbox(&self, principal: &Principal) -> Result<Inbox, StoreError> {
        let worker = match principal.actor.worker() {
            Some(id) => self.store().worker(id).await?,
            None => None,
        };
        let policies = self.policies();
        let allowed = |command: Command, task: &Task| {
            let Some(policy) = policies.get(&task.task_type) else {
                return false;
            };
            check_scope(principal.scope, &command).is_ok()
                && authorize_as(
                    &command,
                    &principal.actor,
                    principal.scope,
                    Some(task),
                    policy,
                    worker.as_ref(),
                )
                .is_allowed()
        };
        let labels = worker
            .as_ref()
            .map(|w| w.labels.clone())
            .unwrap_or_default();
        let mut claim = Vec::new();
        let mut review = Vec::new();
        for task in self.store().tasks().await? {
            let (command, list) = match task.state {
                // Week 7, day 7: a task held for a copilot request is no
                // one's to claim from the queue.
                TaskState::Queued if task.copilot.is_some() => continue,
                TaskState::Queued => (
                    Command::Claim {
                        target: ClaimTarget::Task { id: task.id },
                    },
                    &mut claim,
                ),
                TaskState::AwaitingApproval => (Command::Approve { id: task.id }, &mut review),
                _ => continue,
            };
            // Week 7: a queued task is claimable only if the worker's labels
            // meet its requirements, as the claim itself would check.
            let labels_met = task.state != TaskState::Queued || task.requires.matches(&labels);
            if labels_met && allowed(command, &task) {
                list.push(task);
            }
        }
        // Task ids are monotonic ULIDs (`App::mint_task_id`): newest first is
        // the ids in reverse, even for tasks created in the same millisecond.
        claim.sort_by_key(|task| std::cmp::Reverse(task.id));
        review.sort_by_key(|task| std::cmp::Reverse(task.id));
        Ok(Inbox {
            worker,
            claim,
            review,
        })
    }
}
