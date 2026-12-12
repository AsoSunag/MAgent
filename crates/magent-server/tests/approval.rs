//! Week 2, T3.3: the approval gate over HTTP. A result that awaits approval
//! is approved or rejected by a person other than its submitter; models,
//! intakes and copilots never review.

mod common;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::{AGENT, HUMAN, TYPE, Tokens, new_worker, register, register_workers, repo};
use http_body_util::BodyExt;
use magent_core::{NewWorker, WorkerKind};
use magent_server::{App, Config, FakeClock, router};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use tower::ServiceExt;

/// A person who submitted nothing here, so may review.
const REVIEWER: &str = "dana";

struct Api {
    router: Router,
    app: App,
    tokens: Tokens,
    /// gautier's second record, which may claim: a human submitter.
    desk: String,
    /// dana at the CLI.
    dana: String,
    /// dana working through an assistant.
    copilot: String,
    _dir: TempDir,
}

fn person(id: &str, owner: &str, kind: WorkerKind) -> NewWorker {
    NewWorker {
        owner: owner.to_owned(),
        ..new_worker(id, kind, &[])
    }
}

/// The repo policy (autonomy L2, approve by humans), with people allowed to
/// claim through `gautier-desk`.
async fn api() -> Api {
    let dir = tempfile::tempdir().unwrap();
    let policies = dir.path().join("policies");
    std::fs::create_dir(&policies).unwrap();
    let file = format!("{TYPE}.yaml");
    let policy = std::fs::read_to_string(repo("policies").join(&file)).unwrap();
    assert!(
        policy.contains("approve:"),
        "the repo policy names its reviewers"
    );
    let policy = policy
        .replacen("kinds: [agent] ", "kinds: [agent, human] ", 1)
        .replacen(
            "workers: [release-notes-agent]",
            "workers: [release-notes-agent, gautier-desk]",
            1,
        );
    assert!(policy.contains("gautier-desk"));
    std::fs::write(policies.join(file), policy).unwrap();

    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies,
        pools: None,
    };
    let app = App::open(&config, clock).await.unwrap();
    let tokens = register_workers(&app).await;
    let desk = register(&app, new_worker("gautier-desk", WorkerKind::Human, &[TYPE])).await;
    let dana = register(&app, person("dana-cli", REVIEWER, WorkerKind::Human)).await;
    let copilot = register(&app, person("dana-copilot", REVIEWER, WorkerKind::Copilot)).await;
    Api {
        router: router(app.clone()),
        app,
        tokens,
        desk,
        dana,
        copilot,
        _dir: dir,
    }
}

impl Api {
    async fn call(
        &self,
        method: Method,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let body = body.map_or_else(Body::empty, |json| Body::from(json.to_string()));
        let response = self
            .router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)))
        };
        (status, json)
    }

    async fn post(&self, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call(Method::POST, uri, token, body).await
    }

    async fn show(&self, id: &str) -> Value {
        let (status, body) = self
            .call(
                Method::GET,
                &format!("/tasks/{id}"),
                &self.tokens.human,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn create(&self) -> String {
        let task = json!({
            "task_type": TYPE,
            "title": "Release notes for v1.3",
            "inputs": {"range": "v1.2..v1.3"},
            "source": {"system": "cli"},
        });
        let (status, body) = self.post("/tasks", &self.tokens.human, Some(task)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["task"]["id"].as_str().unwrap().to_owned()
    }

    /// Claim and submit as the holder of `token`: the task then awaits
    /// approval.
    async fn submit(&self, id: &str, token: &str) {
        let (status, body) = self.post(&format!("/tasks/{id}/claim"), token, None).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let lease = body["lease"]["id"].as_str().unwrap().to_owned();
        let (status, body) = self
            .post(
                &format!("/leases/{lease}/submit"),
                token,
                Some(json!({"result": {"markdown": "# v1.3"}})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["task"]["state"], "awaiting_approval");
    }

    async fn approve(&self, id: &str, token: &str) -> (StatusCode, Value) {
        self.post(&format!("/tasks/{id}/approve"), token, None)
            .await
    }

    async fn reject(&self, id: &str, token: &str, feedback: &str) -> (StatusCode, Value) {
        self.post(
            &format!("/tasks/{id}/reject"),
            token,
            Some(json!({ "feedback": feedback })),
        )
        .await
    }

    /// A refusal: the status and the rule it names.
    #[track_caller]
    fn refused(&self, (status, body): (StatusCode, Value), want: StatusCode, rule: &str) {
        assert_eq!(status, want, "{body}");
        assert_eq!(body["error"]["rule"], rule, "{body}");
    }

    async fn assert_projection_exact(&self) {
        let diff = self.app.store().check_projection().await.unwrap();
        assert!(diff.is_empty(), "projection differs from the log: {diff:?}");
    }
}

/// T3.3: a model's result waits for a person. No model, connector or
/// copilot can approve or reject it, and no one, a person included, can
/// review a result they submitted. Another person approves: the task is
/// done and the approval names the worker version.
#[tokio::test]
async fn approval_gate_refuses_models_and_self_approval() {
    let api = api().await;

    // A model's result.
    let by_model = api.create().await;
    api.submit(&by_model, &api.tokens.agent).await;
    let before = api.show(&by_model).await;
    assert_eq!(before["submission"]["worker"], AGENT);
    // The model that did the work, like any model, is refused by kind.
    let refusal = api.approve(&by_model, &api.tokens.agent).await;
    api.refused(refusal, StatusCode::FORBIDDEN, "policy.actor_kind");
    let refusal = api
        .reject(&by_model, &api.tokens.agent, "looks wrong")
        .await;
    api.refused(refusal, StatusCode::FORBIDDEN, "policy.actor_kind");
    let refusal = api.approve(&by_model, &api.tokens.connector).await;
    api.refused(refusal, StatusCode::FORBIDDEN, "policy.scope");
    let (status, body) = api.approve(&by_model, &api.copilot).await;
    api.refused(
        (status, body.clone()),
        StatusCode::FORBIDDEN,
        "policy.actor_kind",
    );
    assert!(
        body["error"]["reason"]
            .as_str()
            .is_some_and(|m| m.contains("copilot")),
        "{body}"
    );
    assert_eq!(api.show(&by_model).await, before, "refusals change nothing");
    let refusals = api
        .app
        .store()
        .task_events(by_model.parse().unwrap())
        .await
        .unwrap();
    assert_eq!(
        refusals
            .iter()
            .filter(|e| e.kind.name() == "command_rejected")
            .count(),
        4,
        "each refusal is on the task's record"
    );

    let (status, body) = api.approve(&by_model, &api.dana).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["state"], "done");
    assert_eq!(body["events"][0]["kind"]["type"], "result_approved");
    assert_eq!(body["events"][0]["kind"]["worker_version"], "0.1.0");
    assert_eq!(body["events"][0]["actor"]["id"], REVIEWER);
    let refusal = api.approve(&by_model, &api.dana).await;
    api.refused(refusal, StatusCode::CONFLICT, "invalid_state");

    // A person's result: they cannot approve or reject it, through any of
    // their records.
    let by_person = api.create().await;
    api.submit(&by_person, &api.desk).await;
    assert_eq!(api.show(&by_person).await["submission"]["by"]["id"], HUMAN);
    for token in [&api.desk, &api.tokens.human] {
        let refusal = api.approve(&by_person, token).await;
        api.refused(refusal, StatusCode::FORBIDDEN, "policy.self_approval");
        let refusal = api.reject(&by_person, token, "redo it").await;
        api.refused(refusal, StatusCode::FORBIDDEN, "policy.self_approval");
    }
    let (status, body) = api.approve(&by_person, &api.dana).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["state"], "done");
    api.assert_projection_exact().await;
}

/// T3.3: a rejection needs feedback. It sends the task back to the queue
/// with the feedback on it, for the next attempt to read; the next result
/// waits for review again.
#[tokio::test]
async fn rejected_result_returns_to_queue_with_feedback() {
    let api = api().await;
    let id = api.create().await;
    api.submit(&id, &api.tokens.agent).await;

    let refusal = api.reject(&id, &api.dana, "   ").await;
    api.refused(refusal, StatusCode::BAD_REQUEST, "invalid_input");
    let (status, _) = api
        .post(&format!("/tasks/{id}/reject"), &api.dana, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a reject needs a body");
    assert_eq!(api.show(&id).await["state"], "awaiting_approval");

    let feedback = "Group the fixes by component";
    let (status, body) = api.reject(&id, &api.dana, feedback).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let event = &body["events"][0];
    assert_eq!(event["kind"]["type"], "result_rejected");
    assert_eq!(event["kind"]["feedback"], feedback);
    assert_eq!(event["kind"]["worker_version"], "0.1.0");
    let task = api.show(&id).await;
    assert_eq!(task["state"], "queued");
    assert_eq!(task["feedback"], feedback);
    assert_eq!(task["holder"], Value::Null);
    assert!(task.get("submission").is_none(), "{task}");

    // The next attempt sees the feedback, and its result waits again.
    api.submit(&id, &api.tokens.agent).await;
    let task = api.show(&id).await;
    assert_eq!(task["feedback"], feedback, "the latest feedback stays");
    assert_eq!(task["submission"]["worker"], AGENT);
    let (status, body) = api.approve(&id, &api.dana).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["state"], "done");

    // An unknown task is 404, as for any task command.
    let missing = "01M9AE35M00000000000000009";
    let refusal = api.approve(missing, &api.dana).await;
    api.refused(refusal, StatusCode::NOT_FOUND, "task_not_found");
    api.assert_projection_exact().await;
}

impl Api {
    /// The inbox of `token`: the ids it may claim and review, in order.
    async fn inbox(&self, token: &str) -> (Vec<String>, Vec<String>) {
        let (status, body) = self.call(Method::GET, "/inbox", token, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let ids = |list: &Value| {
            list.as_array()
                .unwrap()
                .iter()
                .map(|t| t["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        (ids(&body["claim"]), ids(&body["review"]))
    }
}

/// T4.1: the inbox offers exactly what the board would allow: queued tasks
/// the worker may claim (both sides of the claim check), and results the
/// person may review (never their own), newest first.
#[tokio::test]
async fn inbox_lists_what_the_token_may_claim_and_review() {
    let api = api().await;
    let by_agent = api.create().await;
    api.submit(&by_agent, &api.tokens.agent).await;
    let by_desk = api.create().await;
    api.submit(&by_desk, &api.desk).await;
    let queued = api.create().await;
    let newer = api.create().await;
    let none = || (Vec::<String>::new(), Vec::<String>::new());

    // The agent may claim both queued tasks and reviews nothing.
    assert_eq!(
        api.inbox(&api.tokens.agent).await,
        (vec![newer.clone(), queued.clone()], vec![])
    );
    // gautier at the desk may claim them too, and review the agent's result
    // but not the one he submitted.
    assert_eq!(
        api.inbox(&api.desk).await,
        (vec![newer.clone(), queued.clone()], vec![by_agent.clone()])
    );
    // The same person through a record that cannot claim.
    assert_eq!(
        api.inbox(&api.tokens.human).await,
        (vec![], vec![by_agent.clone()])
    );
    // dana claims nothing (no capability) and reviews both, newest first.
    assert_eq!(
        api.inbox(&api.dana).await,
        (vec![], vec![by_desk.clone(), by_agent.clone()])
    );
    // A copilot or a connector has nothing to do here.
    assert_eq!(api.inbox(&api.copilot).await, none());
    assert_eq!(api.inbox(&api.tokens.connector).await, none());

    // Once reviewed, a result leaves every inbox.
    let (status, _) = api.approve(&by_desk, &api.dana).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(api.inbox(&api.dana).await, (vec![], vec![by_agent]));
}

/// Decided 9 December 2026: an admin may approve their own work, so the
/// one person on a small board can sign off. gautier submits through his
/// desk record, cannot review it there, and approves it with the admin
/// token; it shows in the admin's inbox. Everyone else is still refused
/// (above).
#[tokio::test]
async fn an_admin_approves_their_own_work() {
    let api = api().await;
    let admin = api
        .app
        .bootstrap_admin()
        .await
        .unwrap()
        .expect("a new board issues the admin token");
    let id = api.create().await;
    api.submit(&id, &api.desk).await;
    let refusal = api.approve(&id, &api.desk).await;
    api.refused(refusal, StatusCode::FORBIDDEN, "policy.self_approval");
    assert_eq!(api.inbox(&admin).await, (vec![], vec![id.clone()]));

    let (status, body) = api.approve(&id, &admin).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["state"], "done");
    assert_eq!(body["events"][0]["actor"]["id"], "admin");
    api.assert_projection_exact().await;
}

// ---- week 3, T2.3: L3 sampling and L4 auto-apply ---------------------------

mod ladder {
    use super::*;
    use magent_core::{Actor, ClaimTarget, Command, EventKind, NewTask, Source, TaskId, WorkerId};
    use magent_server::Outcome;

    const WORKER: &str = "ladder-agent";

    /// An L4 type, two L3 types (one sampled every third result, one at the
    /// default of five) and their agent.
    async fn board() -> (App, TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let policies = dir.path().join("policies");
        std::fs::create_dir(&policies).unwrap();
        let common = "create: {kinds: [human]}\nclaim: {kinds: [agent]}\nlease_seconds: 60\n\
                      input_schema: {type: object}\n";
        for (name, extra) in [
            ("summary", "autonomy: L4\n"),
            ("translation", "autonomy: L3\nreview: {sample_every: 3}\n"),
            ("caption", "autonomy: L3\n"),
        ] {
            std::fs::write(
                policies.join(format!("{name}.yaml")),
                format!("type: {name}\n{extra}{common}"),
            )
            .unwrap();
        }
        let config = Config {
            database: dir.path().join("board.sqlite"),
            data_dir: dir.path().join("board.data"),
            admins: Vec::new(),
            policies,
            pools: None,
        };
        let clock = Arc::new(FakeClock::new(
            OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
        ));
        let app = App::open(&config, clock).await.unwrap();
        register(
            &app,
            new_worker(
                WORKER,
                WorkerKind::Agent,
                &["summary", "translation", "caption"],
            ),
        )
        .await;
        (app, dir)
    }

    fn agent() -> Actor {
        Actor::Agent {
            worker: WorkerId::from(WORKER),
            version: "0.1.0".to_owned(),
        }
    }

    /// Create, claim and submit one task of `task_type`: the submit's
    /// events, by kind, and the task's state after it.
    async fn work(app: &App, task_type: &str) -> (TaskId, Vec<EventKind>, &'static str) {
        let new = NewTask {
            requires: Default::default(),
            task_type: task_type.to_owned(),
            title: format!("A {task_type}"),
            inputs: json!({}),
            deps: vec![],
            parent: None,
            priority: 0,
            source: Source::system("cli"),
            idempotency_key: None,
        };
        let Outcome::Accepted {
            task: Some(task), ..
        } = app
            .handle(Actor::human(HUMAN), Command::Create(new))
            .await
            .unwrap()
        else {
            panic!("create refused");
        };
        let claim = Command::Claim {
            target: ClaimTarget::Task { id: task.id },
        };
        let Outcome::Accepted { events, .. } = app.handle(agent(), claim).await.unwrap() else {
            panic!("claim refused");
        };
        let EventKind::TaskClaimed { lease, .. } = events[0].kind else {
            panic!("no claim");
        };
        let submit = Command::Submit {
            lease,
            result: json!({ "text": "done" }),
            transcripts: vec![],
        };
        let Outcome::Accepted {
            events,
            task: Some(after),
            ..
        } = app.handle(agent(), submit).await.unwrap()
        else {
            panic!("submit refused");
        };
        (
            task.id,
            events.into_iter().map(|e| e.kind).collect(),
            after.state.as_str(),
        )
    }

    /// An L4 result is applied on submit: `result_applied`, with the worker
    /// version, in the submit's own append; the task is done and no person
    /// sees it.
    #[tokio::test]
    async fn l4_results_apply_on_submit() {
        let (app, _dir) = board().await;
        for _ in 0..6 {
            let (_, events, state) = work(&app, "summary").await;
            assert_eq!(state, "done");
            let names: Vec<&str> = events.iter().map(EventKind::name).collect();
            assert_eq!(names, ["result_submitted", "result_applied"]);
            assert_eq!(
                events[1],
                EventKind::ResultApplied {
                    worker_version: Some("0.1.0".into())
                }
            );
        }
        assert!(app.store().check_projection().await.unwrap().is_empty());
    }

    /// An L3 result is applied on submit too, except a deterministic
    /// sample: the type's first result, then every `review.sample_every`th
    /// (five by default), counted per task type. A sampled result says so
    /// on `result_submitted`, waits in `awaiting_approval` like an L2
    /// result, and a person approves it.
    #[tokio::test]
    async fn l3_samples_wait_for_review() {
        let (app, _dir) = board().await;
        let mut held = Vec::new();
        for n in 1..=7 {
            let (id, events, state) = work(&app, "translation").await;
            // Another L3 type's results do not move this type's count.
            work(&app, "caption").await;
            let sampled = matches!(n, 1 | 4 | 7);
            let EventKind::ResultSubmitted { review, .. } = &events[0] else {
                panic!("{events:?}");
            };
            assert_eq!(*review, sampled, "result {n}");
            if sampled {
                assert_eq!(state, "awaiting_approval", "result {n}");
                assert_eq!(events.len(), 1, "no result_applied while it waits");
                held.push(id);
            } else {
                assert_eq!(state, "done", "result {n}");
                assert_eq!(events[1].name(), "result_applied");
            }
        }
        // The default: the 1st and 6th of seven captions wait.
        let tasks = app.store().tasks().await.unwrap();
        let waiting: Vec<_> = tasks
            .iter()
            .filter(|t| t.task_type == "caption" && t.state.as_str() == "awaiting_approval")
            .collect();
        assert_eq!(waiting.len(), 2);

        for id in held {
            let Outcome::Accepted {
                task: Some(task),
                events,
                ..
            } = app
                .handle(Actor::human("dana"), Command::Approve { id })
                .await
                .unwrap()
            else {
                panic!("approve refused");
            };
            assert_eq!(task.state.as_str(), "done");
            assert_eq!(events[0].kind.name(), "result_approved");
        }
        assert!(app.store().check_projection().await.unwrap().is_empty());
    }
}

/// Task ids keep creation order even within one millisecond, so "newest
/// first" in the inbox is never a coin flip between two fast creates.
#[tokio::test]
async fn task_ids_follow_creation_order() {
    let api = api().await;
    let mut ids = Vec::new();
    for _ in 0..50 {
        ids.push(api.create().await);
    }
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted, "ids must increase in creation order");
    let mut newest_first = ids.clone();
    newest_first.reverse();
    assert_eq!(api.inbox(&api.tokens.agent).await, (newest_first, vec![]));
}
