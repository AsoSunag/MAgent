//! Test helpers: a store on a temp file, and a `Harness` that runs commands
//! the way the Day 3 command handler will: load the task, build the context,
//! `decide`, then append what was decided (or one `command_rejected`).

#![allow(dead_code)]

use magent_core::{
    Actor, Autonomy, ClaimTarget, Command, Ctx, EventKind, LeaseId, NewTask, NewWorker, Rejection,
    Source, Task, TaskId, TaskState, TokenId, TypePolicy, Worker, WorkerId, WorkerKind, decide,
};
use magent_store::{Appended, AppendedWorker, NewEvent, Store, StoreError};
use serde_json::json;
use tempfile::TempDir;
use time::{Duration, OffsetDateTime, macros::datetime};
use ulid::Ulid;

pub const T0: OffsetDateTime = datetime!(2026-12-08 09:00 UTC);
pub const TASK_TYPE: &str = "release-notes.draft";
pub const POLICY: TypePolicy = TypePolicy {
    requires: magent_core::Selector::EMPTY,
    max_concurrent: None,
    lease_seconds: 300,
    autonomy: Autonomy::L2,
};

pub fn human() -> Actor {
    Actor::human("gautier")
}

pub fn agent(worker: &str) -> Actor {
    Actor::Agent {
        worker: WorkerId::from(worker),
        version: "0.1.0".into(),
    }
}

pub fn new_task(title: &str) -> NewTask {
    NewTask {
        requires: Default::default(),
        task_type: TASK_TYPE.into(),
        title: title.into(),
        inputs: json!({ "range": "v1.2..v1.3", "notes": { "b": 2, "a": [1, 2] } }),
        deps: vec![],
        parent: None,
        priority: 0,
        source: Source::system("cli"),
        idempotency_key: None,
    }
}

/// A fresh store on a file in its own temp directory. Keep the directory
/// alive as long as the store.
pub async fn temp_store() -> (Store, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("board.db")).await.unwrap();
    (store, dir)
}

/// What one command did.
#[derive(Debug)]
pub struct Ran {
    /// The task the command acted on, if it resolved to one.
    pub task: Option<TaskId>,
    pub rejected: Option<Rejection>,
    /// `None` when `decide` returned no events (a later heartbeat).
    pub appended: Option<Appended>,
}

pub struct Harness {
    pub store: Store,
    pub dir: TempDir,
    pub now: OffsetDateTime,
    pub policy: TypePolicy,
    next_id: u128,
}

impl Harness {
    pub async fn new() -> Self {
        let (store, dir) = temp_store().await;
        Harness {
            store,
            dir,
            now: T0,
            policy: POLICY,
            next_id: 1,
        }
    }

    /// A fresh, ordered id: tests never use a random source.
    pub fn mint(&mut self) -> Ulid {
        self.next_id += 1;
        Ulid::from_parts(1_796_720_400_000, self.next_id)
    }

    pub fn advance(&mut self, seconds: i64) {
        self.now += Duration::seconds(seconds);
    }

    /// Create a task and return its id; panics if the create is refused.
    pub async fn create(&mut self, new: NewTask) -> TaskId {
        let ran = self.run(Command::Create(new), human()).await.unwrap();
        assert!(ran.rejected.is_none(), "create refused: {:?}", ran.rejected);
        ran.task.unwrap()
    }

    /// Find the task a command acts on, as the handler will.
    async fn target(&mut self, cmd: &Command) -> Result<Option<TaskId>, StoreError> {
        if matches!(cmd, Command::Create(_)) {
            return Ok(Some(TaskId(self.mint())));
        }
        if let Some(id) = cmd.task_id() {
            return Ok(Some(id));
        }
        if let Command::Claim {
            target: ClaimTarget::Next { task_type },
        } = cmd
        {
            return Ok(self.store.next_queued(task_type).await?.map(|t| t.id));
        }
        match cmd.lease() {
            Some(lease) => Ok(self.store.lease(lease).await?.map(|(task, _)| task)),
            None => Ok(None),
        }
    }

    pub async fn run(&mut self, cmd: Command, actor: Actor) -> Result<Ran, StoreError> {
        let target = self.target(&cmd).await?;
        let current: Option<Task> = match (target, &cmd) {
            (_, Command::Create(_)) | (None, _) => None,
            (Some(id), _) => self.store.task(id).await?,
        };
        let mut ctx = Ctx::new(
            actor.clone(),
            self.now,
            LeaseId(self.mint()),
            self.policy.clone(),
        );
        if let Some(task) = &current {
            ctx.lease = self.store.task_lease(task.id).await?;
        }
        if let Command::Create(new) = &cmd {
            ctx.deps_met = self.deps_done(&new.deps).await?;
        }

        let decided = decide(&cmd, current.as_ref(), &ctx);
        let (kinds, task_id) = match &decided {
            Ok(kinds) => (kinds.clone(), target),
            // A refusal is filed under the task it was about, if it exists.
            Err(rejection) => (
                vec![rejection.to_event(&cmd)],
                current.as_ref().map(|t| t.id),
            ),
        };
        let appended = if kinds.is_empty() {
            None
        } else {
            let events = kinds
                .into_iter()
                .map(|kind| NewEvent {
                    id: self.mint(),
                    at: self.now,
                    actor: actor.clone(),
                    kind,
                })
                .collect();
            Some(self.store.append(task_id, current.as_ref(), events).await?)
        };
        if let (Ok(_), Command::Heartbeat { lease }) = (&decided, &cmd) {
            let expires = self.now + Duration::seconds(self.policy.lease_seconds);
            self.store.touch_lease(*lease, self.now, expires).await?;
        }
        Ok(Ran {
            task: task_id,
            rejected: decided.err(),
            appended,
        })
    }

    async fn deps_done(&self, deps: &[TaskId]) -> Result<bool, StoreError> {
        for dep in deps {
            match self.store.task(*dep).await? {
                Some(task) if task.state == TaskState::Done => {}
                _ => return Ok(false),
            }
        }
        Ok(true)
    }
}

/// Every event kind the week 1 log can hold, written through the harness:
/// three tasks, one blocked, one through a full lease life, one cancelled,
/// plus refusals with and without a task.
pub async fn busy_board() -> Harness {
    let mut h = Harness::new().await;
    let worker = agent("release-notes-agent");

    let a = h.create(new_task("Draft release notes for v1.3")).await;
    let mut keyed = new_task("Draft release notes for v1.4");
    keyed.idempotency_key = Some("gh-issue-42".into());
    keyed.priority = 5;
    let b = h.create(keyed).await;
    let mut blocked = new_task("Publish v1.3");
    blocked.deps = vec![a];
    let c = h.create(blocked).await;

    h.run(
        Command::Update {
            id: b,
            expected_version: 1,
            patch: magent_core::TaskPatch {
                title: Some("Draft notes for v1.4".into()),
                inputs: Some(json!({ "range": "v1.3..v1.4" })),
                priority: Some(7),
            },
        },
        human(),
    )
    .await
    .unwrap();
    h.run(
        Command::Comment {
            id: a,
            body: "Use the new template".into(),
        },
        human(),
    )
    .await
    .unwrap();

    // a: claim, expire, claim again, heartbeat twice, submit.
    h.run(
        Command::Claim {
            target: ClaimTarget::Task { id: a },
        },
        worker.clone(),
    )
    .await
    .unwrap();
    let lease = h.store.task_lease(a).await.unwrap().unwrap().lease;
    h.advance(301);
    h.run(Command::ExpireLease { lease }, Actor::System)
        .await
        .unwrap();
    h.run(
        Command::Claim {
            target: ClaimTarget::Next {
                task_type: TASK_TYPE.into(),
            },
        },
        worker.clone(),
    )
    .await
    .unwrap(); // b has the higher priority
    let lease_b = h.store.task_lease(b).await.unwrap().unwrap().lease;
    h.run(Command::Release { lease: lease_b }, worker.clone())
        .await
        .unwrap();
    h.run(
        Command::Claim {
            target: ClaimTarget::Task { id: a },
        },
        worker.clone(),
    )
    .await
    .unwrap();
    let lease = h.store.task_lease(a).await.unwrap().unwrap().lease;
    for _ in 0..2 {
        h.advance(60);
        h.run(Command::Heartbeat { lease }, worker.clone())
            .await
            .unwrap();
    }
    h.run(
        Command::Submit {
            lease,
            result: json!({ "markdown": "# v1.3" }),
            transcripts: Vec::new(),
        },
        worker.clone(),
    )
    .await
    .unwrap();

    h.run(
        Command::Cancel {
            id: c,
            reason: Some("superseded".into()),
            expected_version: None,
        },
        human(),
    )
    .await
    .unwrap();

    // Refusals: on a live task, on a missing task, and a bad create.
    let refused = h
        .run(
            Command::Update {
                id: b,
                expected_version: 1,
                patch: magent_core::TaskPatch {
                    title: Some("stale".into()),
                    ..Default::default()
                },
            },
            human(),
        )
        .await
        .unwrap();
    assert!(refused.rejected.is_some());
    let missing = h
        .run(
            Command::Cancel {
                id: TaskId(Ulid::from_parts(1, 1)),
                reason: None,
                expected_version: None,
            },
            human(),
        )
        .await
        .unwrap();
    assert!(missing.rejected.is_some());
    let mut empty = new_task(" ");
    empty.title = " ".into();
    let bad = h.run(Command::Create(empty), human()).await.unwrap();
    assert!(bad.rejected.is_some());

    let kinds: std::collections::BTreeSet<&str> = h
        .store
        .events()
        .await
        .unwrap()
        .iter()
        .map(|e| e.kind.name())
        .collect();
    for kind in [
        "task_created",
        "task_updated",
        "task_cancelled",
        "comment_added",
        "task_claimed",
        "task_started",
        "lease_released",
        "lease_expired",
        "result_submitted",
        "command_rejected",
    ] {
        assert!(kinds.contains(kind), "busy board has no {kind}");
    }
    h
}

pub fn new_worker(id: &str, kind: WorkerKind, capabilities: &[&str]) -> NewWorker {
    NewWorker {
        labels: Default::default(),
        id: WorkerId::from(id),
        kind,
        owner: "gautier".into(),
        capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
        version: "0.1.0".into(),
    }
}

impl Harness {
    /// Append worker events, as System, to the worker as the store has it.
    pub async fn worker_events(
        &mut self,
        id: &str,
        kinds: Vec<EventKind>,
        token_hash: Option<&str>,
    ) -> Result<AppendedWorker, StoreError> {
        let id = WorkerId::from(id);
        let current = self.store.worker(&id).await?;
        let events = kinds
            .into_iter()
            .map(|kind| NewEvent {
                id: self.mint(),
                at: self.now,
                actor: Actor::System,
                kind,
            })
            .collect();
        // A disable releases leases under ids from the same sequence.
        let store = self.store.clone();
        store
            .append_worker(&id, current.as_ref(), events, token_hash, || self.mint())
            .await
    }

    pub async fn register(&mut self, new: NewWorker) -> Worker {
        let id = new.id.clone();
        let kinds = vec![EventKind::WorkerRegistered { worker: new }];
        self.worker_events(id.as_str(), kinds, None)
            .await
            .unwrap()
            .worker
            .unwrap()
    }

    /// Issue a token to a worker; returns its id.
    pub async fn rotate(&mut self, worker: &str, hash: &str) -> TokenId {
        let token = TokenId(self.mint());
        let kinds = vec![EventKind::WorkerTokenRotated { token }];
        self.worker_events(worker, kinds, Some(hash)).await.unwrap();
        token
    }
}

/// Every worker event kind, written through the store: three workers, one
/// that changed in every way a worker can, one disabled, one untouched.
pub async fn busy_registry(h: &mut Harness) {
    h.register(NewWorker {
        labels: [("net".to_owned(), "internal".to_owned())].into(),
        ..new_worker(
            "release-notes-agent",
            WorkerKind::Agent,
            &["release-notes.draft"],
        )
    })
    .await;
    h.rotate("release-notes-agent", &"a".repeat(64)).await;
    h.advance(10);
    h.worker_events(
        "release-notes-agent",
        vec![
            EventKind::WorkerVersionChanged {
                from: "0.1.0".into(),
                to: "0.2.0".into(),
            },
            EventKind::WorkerCapabilitiesChanged {
                capabilities: vec!["release-notes.draft".into(), "changelog.draft".into()],
            },
            EventKind::WorkerLabelsChanged {
                labels: [
                    ("net".to_owned(), "internal".to_owned()),
                    ("model".to_owned(), "opus".to_owned()),
                ]
                .into(),
                reason: "moved to the opus drafter".into(),
            },
        ],
        None,
    )
    .await
    .unwrap();
    h.rotate("release-notes-agent", &"b".repeat(64)).await;
    h.worker_events(
        "release-notes-agent",
        vec![
            EventKind::WorkerDisabled {
                reason: Some("rotating keys".into()),
            },
            EventKind::WorkerEnabled,
        ],
        None,
    )
    .await
    .unwrap();

    h.register(new_worker("gautier", WorkerKind::Human, &[]))
        .await;
    h.worker_events(
        "gautier",
        vec![EventKind::WorkerDisabled { reason: None }],
        None,
    )
    .await
    .unwrap();

    h.register(new_worker("github", WorkerKind::Connector, &[]))
        .await;
}
