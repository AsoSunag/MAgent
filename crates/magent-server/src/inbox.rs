//! The inbox (week 2, T4.1): what one token's holder may do next. A person
//! at the CLI sees the queued tasks they may claim and the results they may
//! review; an agent sees its claimable work. Both lists come from the same
//! checks a command would meet ([`check_scope`] then [`authorize_as`]), so
//! the inbox never offers what the board would refuse.

use magent_core::{ClaimTarget, Command, Task, TaskState, Worker};
use magent_policy::{authorize_as, check_scope};
use magent_store::StoreError;
use serde::Serialize;

use crate::app::{App, Principal};

/// The tasks a principal may act on, newest first.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Inbox {
    /// The worker the token acts through, if any.
    pub worker: Option<Worker>,
    /// Queued tasks the worker may claim: the type is in its capabilities
    /// and the type's policy lets it claim.
    pub claim: Vec<Task>,
    /// Results awaiting approval that the principal may approve or reject:
    /// a person the type's approve rule allows, never the submitter.
    pub review: Vec<Task>,
}

impl App {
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
        let mut claim = Vec::new();
        let mut review = Vec::new();
        for task in self.store().tasks().await? {
            let (command, list) = match task.state {
                TaskState::Queued => (
                    Command::Claim {
                        target: ClaimTarget::Task { id: task.id },
                    },
                    &mut claim,
                ),
                TaskState::AwaitingApproval => (Command::Approve { id: task.id }, &mut review),
                _ => continue,
            };
            if allowed(command, &task) {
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
