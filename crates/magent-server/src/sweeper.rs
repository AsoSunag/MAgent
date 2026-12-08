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
//! The sweeper only ever sends `ExpireLease`, and only as `System`: no API
//! token maps to `System`, so nothing else can.

use std::time::Duration;

use magent_core::{Actor, Command, LeaseId, TaskId};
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
                | Outcome::WorkerAccepted { .. } => {
                    unreachable!("ExpireLease is not a create, a claim or a registry command")
                }
            }
        }
        // Upload tokens outlive their claims until they expire (D8).
        self.store().purge_upload_tokens(now).await?;
        Ok(sweep)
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
                    for (lease, refusal) in &sweep.refused {
                        tracing::warn!(%lease, rule = refusal.rule(), "lease expiry refused");
                    }
                }
                Err(err) => tracing::error!(error = %err, "lease sweep failed"),
            }
        }
    })
}
