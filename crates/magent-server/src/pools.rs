//! Week 7, day 3 (design decision 19): pools as board state, and demand.
//!
//! A pool describes one kind of worker the scaler may start. Pool files
//! seed a new board as `pool_created` ([`crate::App::open`]); from then on
//! the log holds them, and only an admin person changes one
//! ([`authorize_pool`]): the admin token, or a person `board serve --admin`
//! names, at the CLI, signed in to the UI, or through their copilot over MCP
//! once they confirm. Each change is one `pool_changed` on the pool's
//! stream, with who, why and the channel. A refusal is a `command_rejected`
//! on the same stream.
//!
//! `GET /demand` groups the queued and claimed tasks by type and
//! requirements, with the active workers and the pools that could take
//! each group, and each pool's wanted size. It reads; it never starts,
//! stops or hands out anything.

use std::collections::BTreeMap;

use magent_core::{
    Actor, ClaimTarget, Command, EventKind, Rejection, Selector, Task, TaskState, Worker, WorkerId,
    WorkerStatus,
};
use magent_policy::{Denial, PolicySet, Pool, PoolSet, Scope, authorize, authorize_pool};
use magent_store::{NewEvent, StoreError};
use serde::Serialize;
use time::OffsetDateTime;
use ulid::Ulid;

use crate::app::{App, HandleError, Outcome, Refusal};
use crate::policies::CHANNELS;

impl App {
    /// Run a pool command: an admin person, a reason and a known channel,
    /// a change that leaves a valid pool, then one append.
    pub(crate) async fn handle_pool(
        &self,
        scope: Scope,
        actor: Actor,
        command: Command,
        now: OffsetDateTime,
    ) -> Result<Outcome, HandleError> {
        if let Err(denial) = authorize_pool(&actor, scope, self.admins()) {
            return self
                .refuse_pool(&actor, &command, Refusal::Policy(denial), now)
                .await;
        }
        let Command::ChangePool {
            pool: name,
            changes,
            reason,
            channel,
            expected_revision,
        } = &command
        else {
            unreachable!("a pool command");
        };
        let invalid = |reason: String| Refusal::Policy(Denial::invalid_pool(reason));
        let reason = reason.trim();
        if reason.is_empty() {
            let refusal = invalid("reason: say why, for the pool's history".to_owned());
            return self.refuse_pool(&actor, &command, refusal, now).await;
        }
        if !CHANNELS.contains(&channel.as_str()) {
            let refusal = invalid(format!(
                "channel: must be one of {}, got {channel:?}",
                CHANNELS.join(", ")
            ));
            return self.refuse_pool(&actor, &command, refusal, now).await;
        }
        let Some(record) = self.store().pool(name).await? else {
            let refusal = Refusal::Policy(Denial::unknown_pool(name));
            return self.refuse_pool(&actor, &command, refusal, now).await;
        };
        if let Some(expected) = *expected_revision
            && expected != record.revision
        {
            let refusal = Refusal::State(Rejection::VersionConflict {
                expected,
                actual: record.revision,
            });
            return self.refuse_pool(&actor, &command, refusal, now).await;
        }
        let current = match Pool::from_value(&record.pool) {
            Ok(pool) => pool,
            Err(err) => {
                let refusal = invalid(format!("the pool on record no longer loads: {err}"));
                return self.refuse_pool(&actor, &command, refusal, now).await;
            }
        };
        let changed = match current
            .changed(changes)
            .and_then(|pool| pool.check_types(&self.policies()).map(|()| pool))
        {
            Ok(pool) => pool,
            Err(err) => return self.refuse_pool(&actor, &command, invalid(err), now).await,
        };
        if changed.doc() == current.doc() {
            let refusal = invalid(format!("the change leaves {name} as it is"));
            return self.refuse_pool(&actor, &command, refusal, now).await;
        }
        let event = NewEvent {
            id: Ulid::generate(),
            at: now,
            actor,
            kind: EventKind::PoolChanged {
                pool: changed.doc().clone(),
                reason: reason.to_owned(),
                channel: channel.clone(),
            },
        };
        let appended = self
            .store()
            .append_pool(name, Some(&record), vec![event])
            .await?;
        let pool = appended.pool.expect("a changed pool exists");
        tracing::info!(pool = name, revision = pool.revision, "pool changed");
        Ok(Outcome::PoolAccepted {
            events: appended.events,
            pool,
        })
    }

    /// Record a refused pool command on the pool's stream.
    pub(crate) async fn refuse_pool(
        &self,
        actor: &Actor,
        command: &Command,
        refusal: Refusal,
        now: OffsetDateTime,
    ) -> Result<Outcome, HandleError> {
        let name = command.pool_name().expect("a pool command names a pool");
        let event = NewEvent {
            id: Ulid::generate(),
            at: now,
            actor: actor.clone(),
            kind: refusal.to_event(command),
        };
        // A refusal bumps no version, so only a concurrent change of the
        // same pool can conflict: read again and retry once.
        for _ in 0..2 {
            let current = self.store().pool(name).await?;
            match self
                .store()
                .append_pool(name, current.as_ref(), vec![event.clone()])
                .await
            {
                Ok(mut appended) => {
                    let event = appended
                        .events
                        .pop()
                        .expect("append returns the event it wrote");
                    return Ok(Outcome::Refused { refusal, event });
                }
                Err(StoreError::PoolConflict { .. }) => continue,
                Err(err) => return Err(err.into()),
            }
        }
        Err(StoreError::PoolConflict {
            pool: name.to_owned(),
        }
        .into())
    }

    /// The pools the log holds, each checked as a file would be. One that
    /// no longer loads is left out and logged, so it never stops a read.
    pub async fn pool_set(&self) -> Result<PoolSet, StoreError> {
        let records = self.store().pools().await?;
        let (set, errors) = PoolSet::from_docs(records.iter().map(|r| (r.name.as_str(), &r.pool)));
        for error in errors {
            tracing::warn!(error, "a pool on the board does not load");
        }
        Ok(set)
    }

    /// What `GET /demand` shows, read from the board as it is now.
    pub async fn demand(&self) -> Result<Demand, StoreError> {
        let tasks = self.store().tasks().await?;
        let workers = self.store().workers().await?;
        let pools = self.pool_set().await?;
        let queued_since = self.store().queued_since().await?;
        Ok(demand(
            &tasks,
            &self.policies(),
            &workers,
            &pools,
            &queued_since,
            self.now(),
        ))
    }
}

/// The work waiting on the board, grouped for the scaler (week 7, design
/// decision 19).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Demand {
    /// One group per task type and effective requirements that has queued
    /// or claimed tasks, the oldest wait first.
    pub groups: Vec<DemandGroup>,
    /// Every pool, in name order, with the queued work it would serve and
    /// the size that work wants.
    pub pools: Vec<PoolDemand>,
}

/// Tasks of one type with the same requirements.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DemandGroup {
    pub task_type: String,
    pub requires: Selector,
    pub queued: u64,
    /// Claimed or in progress.
    pub claimed: u64,
    /// When the longest-waiting queued task joined the queue; absent when
    /// none is queued.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub oldest_queued_at: Option<OffsetDateTime>,
    /// How long it has waited, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_wait_seconds: Option<i64>,
    /// The active workers that could claim these tasks, by the same checks
    /// a claim meets: the type's policy, the capabilities and the labels.
    pub workers: Vec<WorkerId>,
    /// The pools whose workers could claim them, the one the scaler would
    /// use first: the fewest labels, then the name.
    pub pools: Vec<String>,
    /// No active worker and no pool could take these tasks: they would
    /// wait silently.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unmatched: bool,
}

/// One pool's share of the demand.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PoolDemand {
    pub pool: String,
    pub provider: String,
    pub min: u32,
    pub max: u32,
    pub tasks_per_worker: u32,
    /// Queued tasks for which this pool is the first choice.
    pub queued: u64,
    /// The size that work wants: `queued / tasks_per_worker`, rounded up,
    /// held between `min` and `max`. The other limits (provider capacity,
    /// budget, the board-wide ceiling) come on day 6.
    pub wanted: u32,
}

/// Whether `worker` could claim `task` now: active, its labels meet the
/// task's requirements, and the type's policy lets it claim. The checks
/// `unmatched` and the inbox make.
pub(crate) fn could_claim(task: &Task, policies: &PolicySet, worker: &Worker) -> bool {
    let Some(policy) = policies.get(&task.task_type) else {
        return false;
    };
    let claim = Command::Claim {
        target: ClaimTarget::Task { id: task.id },
    };
    worker.status == WorkerStatus::Active
        && task.requires.matches(&worker.labels)
        && authorize(&claim, &worker.actor(), Some(task), policy, Some(worker)).is_allowed()
}

/// Whether a worker of `pool` could claim `task`, checked against the
/// worker its first slot is registered as.
pub(crate) fn pool_could_claim(task: &Task, policies: &PolicySet, pool: &Pool) -> bool {
    pool.scale().max > 0 && could_claim(task, policies, &pool.slot_worker(1))
}

/// [`App::demand`] as a pure function of the board's state, for tests.
pub fn demand(
    tasks: &[Task],
    policies: &PolicySet,
    workers: &[Worker],
    pools: &PoolSet,
    queued_since: &BTreeMap<magent_core::TaskId, OffsetDateTime>,
    now: OffsetDateTime,
) -> Demand {
    // Grouped by type and requirements, in the order they print.
    let mut groups: BTreeMap<(String, String), (DemandGroup, &Task)> = BTreeMap::new();
    for task in tasks {
        let queued = task.state == TaskState::Queued;
        let claimed = matches!(task.state, TaskState::Claimed | TaskState::InProgress);
        if !queued && !claimed {
            continue;
        }
        let key = (task.task_type.clone(), task.requires.to_string());
        let (group, _) = groups.entry(key).or_insert_with(|| {
            (
                DemandGroup {
                    task_type: task.task_type.clone(),
                    requires: task.requires.clone(),
                    queued: 0,
                    claimed: 0,
                    oldest_queued_at: None,
                    oldest_wait_seconds: None,
                    workers: Vec::new(),
                    pools: Vec::new(),
                    unmatched: false,
                },
                task,
            )
        });
        if queued {
            group.queued += 1;
            if let Some(at) = queued_since.get(&task.id).copied()
                && group.oldest_queued_at.is_none_or(|oldest| at < oldest)
            {
                group.oldest_queued_at = Some(at);
            }
        } else {
            group.claimed += 1;
        }
    }

    let mut by_pool: BTreeMap<&str, u64> = BTreeMap::new();
    let mut out = Vec::with_capacity(groups.len());
    for (_, (mut group, sample)) in groups {
        group.oldest_wait_seconds = group
            .oldest_queued_at
            .map(|at| (now - at).whole_seconds().max(0));
        group.workers = workers
            .iter()
            .filter(|worker| could_claim(sample, policies, worker))
            .map(|worker| worker.id.clone())
            .collect();
        let mut serving: Vec<&Pool> = pools
            .iter()
            .filter(|pool| pool_could_claim(sample, policies, pool))
            .collect();
        serving.sort_by_key(|pool| (pool.worker().labels.len(), pool.name().to_owned()));
        if let Some(first) = serving.first() {
            *by_pool.entry(first.name()).or_default() += group.queued;
        }
        group.pools = serving.iter().map(|pool| pool.name().to_owned()).collect();
        group.unmatched = group.workers.is_empty() && group.pools.is_empty();
        out.push(group);
    }
    out.sort_by(|a, b| {
        let wait = |g: &DemandGroup| (g.oldest_queued_at.is_none(), g.oldest_queued_at);
        wait(a)
            .cmp(&wait(b))
            .then_with(|| a.task_type.cmp(&b.task_type))
            .then_with(|| a.requires.to_string().cmp(&b.requires.to_string()))
    });

    let pools = pools
        .iter()
        .map(|pool| {
            let scale = pool.scale();
            let queued = by_pool.get(pool.name()).copied().unwrap_or(0);
            let per = u64::from(scale.tasks_per_worker.max(1));
            let wanted = u32::try_from(queued.div_ceil(per)).unwrap_or(u32::MAX);
            PoolDemand {
                pool: pool.name().to_owned(),
                provider: pool.provider().to_owned(),
                min: scale.min,
                max: scale.max,
                tasks_per_worker: scale.tasks_per_worker,
                queued,
                wanted: wanted.clamp(scale.min, scale.max),
            }
        })
        .collect();
    Demand { groups: out, pools }
}
