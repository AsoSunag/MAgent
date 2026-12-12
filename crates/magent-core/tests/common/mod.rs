//! Test helpers: fixed ids and times, and an in-memory `Board` that runs
//! commands through `decide` and `apply` the way the command handler will.

#![allow(dead_code)]

use magent_core::{
    Actor, Command, Ctx, EVENT_SCHEMA_VERSION, Event, EventKind, LeaseId, LiveLease, NewTask,
    Rejection, Source, Task, TaskId, TaskState, TypePolicy, WorkerId, apply, decide,
};
use serde_json::json;
use time::{Duration, OffsetDateTime, macros::datetime};
use ulid::Ulid;

pub const T0: OffsetDateTime = datetime!(2026-12-08 09:00 UTC);
pub const LEASE_SECONDS: i64 = 300;
pub const POLICY: TypePolicy = TypePolicy {
    requires: magent_core::Selector::EMPTY,
    max_concurrent: None,
    lease_seconds: LEASE_SECONDS,
    autonomy: magent_core::Autonomy::L2,
};

pub fn ulid(n: u128) -> Ulid {
    Ulid::from_parts(1_796_720_400_000, n)
}

pub fn task_id(n: u128) -> TaskId {
    TaskId(ulid(n))
}

pub fn lease_id(n: u128) -> LeaseId {
    LeaseId(ulid(1_000 + n))
}

pub fn human() -> Actor {
    Actor::human("gautier")
}

pub fn agent(worker: &str) -> Actor {
    Actor::Agent {
        worker: WorkerId::from(worker),
        version: "0.1.0".into(),
    }
}

pub const WORKER: &str = "release-notes-agent";

pub fn new_task() -> NewTask {
    NewTask {
        requires: Default::default(),
        task_type: "release-notes.draft".into(),
        title: "Draft release notes for v1.3".into(),
        inputs: json!({ "range": "v1.2..v1.3" }),
        deps: vec![],
        parent: None,
        priority: 0,
        source: Source::system("cli"),
        idempotency_key: None,
    }
}

/// One task's slice of the event log, folded as it grows.
pub struct Board {
    pub id: TaskId,
    pub task: Option<Task>,
    pub lease: Option<LiveLease>,
    pub events: Vec<Event>,
    pub now: OffsetDateTime,
    next_lease: u128,
}

impl Default for Board {
    fn default() -> Self {
        Self::new()
    }
}

impl Board {
    pub fn new() -> Self {
        Self {
            id: task_id(1),
            task: None,
            lease: None,
            events: vec![],
            now: T0,
            next_lease: 1,
        }
    }

    pub fn task(&self) -> &Task {
        self.task.as_ref().expect("task exists")
    }

    pub fn state(&self) -> TaskState {
        self.task().state
    }

    pub fn version(&self) -> u64 {
        self.task().version
    }

    /// The live lease id, or an unknown one when there is none.
    pub fn lease_id(&self) -> LeaseId {
        self.lease.as_ref().map_or(lease_id(999), |l| l.lease)
    }

    /// A context for `actor` at the board's current time, as the handler
    /// would build it.
    pub fn ctx(&self, actor: Actor) -> Ctx {
        let mut ctx = Ctx::new(actor, self.now, lease_id(self.next_lease), POLICY);
        ctx.lease = self.lease.clone();
        ctx
    }

    /// Run a command with the default context for `actor`.
    pub fn run(&mut self, cmd: Command, actor: Actor) -> Result<Vec<EventKind>, Rejection> {
        let ctx = self.ctx(actor);
        self.run_with(cmd, ctx)
    }

    /// Decide, then append and apply what was decided. A refusal appends
    /// one `command_rejected` event, as the handler does.
    pub fn run_with(&mut self, cmd: Command, ctx: Ctx) -> Result<Vec<EventKind>, Rejection> {
        let decided = decide(&cmd, self.task.as_ref(), &ctx);
        let kinds = match &decided {
            Ok(kinds) => kinds.clone(),
            Err(rejection) => vec![rejection.to_event(&cmd)],
        };
        if decided.is_ok() && matches!(cmd, Command::Heartbeat { .. }) {
            // A heartbeat always moves the lease, event or not.
            if let Some(lease) = &mut self.lease {
                lease.last_heartbeat = Some(ctx.now);
                lease.expires_at = ctx.now + Duration::seconds(ctx.policy.lease_seconds);
            }
        }
        for kind in kinds {
            self.append(kind, ctx.actor.clone(), ctx.now);
        }
        decided
    }

    fn append(&mut self, kind: EventKind, actor: Actor, at: OffsetDateTime) {
        let exists = self.task.is_some();
        let version = match (&kind, &self.task) {
            (EventKind::CommandRejected { .. }, _) => None,
            (_, Some(task)) => Some(task.version + 1),
            (_, None) => Some(1),
        };
        let task_id = if exists || kind.bumps_version() {
            Some(self.id)
        } else {
            None
        };
        match &kind {
            EventKind::TaskClaimed {
                worker,
                lease,
                expires_at,
                ..
            } => {
                self.lease = Some(LiveLease {
                    lease: *lease,
                    worker: worker.clone(),
                    expires_at: *expires_at,
                    last_heartbeat: None,
                });
                self.next_lease += 1;
            }
            EventKind::LeaseReleased { .. }
            | EventKind::LeaseExpired { .. }
            | EventKind::ResultSubmitted { .. }
            | EventKind::TaskCancelled { .. } => self.lease = None,
            _ => {}
        }
        let event = Event {
            seq: self.events.len() as i64 + 1,
            id: ulid(10_000 + self.events.len() as u128),
            task_id,
            worker_id: None,
            policy: None,
            pool: None,
            version,
            at,
            actor,
            schema: EVENT_SCHEMA_VERSION,
            kind,
        };
        // The real `apply` runs on every event, refusals included.
        self.task = apply(self.task.take(), &event).expect("decided events apply");
        self.events.push(event);
    }
}

/// A board whose task has been driven into `state` by real commands.
pub fn board_in(state: TaskState) -> Board {
    let mut b = Board::new();
    // A task with an unchecked dep starts blocked: `deps_met` is false.
    let mut new = new_task();
    if state == TaskState::Blocked {
        new.deps = vec![task_id(7)];
    }
    b.run(Command::Create(new), human()).unwrap();
    let id = b.id;
    let claim = |b: &mut Board| {
        b.run(
            Command::Claim {
                target: magent_core::ClaimTarget::Task { id },
            },
            agent(WORKER),
        )
        .unwrap();
    };
    match state {
        TaskState::Blocked | TaskState::Queued => {}
        TaskState::Claimed => claim(&mut b),
        TaskState::InProgress => {
            claim(&mut b);
            b.run(
                Command::Heartbeat {
                    lease: b.lease_id(),
                },
                agent(WORKER),
            )
            .unwrap();
        }
        TaskState::AwaitingApproval | TaskState::Done => {
            claim(&mut b);
            let mut ctx = b.ctx(agent(WORKER));
            ctx.policy.autonomy = if state == TaskState::Done {
                magent_core::Autonomy::L4
            } else {
                magent_core::Autonomy::L2
            };
            let lease = b.lease_id();
            b.run_with(
                Command::Submit {
                    lease,
                    result: json!({ "markdown": "# v1.3" }),
                    transcripts: Vec::new(),
                },
                ctx,
            )
            .unwrap();
        }
        TaskState::Cancelled => {
            b.run(
                Command::Cancel {
                    id,
                    reason: None,
                    expected_version: None,
                },
                human(),
            )
            .unwrap();
        }
    }
    assert_eq!(b.state(), state, "fixture reached {state}");
    b
}
