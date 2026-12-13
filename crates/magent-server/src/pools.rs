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
use std::sync::Arc;

use magent_core::{
    Actor, ClaimTarget, Command, Event, EventKind, NewWorker, PoolRecord, Rejection, Selector,
    Task, TaskId, TaskState, Worker, WorkerId, WorkerKind, WorkerStatus,
};
use magent_policy::{
    Denial, MAX_POOL_SIZE, PolicySet, Pool, PoolSet, Scope, authorize, authorize_pool,
    authorize_scaler,
};
use magent_store::{NewEvent, StoreError};
use serde::Serialize;
use time::OffsetDateTime;
use ulid::Ulid;

use crate::app::{App, HandleError, Outcome, Principal, Refusal};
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
        if command.is_scaler() {
            return self.handle_scaler(scope, actor, command, now).await;
        }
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

    /// Run a scaler's command (week 7, design decision 19): the admin token
    /// or a scaler of the pool, a pool that loads, then the slot's worker
    /// brought in line, disabled, or the scale step recorded.
    async fn handle_scaler(
        &self,
        scope: Scope,
        actor: Actor,
        command: Command,
        now: OffsetDateTime,
    ) -> Result<Outcome, HandleError> {
        let name = command
            .pool_name()
            .expect("a scaler's command names a pool");
        let scaler = match &actor {
            Actor::Scaler { name } => self.store().worker(&WorkerId(name.clone())).await?,
            _ => None,
        };
        if let Err(denial) = authorize_scaler(&actor, scope, scaler.as_ref(), name) {
            return self
                .refuse_pool(&actor, &command, Refusal::Policy(denial), now)
                .await;
        }
        let Some(record) = self.store().pool(name).await? else {
            let refusal = Refusal::Policy(Denial::unknown_pool(name));
            return self.refuse_pool(&actor, &command, refusal, now).await;
        };
        let pool = match Pool::from_value(&record.pool) {
            Ok(pool) => pool,
            Err(err) => {
                let refusal = Refusal::Policy(Denial::invalid_pool(format!(
                    "the pool on record no longer loads: {err}"
                )));
                return self.refuse_pool(&actor, &command, refusal, now).await;
            }
        };
        let invalid = |reason: String| Refusal::Policy(Denial::invalid_slot(reason));
        match &command {
            Command::RecordScale {
                from,
                to,
                queued,
                wanted,
                ..
            } => {
                let max = pool.scale().max;
                let refusal = if from == to {
                    Some(invalid(format!(
                        "a scale step changes the size, and {from} is {to}"
                    )))
                } else if *to > max {
                    Some(invalid(format!("to: {to} is above the pool's max {max}")))
                } else if *wanted > max {
                    Some(invalid(format!(
                        "wanted: {wanted} is above the pool's max {max}"
                    )))
                } else {
                    None
                };
                if let Some(refusal) = refusal {
                    return self.refuse_pool(&actor, &command, refusal, now).await;
                }
                let event = NewEvent {
                    id: Ulid::generate(),
                    at: now,
                    actor,
                    kind: EventKind::PoolScaled {
                        from: *from,
                        to: *to,
                        queued: *queued,
                        wanted: *wanted,
                    },
                };
                let appended = self
                    .store()
                    .append_pool(name, Some(&record), vec![event])
                    .await?;
                tracing::info!(pool = name, from, to, "pool scaled");
                Ok(Outcome::PoolAccepted {
                    events: appended.events,
                    pool: appended.pool.expect("a scaled pool exists"),
                })
            }
            Command::ReportCapacity { running, fits, .. } => {
                if *running > MAX_POOL_SIZE {
                    let refusal = invalid(format!(
                        "running: a pool runs at most {MAX_POOL_SIZE} instances, not {running}"
                    ));
                    return self.refuse_pool(&actor, &command, refusal, now).await;
                }
                // Held until the change is recorded: two overlapping reports
                // must not both read the same last limit, then both append.
                let _reporting = self.capacity_report_lock().await;
                self.capacities().report(
                    name,
                    ProviderRoom {
                        running: *running,
                        fits: *fits,
                        reported_at: now,
                    },
                );
                self.record_cap(actor, &command, name, &record, now).await
            }
            Command::StartSlot { slot, .. } => {
                let max = pool.scale().max;
                if *slot == 0 || *slot > max {
                    let refusal = invalid(format!("slot: {name} has slots 1 to {max}, not {slot}"));
                    return self.refuse_pool(&actor, &command, refusal, now).await;
                }
                self.start_slot(actor, command.clone(), &pool, record.revision, *slot, now)
                    .await
            }
            Command::StopSlot { slot, reason, .. } => {
                if *slot == 0 || *slot > MAX_POOL_SIZE {
                    let refusal = invalid(format!(
                        "slot: a pool has slots 1 to {MAX_POOL_SIZE}, not {slot}"
                    ));
                    return self.refuse_pool(&actor, &command, refusal, now).await;
                }
                if reason.trim().is_empty() {
                    let refusal = invalid("reason: say why the slot stops".to_owned());
                    return self.refuse_pool(&actor, &command, refusal, now).await;
                }
                self.stop_slot(actor, command.clone(), &pool, *slot, reason.trim(), now)
                    .await
            }
            _ => unreachable!("a scaler's command"),
        }
    }

    /// The slot's worker as it is, or a refusal if a worker of that id is
    /// not the pool's: another kind, another owner, or not registered by a
    /// slot start. The scaler never takes over a worker someone registered
    /// by hand, even an agent of the pool's owner: only a slot start
    /// registers a worker with [`SLOT_VERSION`], and the worker's first
    /// event keeps that after its instance reports its own version.
    async fn slot_worker(
        &self,
        pool: &Pool,
        slot: u32,
    ) -> Result<Result<Option<Worker>, String>, HandleError> {
        let id = pool.slot_id(slot);
        let Some(worker) = self.store().worker(&id).await? else {
            return Ok(Ok(None));
        };
        let template = pool.worker();
        if worker.kind != WorkerKind::Agent || worker.owner != template.owner {
            return Ok(Err(format!(
                "worker {id} is a {} owned by {}, not one of pool {}'s agents owned by {}",
                worker.kind.as_str(),
                worker.owner,
                pool.name(),
                template.owner
            )));
        }
        let events = self.store().worker_events(&id).await?;
        let from_slot = matches!(
            events.first().map(|e| &e.kind),
            Some(EventKind::WorkerRegistered { worker }) if worker.version == SLOT_VERSION
        );
        if !from_slot {
            return Ok(Err(format!(
                "worker {id} was registered by hand, not by a start of pool {}'s slot {slot}",
                pool.name()
            )));
        }
        Ok(Ok(Some(worker)))
    }

    /// Run a registry command on a slot's worker as the scaler. Its own
    /// rights were checked by [`authorize_scaler`]; the registry command
    /// runs with the admin scope, as a join's rotation does, and is
    /// recorded as the scaler's.
    async fn slot_command(
        &self,
        actor: &Actor,
        command: Command,
    ) -> Result<Result<(Worker, Vec<Event>), Outcome>, HandleError> {
        let principal = Principal {
            actor: actor.clone(),
            scope: Scope::Admin,
        };
        // Boxed: this runs inside the handler it calls.
        match Box::pin(self.handle_as(principal, command)).await? {
            Outcome::WorkerAccepted { worker, events, .. } => Ok(Ok((worker, events))),
            refused @ Outcome::Refused { .. } => Ok(Err(refused)),
            other => unreachable!("a registry command answers {other:?}"),
        }
    }

    /// Bring slot `slot`'s worker in line with the pool: registered as the
    /// pool's worker if it is new, with the pool's capabilities and labels,
    /// and enabled. Then issue the join code its instance trades for a
    /// token: the scaler passes the code on and never holds the token.
    async fn start_slot(
        &self,
        actor: Actor,
        command: Command,
        pool: &Pool,
        revision: u64,
        slot: u32,
        now: OffsetDateTime,
    ) -> Result<Outcome, HandleError> {
        // Held until the worker runs: two starts must not both count the
        // same room under the ceiling or the budget, then both register.
        let _starting = self.slot_start_lock().await;
        let existing = match self.slot_worker(pool, slot).await? {
            Ok(existing) => existing,
            Err(reason) => {
                let refusal = Refusal::Policy(Denial::invalid_slot(reason));
                return self.refuse_pool(&actor, &command, refusal, now).await;
            }
        };
        // Week 7, day 6: a slot that does not run yet starts only within
        // the pool's daily budget and the board's ceiling. A slot already
        // running may be started again: that adds no instance.
        let running = existing
            .as_ref()
            .is_some_and(|w| w.status == WorkerStatus::Active);
        if !running && let Some(reason) = self.start_forbidden(pool, now).await? {
            let refusal = Refusal::Policy(Denial::pool_capped(reason));
            return self.refuse_pool(&actor, &command, refusal, now).await;
        }
        let template = pool.worker();
        let mut events = Vec::new();
        let mut commands = Vec::new();
        let id = pool.slot_id(slot);
        match &existing {
            None => commands.push(Command::RegisterWorker(NewWorker {
                id: id.clone(),
                kind: WorkerKind::Agent,
                owner: template.owner.clone(),
                capabilities: template.capabilities.clone(),
                version: SLOT_VERSION.to_owned(),
                labels: template.labels.clone(),
            })),
            Some(worker) => {
                if worker.capabilities != template.capabilities {
                    commands.push(Command::ChangeCapabilities {
                        worker: id.clone(),
                        capabilities: template.capabilities.clone(),
                    });
                }
                if worker.labels != template.labels {
                    commands.push(Command::ChangeLabels {
                        worker: id.clone(),
                        labels: template.labels.clone(),
                        reason: format!(
                            "pool {} at revision {revision} gives its slots these labels",
                            pool.name()
                        ),
                    });
                }
                if worker.status == WorkerStatus::Disabled {
                    commands.push(Command::EnableWorker { worker: id.clone() });
                }
            }
        }
        let mut worker = existing;
        for command in commands {
            match self.slot_command(&actor, command).await? {
                Ok((after, written)) => {
                    worker = Some(after);
                    events.extend(written);
                }
                Err(refused) => return Ok(refused),
            }
        }
        let worker = worker.expect("registered above if it was new");
        let (code, expires_at) = self.open_join_code(&worker.id).await?;
        tracing::info!(pool = pool.name(), slot, "slot started");
        Ok(Outcome::SlotAccepted {
            events,
            worker: Some(worker),
            join: Some(SlotJoin {
                code,
                expires_at,
                ca_fingerprint: self.ca_fingerprint(),
            }),
        })
    }

    /// Disable slot `slot`'s worker: its token is revoked and its claims go
    /// back to the queue. A slot never registered, or already disabled, is
    /// left as it is, so a stop can be sent again.
    async fn stop_slot(
        &self,
        actor: Actor,
        command: Command,
        pool: &Pool,
        slot: u32,
        reason: &str,
        now: OffsetDateTime,
    ) -> Result<Outcome, HandleError> {
        let worker = match self.slot_worker(pool, slot).await? {
            Ok(worker) => worker,
            Err(reason) => {
                let refusal = Refusal::Policy(Denial::invalid_slot(reason));
                return self.refuse_pool(&actor, &command, refusal, now).await;
            }
        };
        let Some(worker) = worker.filter(|w| w.status == WorkerStatus::Active) else {
            let worker = self.store().worker(&pool.slot_id(slot)).await?;
            return Ok(Outcome::SlotAccepted {
                events: Vec::new(),
                worker,
                join: None,
            });
        };
        let disable = Command::DisableWorker {
            worker: worker.id.clone(),
            reason: Some(reason.to_owned()),
        };
        match self.slot_command(&actor, disable).await? {
            Ok((worker, events)) => {
                tracing::info!(pool = pool.name(), slot, "slot stopped");
                Ok(Outcome::SlotAccepted {
                    events,
                    worker: Some(worker),
                    join: None,
                })
            }
            Err(refused) => Ok(refused),
        }
    }

    /// Every slot of a pool, for the scaler: each up to the pool's `max`,
    /// and any past it that is still registered, with the tasks its worker
    /// holds and since when it has held none.
    pub async fn slots(&self, pool: &Pool) -> Result<Vec<SlotView>, StoreError> {
        let workers: BTreeMap<WorkerId, Worker> = self
            .store()
            .workers()
            .await?
            .into_iter()
            .map(|w| (w.id.clone(), w))
            .collect();
        let tasks = self.store().tasks().await?;
        let mut out = Vec::new();
        for slot in 1..=MAX_POOL_SIZE {
            let id = pool.slot_id(slot);
            let worker = workers.get(&id);
            if slot > pool.scale().max && worker.is_none() {
                continue;
            }
            let held: Vec<TaskId> = tasks
                .iter()
                .filter(|t| t.holder.as_ref() == Some(&id))
                .filter(|t| matches!(t.state, TaskState::Claimed | TaskState::InProgress))
                .map(|t| t.id)
                .collect();
            let idle_since = match worker {
                Some(_) if held.is_empty() => self.idle_since(&id).await?,
                _ => None,
            };
            out.push(SlotView {
                slot,
                worker: id,
                status: worker.map(|w| w.status),
                held,
                idle_since,
            });
        }
        Ok(out)
    }

    /// When a worker last did anything the log records: its latest worker
    /// event (registered, enabled, joined) or the end of its latest claim,
    /// whichever came last.
    async fn idle_since(&self, id: &WorkerId) -> Result<Option<OffsetDateTime>, StoreError> {
        let last_event = self.store().worker_events(id).await?.last().map(|e| e.at);
        let task_events = self.store().worker_task_events(id).await?;
        let history = magent_core::worker_history(id, &task_events);
        let last_claim = history.past.iter().filter_map(|c| c.ended_at).max();
        Ok(last_event.max(last_claim))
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
        let now = self.now();
        let limits = self.limit_inputs(&pools, now).await?;
        Ok(demand(
            &tasks,
            &self.policies(),
            &workers,
            &pools,
            &queued_since,
            now,
            &limits,
        ))
    }

    /// [`App::demand`], shared between callers while the board stands
    /// still: computed again once the log moves on (any event, a refusal
    /// included, or a new policy set) or [`DEMAND_CACHE_TTL`] has passed,
    /// for what changes with time alone (provider reports, budgets). One
    /// caller computes at a time; the others wait for its answer.
    pub async fn cached_demand(&self) -> Result<Arc<Demand>, StoreError> {
        let mut cache = self.demand_cache().lock().await;
        let seq = self.store().last_seq().await?;
        let policies = self.policies();
        let now = self.now();
        if let Some(cached) = cache.as_ref()
            && cached.seq == seq
            && Arc::ptr_eq(&cached.policies, &policies)
            && now >= cached.at
            && now - cached.at < DEMAND_CACHE_TTL
        {
            return Ok(cached.demand.clone());
        }
        let demand = Arc::new(self.demand().await?);
        *cache = Some(CachedDemand {
            seq,
            policies,
            at: now,
            demand: demand.clone(),
        });
        Ok(demand)
    }

    /// What the limits of every pool need besides the queue: each
    /// provider's last report, each budget's hours used today, and the
    /// board's ceiling.
    async fn limit_inputs(
        &self,
        pools: &PoolSet,
        now: OffsetDateTime,
    ) -> Result<LimitInputs, StoreError> {
        let mut used_hours = BTreeMap::new();
        for pool in pools.iter() {
            if pool.scale().max_worker_hours_per_day.is_some() {
                used_hours.insert(pool.name().to_owned(), self.hours_today(pool, now).await?);
            }
        }
        Ok(LimitInputs {
            provider: self.capacities().fresh(now),
            used_hours,
            max_scaled: self.max_scaled(),
        })
    }

    /// The instance-hours a pool's slots have run since midnight UTC: the
    /// time each slot's worker was enabled, as its events record it.
    ///
    /// One query for all the pool's slots, whatever its `max`: a slot past
    /// it may still have run today, before a person lowered it.
    async fn hours_today(&self, pool: &Pool, now: OffsetDateTime) -> Result<f64, StoreError> {
        let since = now.replace_time(time::Time::MIDNIGHT);
        let ids: Vec<WorkerId> = (1..=MAX_POOL_SIZE).map(|slot| pool.slot_id(slot)).collect();
        let mut by_slot: BTreeMap<WorkerId, Vec<Event>> = BTreeMap::new();
        for event in self.store().workers_events(&ids).await? {
            if let Some(id) = event.worker_id.clone() {
                by_slot.entry(id).or_default().push(event);
            }
        }
        let seconds: f64 = by_slot
            .values()
            .map(|events| active_seconds(events, since, now))
            .sum();
        Ok(seconds / 3600.0)
    }

    /// Why a slot of `pool` that does not run yet may not start now, if a
    /// limit the board enforces forbids it: the pool's budget for today is
    /// spent, or the board runs as many scaled workers as `--max-scaled`
    /// allows. `None` if it may start.
    async fn start_forbidden(
        &self,
        pool: &Pool,
        now: OffsetDateTime,
    ) -> Result<Option<String>, StoreError> {
        if let Some(budget) = pool.scale().max_worker_hours_per_day {
            let used = self.hours_today(pool, now).await?;
            if used >= budget {
                return Ok(Some(format!(
                    "pool {} has used {used:.2} of its {budget} worker-hours today",
                    pool.name()
                )));
            }
        }
        if let Some(max) = self.max_scaled() {
            let workers = self.store().workers().await?;
            let pools = self.pool_set().await?;
            let total: u32 = scaled_running(&workers, &pools).values().sum();
            if total >= max {
                return Ok(Some(format!(
                    "the board runs {total} scaled worker(s), as many as --max-scaled {max} allows"
                )));
            }
        }
        Ok(None)
    }

    /// Record a change of the limit that binds `name`, once: `pool_capped`
    /// when a limit starts holding it below what its queue asks for, or
    /// another takes over, and `pool_uncapped` when none does any more.
    /// Answers the pool's share of demand as it is now.
    async fn record_cap(
        &self,
        actor: Actor,
        command: &Command,
        name: &str,
        record: &PoolRecord,
        now: OffsetDateTime,
    ) -> Result<Outcome, HandleError> {
        let demand = self.demand().await?;
        let Some(entry) = demand.pools.into_iter().find(|p| p.pool == name) else {
            // A pool that no longer loads has no demand to cap.
            let refusal = Refusal::Policy(Denial::invalid_pool(format!(
                "pool {name} on record no longer loads"
            )));
            return self.refuse_pool(&actor, command, refusal, now).await;
        };
        let recorded = self.store().pool_cap(name).await?;
        let kind = match (&entry.capped_by, recorded) {
            (Some(now_binding), before) if before.as_deref() != Some(now_binding.as_str()) => {
                Some(EventKind::PoolCapped {
                    limit: now_binding.clone(),
                    asked: entry.asked,
                    size: entry.size,
                })
            }
            (None, Some(before)) => Some(EventKind::PoolUncapped { limit: before }),
            _ => None,
        };
        let mut events = Vec::new();
        if let Some(kind) = kind {
            let event = NewEvent {
                id: Ulid::generate(),
                at: now,
                actor,
                kind,
            };
            let appended = self
                .store()
                .append_pool(name, Some(record), vec![event])
                .await?;
            tracing::info!(pool = name, capped_by = ?entry.capped_by, "pool limit changed");
            events = appended.events;
        }
        Ok(Outcome::CapacityAccepted {
            events,
            demand: entry,
        })
    }
}

/// How long [`App::cached_demand`] answers from its cache while the log
/// does not move.
pub const DEMAND_CACHE_TTL: time::Duration = time::Duration::seconds(5);

/// A demand computed by [`App::cached_demand`], and the board it was
/// computed for.
#[derive(Debug)]
pub(crate) struct CachedDemand {
    seq: i64,
    policies: Arc<PolicySet>,
    at: OffsetDateTime,
    demand: Arc<Demand>,
}

/// The version a slot's worker is registered with, until its instance
/// reports its own on its first claim.
pub const SLOT_VERSION: &str = "unreported";

/// The one-time code a started slot's instance joins with: shown once, to
/// the scaler, which hands it to the provider. The board keeps its hash.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct SlotJoin {
    pub code: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    /// The TLS proxy's certificate authority, for the join to pin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ca_fingerprint: Option<String>,
}

impl std::fmt::Debug for SlotJoin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlotJoin")
            .field("code", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// One slot of a pool, as `GET /pools/{name}/slots` shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SlotView {
    pub slot: u32,
    pub worker: WorkerId,
    /// The slot's worker's status; absent while it was never registered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<WorkerStatus>,
    /// The tasks its worker holds now.
    pub held: Vec<TaskId>,
    /// Since when it has held none: its latest worker event or the end of
    /// its latest claim. Absent while it holds a task, or was never
    /// registered.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub idle_since: Option<OffsetDateTime>,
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
    /// Queued tasks held for a person's copilot request (week 7, day 7):
    /// `workers` and `pools` are then the agents whose labels meet them,
    /// whatever their capabilities, since a worker that accepts copilot
    /// requests takes any it matches. Absent when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub copilot: bool,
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
    /// held between `min` and `max`.
    pub wanted: u32,
    /// The pool's slots whose workers are enabled now: the instances the
    /// board counts as running.
    pub running: u32,
    /// What the queue asks for before any limit: `queued /
    /// tasks_per_worker`, rounded up, and at least `min` (week 7, day 6).
    pub asked: u32,
    /// The size every limit allows: the smallest of `asked` and each of
    /// `limits`. The scaler brings the pool to this size.
    pub size: u32,
    /// Each limit that applies to the pool now, as a number of instances:
    /// `max`, `max_concurrent` (what the claims its task types may still
    /// take leaves room for), `provider` (what its provider runs and has
    /// room for), `budget` (0 once the day's worker-hours are spent) and
    /// `board` (what `--max-scaled` leaves this pool).
    pub limits: BTreeMap<String, u32>,
    /// The limit that holds the pool below `asked`, if one does: the
    /// lowest, and the first in the order above on a tie.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capped_by: Option<String>,
    /// What its provider last reported, while the report is fresh.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity: Option<ProviderRoom>,
    /// The pool's daily budget and what its slots used of it today.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<BudgetUse>,
}

/// What a pool's provider has room for, as its scaler last reported it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ProviderRoom {
    /// The pool's instances the provider runs.
    pub running: u32,
    /// How many more fit.
    pub fits: u32,
    #[serde(with = "time::serde::rfc3339")]
    pub reported_at: OffsetDateTime,
}

/// A pool's daily budget, and what its slots used of it since midnight
/// UTC.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct BudgetUse {
    pub hours_per_day: f64,
    pub used_hours: f64,
}

/// How long a provider's report counts: a few of the scaler's ticks. An
/// older one is a scaler that went away, and its limit no longer applies.
pub const CAPACITY_FRESH: time::Duration = time::Duration::minutes(2);

/// What each pool's provider last reported, in memory only: a fact about
/// a machine, not board state (week 7, day 6).
#[derive(Debug, Default)]
pub struct Capacities {
    reports: std::sync::Mutex<BTreeMap<String, ProviderRoom>>,
}

impl Capacities {
    pub fn report(&self, pool: &str, room: ProviderRoom) {
        self.reports
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(pool.to_owned(), room);
    }

    /// The reports younger than [`CAPACITY_FRESH`].
    pub fn fresh(&self, now: OffsetDateTime) -> BTreeMap<String, ProviderRoom> {
        self.reports
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(_, room)| now - room.reported_at < CAPACITY_FRESH)
            .map(|(pool, room)| (pool.clone(), *room))
            .collect()
    }
}

/// What the pools' limits need besides the queue and the workers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LimitInputs {
    /// Each pool's provider report, while fresh.
    pub provider: BTreeMap<String, ProviderRoom>,
    /// The worker-hours each pool with a budget used today.
    pub used_hours: BTreeMap<String, f64>,
    /// `board serve --max-scaled`.
    pub max_scaled: Option<u32>,
}

/// The limits in the order a tie is named in.
const LIMIT_ORDER: [&str; 5] = ["max", "max_concurrent", "provider", "budget", "board"];

/// How many slots of each pool have an enabled worker, by pool name.
pub fn scaled_running(workers: &[Worker], pools: &PoolSet) -> BTreeMap<String, u32> {
    let active: std::collections::BTreeSet<&WorkerId> = workers
        .iter()
        .filter(|w| w.status == WorkerStatus::Active && w.kind == WorkerKind::Agent)
        .map(|w| &w.id)
        .collect();
    pools
        .iter()
        .map(|pool| {
            let n = (1..=MAX_POOL_SIZE)
                .filter(|slot| active.contains(&pool.slot_id(*slot)))
                .count();
            (pool.name().to_owned(), u32::try_from(n).unwrap_or(u32::MAX))
        })
        .collect()
}

/// The seconds a worker was enabled between `since` and `now`, from its
/// events: registered or enabled starts a stretch, disabled ends it.
pub fn active_seconds(events: &[Event], since: OffsetDateTime, now: OffsetDateTime) -> f64 {
    let mut total = time::Duration::ZERO;
    let mut from: Option<OffsetDateTime> = None;
    for event in events {
        match &event.kind {
            EventKind::WorkerRegistered { .. } | EventKind::WorkerEnabled => {
                from.get_or_insert(event.at);
            }
            EventKind::WorkerDisabled { .. } => {
                if let Some(start) = from.take() {
                    total += overlap(start, event.at, since, now);
                }
            }
            _ => {}
        }
    }
    if let Some(start) = from {
        total += overlap(start, now, since, now);
    }
    total.as_seconds_f64()
}

fn overlap(
    start: OffsetDateTime,
    end: OffsetDateTime,
    since: OffsetDateTime,
    now: OffsetDateTime,
) -> time::Duration {
    let start = start.max(since);
    let end = end.min(now);
    if end > start {
        end - start
    } else {
        time::Duration::ZERO
    }
}

/// Whether `worker` could claim `task` now: active, its labels meet the
/// task's requirements, and the type's policy lets it claim. The checks
/// `unmatched` and the inbox make.
pub(crate) fn could_claim(task: &Task, policies: &PolicySet, worker: &Worker) -> bool {
    let Some(policy) = policies.get(&task.task_type) else {
        return false;
    };
    // Week 7, day 7: a task held for a copilot request goes to any agent
    // whose labels meet it, as a claim in copilot mode would.
    let target = if task.copilot.as_ref().is_some_and(|c| c.is_waiting()) {
        ClaimTarget::Copilot { id: task.id }
    } else {
        ClaimTarget::Task { id: task.id }
    };
    let claim = Command::Claim { target };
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
    inputs: &LimitInputs,
) -> Demand {
    // Claims each type holds now, for its `claim.max_concurrent`.
    let mut held: BTreeMap<&str, u64> = BTreeMap::new();
    for task in tasks {
        if matches!(task.state, TaskState::Claimed | TaskState::InProgress) {
            *held.entry(task.task_type.as_str()).or_default() += 1;
        }
    }
    // What each capped type may still claim, shared by its groups in the
    // order they are served.
    let mut room: BTreeMap<String, u64> = BTreeMap::new();
    for policy in policies.iter() {
        if let Some(max) = policy.claim().max_concurrent {
            let task_type = policy.task_type();
            let taken = held.get(task_type).copied().unwrap_or(0);
            room.insert(task_type.to_owned(), u64::from(max).saturating_sub(taken));
        }
    }
    // Grouped by type and requirements, in the order they print.
    // Copilot requests (week 7, day 7) are their own groups: any agent
    // whose labels meet them may take them, whatever its capabilities.
    let mut groups: BTreeMap<(String, String, bool), (DemandGroup, &Task)> = BTreeMap::new();
    for task in tasks {
        let queued = task.state == TaskState::Queued;
        let claimed = matches!(task.state, TaskState::Claimed | TaskState::InProgress);
        if !queued && !claimed {
            continue;
        }
        let copilot = queued && task.copilot.is_some();
        let key = (task.task_type.clone(), task.requires.to_string(), copilot);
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
                    copilot,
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
            .then_with(|| a.copilot.cmp(&b.copilot))
    });

    // Each pool's queued work, and the part of it the types' limits let be
    // claimed, the longest-waiting groups first.
    let mut by_pool: BTreeMap<&str, (u64, u64, bool)> = BTreeMap::new();
    for group in &out {
        let Some(first) = group.pools.first() else {
            continue;
        };
        let claimable = match room.get_mut(&group.task_type) {
            Some(left) => {
                let take = group.queued.min(*left);
                *left -= take;
                take
            }
            None => group.queued,
        };
        let entry = by_pool.entry(first.as_str()).or_default();
        entry.0 += group.queued;
        entry.1 += claimable;
        entry.2 |= room.contains_key(&group.task_type);
    }

    let running = scaled_running(workers, pools);
    let total_running: u32 = running.values().sum();
    let pools = pools
        .iter()
        .map(|pool| {
            let scale = pool.scale();
            let name = pool.name();
            let (queued, claimable, type_capped) = by_pool.get(name).copied().unwrap_or_default();
            let per = u64::from(scale.tasks_per_worker.max(1));
            let instances = |tasks: u64| {
                u32::try_from(tasks.div_ceil(per))
                    .unwrap_or(u32::MAX)
                    .max(scale.min)
            };
            let asked = instances(queued);
            let pool_running = running.get(name).copied().unwrap_or(0);
            let mut limits: Vec<(&str, u32)> = vec![("max", scale.max)];
            if type_capped {
                limits.push(("max_concurrent", instances(claimable)));
            }
            let capacity = inputs.provider.get(name).copied();
            if let Some(room) = capacity {
                limits.push(("provider", room.running.saturating_add(room.fits)));
            }
            let budget = scale
                .max_worker_hours_per_day
                .map(|hours_per_day| BudgetUse {
                    hours_per_day,
                    used_hours: inputs.used_hours.get(name).copied().unwrap_or(0.0),
                });
            if let Some(budget) = budget
                && budget.used_hours >= budget.hours_per_day
            {
                limits.push(("budget", 0));
            }
            if let Some(max) = inputs.max_scaled {
                let free = max.saturating_sub(total_running);
                limits.push(("board", pool_running.saturating_add(free)));
            }
            let lowest = limits.iter().map(|(_, n)| *n).min().unwrap_or(u32::MAX);
            let size = asked.min(lowest);
            let capped_by = (size < asked).then(|| {
                LIMIT_ORDER
                    .iter()
                    .find(|name| limits.iter().any(|(l, n)| l == *name && *n == size))
                    .map(|name| (*name).to_owned())
                    .expect("the lowest limit is one of them")
            });
            PoolDemand {
                pool: name.to_owned(),
                provider: pool.provider().to_owned(),
                min: scale.min,
                max: scale.max,
                tasks_per_worker: scale.tasks_per_worker,
                queued,
                wanted: asked.min(scale.max),
                running: pool_running,
                asked,
                size,
                limits: limits
                    .into_iter()
                    .map(|(name, n)| (name.to_owned(), n))
                    .collect(),
                capped_by,
                capacity,
                budget,
            }
        })
        .collect();
    Demand { groups: out, pools }
}
