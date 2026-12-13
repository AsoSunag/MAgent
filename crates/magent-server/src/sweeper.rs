//! T5.2: the lease sweeper.
//!
//! A worker that stops heartbeating loses its task once the lease's
//! `expires_at` passes: `decide` already refuses its heartbeat, release and
//! submit from then on. The sweeper is what puts the task back in the queue.
//! Each sweep reads the handler's clock, finds every live lease that ran out
//! before it, and issues `ExpireLease` for each as the `System` actor through
//! [`App::handle`], the same path every other command takes. That writes
//! `lease_expired`, deletes the lease row and returns the task to `queued`.
//!
//! Week 3, T2.4: the same sweep deletes attached session transcripts older
//! than their type's `transcripts.retain_days` (90 by default). Each goes
//! through `ExpireTranscript`, which writes `transcript_expired` on the
//! task and drops the transcript's row; the sweep then deletes the file.
//!
//! The sweeper only ever sends `ExpireLease` and `ExpireTranscript`, and
//! only as `System`: no API token maps to `System`, so nothing else can.

use std::time::Duration;

use magent_core::{Actor, Command, LeaseId, TaskId, TranscriptId};
use time::Duration as Days;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::app::{App, HandleError, Outcome, Refusal};

/// What one sweep did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sweep {
    /// Leases that expired, with the task each returned to the queue.
    pub expired: Vec<(LeaseId, TaskId)>,
    /// Leases the sweep found expired but whose `ExpireLease` was refused,
    /// and why. This happens only when the lease changed between the read
    /// and the command, such as a submit or a release landing first; the
    /// refusal is recorded as `command_rejected` like any other.
    pub refused: Vec<(LeaseId, Refusal)>,
    /// Transcripts past their retention that were deleted, with their task.
    pub transcripts: Vec<(TranscriptId, TaskId)>,
}

impl App {
    /// Expire every lease that ran out before the clock's current time.
    ///
    /// Stops at the first store error; leases already expired stay expired,
    /// and the next sweep picks up the rest.
    pub async fn sweep(&self) -> Result<Sweep, HandleError> {
        let now = self.now();
        let mut sweep = Sweep::default();
        for (task, lease) in self.store().expired_leases(now).await? {
            let lease = lease.lease;
            match self
                .handle(Actor::System, Command::ExpireLease { lease })
                .await?
            {
                Outcome::Accepted { .. } => sweep.expired.push((lease, task)),
                Outcome::Refused { refusal, .. } => sweep.refused.push((lease, refusal)),
                // Only creates, claims of the next task and registry commands
                // end this way.
                Outcome::Existing { .. }
                | Outcome::NothingToClaim
                | Outcome::WorkerAccepted { .. }
                | Outcome::PolicyAccepted { .. }
                | Outcome::PoolAccepted { .. }
                | Outcome::SlotAccepted { .. }
                | Outcome::CapacityAccepted { .. } => {
                    unreachable!(
                        "ExpireLease is not a create, a claim, a registry or a policy command"
                    )
                }
            }
        }
        // Upload tokens outlive their claims until they expire (D8).
        self.store().purge_upload_tokens(now).await?;
        // A copilot claim's chat goes with the claim (week 7, day 7); this
        // catches what a failed drop at the claim's end left.
        self.store().purge_ended_chats().await?;
        self.expire_transcripts(now, &mut sweep).await?;
        Ok(sweep)
    }

    /// T2.4: expire every attached transcript older than its type keeps
    /// them. A refusal (the task changed under the sweep) is left for the
    /// next sweep, which reads the transcript again.
    async fn expire_transcripts(
        &self,
        now: time::OffsetDateTime,
        sweep: &mut Sweep,
    ) -> Result<(), HandleError> {
        for (stored, task_type) in self.store().attached_transcripts().await? {
            let Some(attached_at) = stored.attached_at else {
                continue;
            };
            // A type whose policy is gone keeps its transcripts: the board
            // refuses every command on it, this one included.
            let Some(retain_days) = self
                .policies()
                .get(&task_type)
                .map(|policy| policy.transcripts().retain_days)
            else {
                continue;
            };
            if now <= attached_at + Days::days(i64::from(retain_days)) {
                continue;
            }
            let command = Command::ExpireTranscript {
                id: stored.task,
                transcript: stored.id,
            };
            match self.handle(Actor::System, command).await? {
                Outcome::Accepted { .. } => {
                    self.delete_file(&stored.path);
                    sweep.transcripts.push((stored.id, stored.task));
                }
                Outcome::Refused { refusal, .. } => {
                    tracing::warn!(transcript = %stored.id, rule = refusal.rule(), "transcript expiry refused");
                }
                Outcome::Existing { .. }
                | Outcome::NothingToClaim
                | Outcome::WorkerAccepted { .. }
                | Outcome::PolicyAccepted { .. }
                | Outcome::PoolAccepted { .. }
                | Outcome::SlotAccepted { .. }
                | Outcome::CapacityAccepted { .. } => {
                    unreachable!(
                        "ExpireTranscript is not a create, a claim, a registry or a policy command"
                    )
                }
            }
        }
        Ok(())
    }
}

/// Run [`App::sweep`] every `every` until the returned task is aborted or the
/// runtime shuts down. The first sweep runs at once.
///
/// A failed sweep is logged and the loop carries on: the next tick tries the
/// same leases again.
pub fn spawn_sweeper(app: App, every: Duration) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(every);
        // After a slow sweep, wait a full period rather than sweep in a burst.
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            match app.sweep().await {
                Ok(sweep) => {
                    for (lease, task) in &sweep.expired {
                        tracing::info!(%lease, %task, "lease expired, task back in the queue");
                    }
                    for (transcript, task) in &sweep.transcripts {
                        tracing::info!(%transcript, %task, "transcript past its retention, deleted");
                    }
                    for (lease, refusal) in &sweep.refused {
                        tracing::warn!(%lease, rule = refusal.rule(), "lease expiry refused");
                    }
                }
                Err(err) => tracing::error!(error = %err, "lease sweep failed"),
            }
        }
    })
}
