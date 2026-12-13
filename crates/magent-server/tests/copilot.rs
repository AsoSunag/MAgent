//! Week 7, day 7: copilot mode over HTTP. A person signed in to the web UI
//! asks for a copilot on a chore; any agent whose labels match takes it in
//! copilot mode; the two chat through the board; only the person submits,
//! with the chat as the claim's transcript; and another person approves.

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::repo;
use http_body_util::BodyExt;
use magent_server::{App, Clock, Config, FakeClock, SESSION_COOKIE, router};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use tower::ServiceExt;

struct Board {
    router: Router,
    app: App,
    clock: Arc<FakeClock>,
    admin: String,
    /// gautier's own record, a person at the CLI who may claim chores.
    person: String,
    /// ana, another person, who approves.
    ana: String,
    /// An agent on the Unreal machine: no capabilities, `app.unreal=5.5`.
    unreal: String,
    /// An agent with no labels.
    plain: String,
    _dir: TempDir,
}

/// Who sends a request.
#[derive(Clone, Copy)]
enum As<'a> {
    Bearer(&'a str),
    Session { cookie: &'a str, csrf: &'a str },
}

async fn board() -> Board {
    board_with(&[]).await
}

/// A board with the repository's policies and `extra` task types, each a
/// copy of `chore` under another name, which gautier may claim too.
async fn board_with(extra: &[&str]) -> Board {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let policies = if extra.is_empty() {
        repo("policies")
    } else {
        let policies = dir.path().join("policies");
        std::fs::create_dir(&policies).unwrap();
        for entry in std::fs::read_dir(repo("policies")).unwrap() {
            let path = entry.unwrap().path();
            std::fs::copy(&path, policies.join(path.file_name().unwrap())).unwrap();
        }
        let chore = std::fs::read_to_string(repo("policies").join("chore.yaml")).unwrap();
        for task_type in extra {
            let doc = chore.replace("type: chore", &format!("type: {task_type}"));
            std::fs::write(policies.join(format!("{task_type}.yaml")), doc).unwrap();
        }
        policies
    };
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies,
        pools: None,
    };
    let app = App::open(&config, clock.clone()).await.unwrap();
    let admin = app.bootstrap_admin().await.unwrap().unwrap();
    let mut board = Board {
        router: router(app.clone()),
        app,
        clock,
        admin,
        person: String::new(),
        ana: String::new(),
        unreal: String::new(),
        plain: String::new(),
        _dir: dir,
    };
    let can: Vec<&str> = std::iter::once("chore")
        .chain(extra.iter().copied())
        .collect();
    board.person = board
        .register("gautier", "human", "gautier", &can, json!({}))
        .await;
    board.ana = board
        .register("ana", "human", "ana", &["chore"], json!({}))
        .await;
    board.unreal = board
        .register(
            "unreal-1",
            "agent",
            "gautier",
            &[],
            json!({"app.unreal": "5.5"}),
        )
        .await;
    board.plain = board
        .register("plain", "agent", "gautier", &[], json!({}))
        .await;
    board
}

impl Board {
    async fn call(
        &self,
        method: Method,
        uri: &str,
        who: As<'_>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        match who {
            As::Bearer(token) => {
                request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            As::Session { cookie, csrf } => {
                request = request
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
                    .header("X-CSRF-Token", csrf);
            }
        }
        let body = match body {
            Some(json) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        let response = self
            .router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, body)
    }

    async fn post(&self, uri: &str, who: As<'_>, body: Option<Value>) -> (StatusCode, Value) {
        self.call(Method::POST, uri, who, body).await
    }

    async fn get(&self, uri: &str, who: As<'_>) -> (StatusCode, Value) {
        self.call(Method::GET, uri, who, None).await
    }

    async fn register(
        &self,
        id: &str,
        kind: &str,
        owner: &str,
        can: &[&str],
        labels: Value,
    ) -> String {
        let record = json!({
            "id": id, "kind": kind, "owner": owner, "capabilities": can,
            "version": "1.4.0", "labels": labels,
        });
        let (status, body) = self
            .post("/workers", As::Bearer(&self.admin), Some(record))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["token"].as_str().unwrap().to_owned()
    }

    /// Sign in with a person's token: the cookie's secret and the CSRF
    /// token.
    async fn sign_in(&self, token: &str) -> (String, String) {
        let request = Request::post("/session")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "token": token }).to_string()))
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .strip_prefix(&format!("{SESSION_COOKIE}="))
            .unwrap()
            .to_owned();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        (cookie, body["csrf_token"].as_str().unwrap().to_owned())
    }

    /// A chore that needs the Unreal Editor, created by gautier; its id.
    async fn unreal_chore(&self, title: &str) -> String {
        let task = json!({
            "task_type": "chore",
            "title": title,
            "inputs": {"description": "Check the lighting of level 3"},
            "source": {"system": "cli"},
            "requires": ["app.unreal"],
        });
        let (status, body) = self
            .post("/tasks", As::Bearer(&self.person), Some(task))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["task"]["id"].as_str().unwrap().to_owned()
    }

    async fn events(&self, id: &str) -> Vec<Value> {
        let (_, events) = self
            .get(&format!("/tasks/{id}/events"), As::Bearer(&self.admin))
            .await;
        events.as_array().unwrap().clone()
    }

    async fn assert_projection_exact(&self) {
        let diff = self.app.store().check_projection().await.unwrap();
        assert!(diff.is_empty(), "projection differs from the log: {diff:?}");
    }
}

fn kinds(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|e| e["kind"]["type"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_person_works_a_task_with_any_matching_worker_from_the_ui() {
    let board = board().await;
    let id = board.unreal_chore("Check level 3").await;
    let (cookie, csrf) = board.sign_in(&board.person).await;
    let me = As::Session {
        cookie: &cookie,
        csrf: &csrf,
    };

    // The person asks from the UI: the task stays queued, held for them.
    let (status, body) = board.post(&format!("/tasks/{id}/copilot"), me, None).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["task"]["state"], "queued");
    assert_eq!(body["task"]["copilot"]["person"], "gautier");
    let requested = &body["events"][0];
    assert_eq!(requested["kind"]["type"], "copilot_requested");
    assert_eq!(
        requested["actor"],
        json!({"kind": "human", "id": "gautier", "worker": "gautier"})
    );

    // It says where it stands: no one ahead, the one agent whose labels
    // match could take it.
    let (_, status_body) = board.get(&format!("/tasks/{id}/copilot"), me).await;
    let waiting = &status_body["copilot"];
    assert_eq!(waiting["state"], "waiting");
    assert_eq!(waiting["ahead"], 0);
    assert_eq!(waiting["workers"], json!(["unreal-1"]));
    assert_eq!(waiting["unmatched"], false);
    // Demand counts it as a copilot request.
    let (_, demand) = board.get("/demand", As::Bearer(&board.admin)).await;
    let group = &demand["groups"][0];
    assert_eq!(
        (group["copilot"].clone(), group["queued"].clone()),
        (json!(true), json!(1))
    );

    // No one takes it from the queue, the person included, and their inbox
    // no longer offers it.
    let (status, body) = board
        .post(
            &format!("/tasks/{id}/claim"),
            As::Bearer(&board.person),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["rule"], "claim.copilot_requested");
    let (_, inbox) = board.get("/inbox", As::Bearer(&board.person)).await;
    assert_eq!(inbox["claim"], json!([]));

    // A worker whose labels miss it finds nothing; one asking only for its
    // queue finds nothing either.
    let copilot_mode = json!({"modes": ["copilot"], "version": "1.4.0"});
    let (status, _) = board
        .post(
            "/tasks/claim",
            As::Bearer(&board.plain),
            Some(copilot_mode.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = board
        .post(
            "/tasks/claim",
            As::Bearer(&board.unreal),
            Some(json!({"task_type": "chore"})),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // The matching agent takes it as gautier's copilot.
    let (status, claim) = board
        .post(
            "/tasks/claim",
            As::Bearer(&board.unreal),
            Some(copilot_mode),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{claim}");
    assert_eq!(claim["task"]["id"], id.as_str());
    assert_eq!(claim["task"]["copilot"]["worker"], "unreal-1");
    let claimed = &claim["events"][0]["kind"];
    assert_eq!(claimed["copilot"], "gautier");
    assert_eq!(claimed["worker"], "unreal-1");
    assert!(
        claim.get("upload").is_none(),
        "an agent gets no upload token"
    );
    let lease = claim["lease"]["id"].as_str().unwrap().to_owned();
    let (status, _) = board
        .post(
            &format!("/leases/{lease}/heartbeat"),
            As::Bearer(&board.unreal),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    // The person now sees the claim, for the chat.
    let (_, working) = board.get(&format!("/tasks/{id}/copilot"), me).await;
    assert_eq!(working["copilot"]["state"], "working");
    assert_eq!(working["copilot"]["lease"], lease.as_str());
    let (_, someone) = board
        .get(&format!("/tasks/{id}/copilot"), As::Bearer(&board.ana))
        .await;
    assert!(someone["copilot"].get("lease").is_none(), "{someone}");

    // They chat through the board.
    let chat = format!("/leases/{lease}/messages");
    let (status, first) = board
        .post(
            &chat,
            As::Bearer(&board.unreal),
            Some(json!({"body": "Opening level 3 in the editor."})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    assert_eq!(
        (first["author"].clone(), first["name"].clone()),
        (json!("worker"), json!("unreal-1"))
    );
    let (_, read) = board.get(&format!("{chat}?after=0"), me).await;
    assert_eq!(read["messages"].as_array().unwrap().len(), 1);
    let (status, reply) = board
        .post(
            &chat,
            me,
            Some(json!({"body": "Check the sun's angle too. My key is sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["author"], "person");
    let after = first["seq"].as_i64().unwrap();
    let (_, read) = board
        .get(&format!("{chat}?after={after}"), As::Bearer(&board.unreal))
        .await;
    assert_eq!(read["messages"][0]["author"], "person");

    // No one else reads or writes it.
    let (status, body) = board.get(&chat, As::Bearer(&board.ana)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "copilot.not_party");
    let (status, _) = board.get(&chat, As::Bearer(&board.plain)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Only the worker proposes, and only a result the type accepts.
    let (status, body) = board
        .post(
            &chat,
            me,
            Some(json!({"body": "Here", "proposal": {"summary": "mine"}})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = board
        .post(
            &chat,
            As::Bearer(&board.unreal),
            Some(json!({"body": "Done?", "proposal": {"summary": ""}})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["rule"], "policy.output_schema");
    let proposal = json!({"summary": "Level 3 lighting checked; the sun angle is fixed"});
    let (status, _) = board
        .post(
            &chat,
            As::Bearer(&board.unreal),
            Some(json!({"body": "Here is what I did.", "proposal": proposal})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    // The worker cannot submit: only the person does.
    let submit = format!("/leases/{lease}/submit");
    let (status, body) = board
        .post(
            &submit,
            As::Bearer(&board.unreal),
            Some(json!({"result": proposal})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "copilot.person_submits");

    // The person submits it from the UI, with the chat as the transcript.
    let (status, body) = board
        .post(&submit, me, Some(json!({"result": proposal, "chat": true})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["state"], "awaiting_approval");
    assert!(body["task"].get("copilot").is_none());
    let submission = &body["task"]["submission"];
    assert_eq!(submission["by"]["id"], "gautier");
    assert_eq!(submission["worker"], "unreal-1");
    assert_eq!(submission["worker_version"], "1.4.0");
    let events = board.events(&id).await;
    assert_eq!(
        kinds(&events)[1..],
        [
            "copilot_requested",
            "command_rejected",
            "task_claimed",
            "task_started",
            "command_rejected",
            "transcript_attached",
            "result_submitted"
        ]
    );
    let attached = &events[events.len() - 2]["kind"];
    assert_eq!(attached["session"], "copilot-chat");
    assert!(attached["redactions"].as_u64().unwrap() >= 1, "{attached}");
    // The transcript is redacted and holds every message.
    let (_, list) = board
        .get(
            &format!("/tasks/{id}/transcripts"),
            As::Bearer(&board.admin),
        )
        .await;
    let transcript = list[0]["id"].as_str().unwrap();
    let request = Request::get(format!("/transcripts/{transcript}"))
        .header(header::AUTHORIZATION, format!("Bearer {}", board.admin))
        .body(Body::empty())
        .unwrap();
    let response = board.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let text = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert_eq!(text.lines().count(), 3, "{text}");
    assert!(!text.contains("sk-ant-api03"), "{text}");
    assert!(text.contains("Check the sun's angle too"));
    assert!(text.contains("\"proposal\""));

    // The chat ended with the claim.
    let (status, body) = board.get(&chat, me).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let left = board
        .app
        .store()
        .messages(lease.parse().unwrap(), 0, 100)
        .await
        .unwrap();
    assert!(left.is_empty());

    // The person cannot approve their own result; another person can.
    let (status, body) = board.post(&format!("/tasks/{id}/approve"), me, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = board
        .post(
            &format!("/tasks/{id}/approve"),
            As::Bearer(&board.ana),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["state"], "done");
    board.assert_projection_exact().await;
}

#[tokio::test]
async fn only_a_person_who_may_claim_asks_and_only_they_or_an_admin_cancel() {
    let board = board().await;
    let id = board.unreal_chore("Check level 4").await;
    let ask = format!("/tasks/{id}/copilot");

    // An agent cannot ask; nor can a person whose records may not claim
    // chores.
    let (status, body) = board.post(&ask, As::Bearer(&board.unreal), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "policy.actor_kind");
    let leo = board.register("leo", "human", "leo", &[], json!({})).await;
    let (status, body) = board.post(&ask, As::Bearer(&leo), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "policy.worker_capabilities");
    // A person with no record at all, such as the admin, cannot either.
    let (status, body) = board.post(&ask, As::Bearer(&board.admin), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "policy.unknown_worker");

    // gautier asks at the CLI; ana cannot withdraw it, gautier can.
    let (status, _) = board.post(&ask, As::Bearer(&board.person), None).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = board.post(&ask, As::Bearer(&board.ana), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["rule"], "claim.copilot_requested");
    let cancel = format!("/tasks/{id}/copilot/cancel");
    let (status, body) = board.post(&cancel, As::Bearer(&board.ana), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "copilot.not_requester");
    let (status, body) = board
        .post(
            &cancel,
            As::Bearer(&board.person),
            Some(json!({"reason": "I'll do it myself"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["task"].get("copilot").is_none());
    let (status, body) = board.post(&cancel, As::Bearer(&board.person), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["rule"], "copilot.no_request");
    let (_, shown) = board.get(&ask, As::Bearer(&board.person)).await;
    assert_eq!(shown, json!({"copilot": null}));

    // An admin withdraws anyone's.
    let (status, _) = board.post(&ask, As::Bearer(&board.ana), None).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = board.post(&cancel, As::Bearer(&board.admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // With the request gone, the task is anyone's again.
    let (status, body) = board
        .post(
            &format!("/tasks/{id}/claim"),
            As::Bearer(&board.person),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["rule"], "claim.requirements");
    board.assert_projection_exact().await;
}

#[tokio::test]
async fn requests_are_taken_in_the_order_they_were_made() {
    let board = board().await;
    let first = board.unreal_chore("Asked second").await;
    let second = board.unreal_chore("Asked first").await;
    for id in [&second, &first] {
        let (status, _) = board
            .post(
                &format!("/tasks/{id}/copilot"),
                As::Bearer(&board.person),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::CREATED);
        board.clock.advance(time::Duration::seconds(1));
    }
    let (_, later) = board
        .get(
            &format!("/tasks/{first}/copilot"),
            As::Bearer(&board.person),
        )
        .await;
    assert_eq!(later["copilot"]["ahead"], 1, "{later}");

    // A worker that takes both its queue and copilot requests takes the
    // oldest request first.
    let both = json!({"modes": ["auto", "copilot"], "task_type": "chore"});
    let (status, claim) = board
        .post("/tasks/claim", As::Bearer(&board.unreal), Some(both))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{claim}");
    assert_eq!(claim["task"]["id"], second.as_str());
    let (_, later) = board
        .get(
            &format!("/tasks/{first}/copilot"),
            As::Bearer(&board.person),
        )
        .await;
    assert_eq!(later["copilot"]["ahead"], 0, "{later}");

    // The worker releases: the session ends and the task is anyone's.
    let lease = claim["lease"]["id"].as_str().unwrap();
    let (status, body) = board
        .post(
            &format!("/leases/{lease}/release"),
            As::Bearer(&board.unreal),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["state"], "queued");
    assert!(body["task"].get("copilot").is_none());
    board.assert_projection_exact().await;
}

#[tokio::test]
async fn a_request_held_by_its_types_limit_does_not_hold_up_the_next() {
    let board = board_with(&["errand"]).await;
    let task = |task_type: &str, title: &str| {
        json!({
            "task_type": task_type,
            "title": title,
            "inputs": {"description": title},
            "source": {"system": "cli"},
        })
    };
    let create = async |task_type: &str, title: &str| {
        let (status, body) = board
            .post(
                "/tasks",
                As::Bearer(&board.person),
                Some(task(task_type, title)),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["task"]["id"].as_str().unwrap().to_owned()
    };

    // Chores take one claim at a time, and gautier holds it.
    let (status, set) = board
        .post(
            "/policies/chore/max-concurrent",
            As::Bearer(&board.admin),
            Some(json!({"max": 1, "reason": "one chore at a time"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{set}");
    let held = create("chore", "Held by gautier").await;
    let (status, claim) = board
        .post(
            &format!("/tasks/{held}/claim"),
            As::Bearer(&board.person),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{claim}");

    // The oldest request is a chore, which the limit holds; an errand
    // asked for after it is the one a copilot worker takes.
    let chore = create("chore", "Asked first").await;
    let errand = create("errand", "Asked second").await;
    for id in [&chore, &errand] {
        let (status, body) = board
            .post(
                &format!("/tasks/{id}/copilot"),
                As::Bearer(&board.person),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        board.clock.advance(time::Duration::seconds(1));
    }
    let copilot_only = json!({"modes": ["copilot"]});
    let (status, taken) = board
        .post(
            "/tasks/claim",
            As::Bearer(&board.plain),
            Some(copilot_only.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{taken}");
    assert_eq!(taken["task"]["id"], errand.as_str());

    // Only the held chore waits now: nothing to take, not a refusal.
    let (status, nothing) = board
        .post("/tasks/claim", As::Bearer(&board.plain), Some(copilot_only))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{nothing}");
    board.assert_projection_exact().await;
}

#[tokio::test]
async fn a_reader_waiting_on_the_chat_wakes_when_a_message_lands() {
    let board = board().await;
    let id = board.unreal_chore("Check level 5").await;
    let (status, _) = board
        .post(
            &format!("/tasks/{id}/copilot"),
            As::Bearer(&board.person),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, claim) = board
        .post(
            "/tasks/claim",
            As::Bearer(&board.unreal),
            Some(json!({"modes": ["copilot"]})),
        )
        .await;
    let lease = claim["lease"]["id"].as_str().unwrap().to_owned();
    let chat = format!("/leases/{lease}/messages");

    let started = std::time::Instant::now();
    let waiting = format!("{chat}?after=0&wait=20");
    let wait = board.get(&waiting, As::Bearer(&board.unreal));
    let say = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        board
            .post(
                &chat,
                As::Bearer(&board.person),
                Some(json!({"body": "Go ahead."})),
            )
            .await
    };
    let ((status, read), (posted, _)) = tokio::join!(wait, say);
    assert_eq!((status, posted), (StatusCode::OK, StatusCode::CREATED));
    assert_eq!(read["messages"][0]["body"], "Go ahead.");
    assert!(started.elapsed() < Duration::from_secs(10), "it woke early");

    // With nothing new, a read with no wait answers at once.
    let (status, read) = board
        .get(&format!("{chat}?after=99"), As::Bearer(&board.unreal))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read["messages"], json!([]));
}

/// A chore requested by gautier and taken by the Unreal agent as his
/// copilot: the task and the claim's lease.
async fn copilot_claim(board: &Board, title: &str) -> (String, String) {
    let id = board.unreal_chore(title).await;
    let (status, _) = board
        .post(
            &format!("/tasks/{id}/copilot"),
            As::Bearer(&board.person),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, claim) = board
        .post(
            "/tasks/claim",
            As::Bearer(&board.unreal),
            Some(json!({"modes": ["copilot"]})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{claim}");
    (id, claim["lease"]["id"].as_str().unwrap().to_owned())
}

/// Fill a claim's chat straight through the store: `count` worker messages
/// of `size` bytes each.
async fn fill_chat(board: &Board, id: &str, lease: &str, count: usize, size: usize) {
    let task: magent_core::TaskId = id.parse().unwrap();
    let lease: magent_core::LeaseId = lease.parse().unwrap();
    let body = "x".repeat(size);
    for _ in 0..count {
        let added = board
            .app
            .store()
            .add_message(
                lease,
                task,
                board.clock.now(),
                "worker",
                "unreal-1",
                &body,
                None,
            )
            .await
            .unwrap();
        assert!(added.is_some(), "the chat filled up early");
    }
}

#[tokio::test]
async fn a_chat_holds_a_bounded_number_of_messages() {
    let board = board().await;
    let (id, lease) = copilot_claim(&board, "Check level 6").await;
    let chat = format!("/leases/{lease}/messages");
    fill_chat(&board, &id, &lease, magent_store::MAX_CHAT_MESSAGES, 10).await;

    let (status, body) = board
        .post(
            &chat,
            As::Bearer(&board.person),
            Some(json!({"body": "One more?"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["rule"], "copilot.chat_full");

    // The chat that is there still reads, and still becomes the transcript.
    let (status, read) = board
        .get(&format!("{chat}?after=0"), As::Bearer(&board.person))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read["messages"].as_array().unwrap().len(), 200);
}

#[tokio::test]
async fn a_chat_holds_a_bounded_number_of_bytes() {
    let board = board().await;
    let (id, lease) = copilot_claim(&board, "Check level 7").await;
    let chat = format!("/leases/{lease}/messages");
    let size = magent_store::MAX_MESSAGE_BYTES;
    let fits = magent_store::MAX_CHAT_BYTES / size;
    fill_chat(&board, &id, &lease, fits - 1, size).await;

    // The last full-size message fits exactly; one byte more does not.
    let (status, body) = board
        .post(
            &chat,
            As::Bearer(&board.unreal),
            Some(json!({"body": "y".repeat(size)})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = board
        .post(&chat, As::Bearer(&board.person), Some(json!({"body": "z"})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["rule"], "copilot.chat_full");

    // A full chat still goes with the submit as one transcript, under the
    // transcript limit.
    let (status, body) = board
        .post(
            &format!("/leases/{lease}/submit"),
            As::Bearer(&board.person),
            Some(json!({"result": {"summary": "Lighting checked."}, "chat": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, transcripts) = board
        .get(
            &format!("/tasks/{id}/transcripts"),
            As::Bearer(&board.person),
        )
        .await;
    let size = transcripts[0]["bytes"].as_u64().unwrap_or(0);
    assert!(
        size > magent_store::MAX_CHAT_BYTES as u64
            && size <= magent_server::MAX_TRANSCRIPT_BYTES as u64,
        "{transcripts}"
    );
}

#[tokio::test]
async fn a_chat_ends_when_its_lease_expires_before_the_sweeper_runs() {
    let board = board().await;
    let (id, lease) = copilot_claim(&board, "Check level 8").await;
    let chat = format!("/leases/{lease}/messages");
    let (status, _) = board
        .post(
            &chat,
            As::Bearer(&board.unreal),
            Some(json!({"body": "Done.", "proposal": {"summary": "Lighting checked."}})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    // chore leases last 600 seconds; no heartbeat, no sweep.
    board.clock.advance(time::Duration::seconds(601));

    for who in [&board.unreal, &board.person] {
        let (status, body) = board
            .post(
                &chat,
                As::Bearer(who),
                Some(json!({"body": "Still there?"})),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["rule"], "lease_mismatch");
        let (status, body) = board.get(&format!("{chat}?after=0"), As::Bearer(who)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["rule"], "lease_mismatch");
    }

    // The person's submit with the chat stores no transcript.
    let (status, body) = board
        .post(
            &format!("/leases/{lease}/submit"),
            As::Bearer(&board.person),
            Some(json!({"result": {"summary": "Lighting checked."}, "chat": true})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (_, transcripts) = board
        .get(
            &format!("/tasks/{id}/transcripts"),
            As::Bearer(&board.admin),
        )
        .await;
    assert_eq!(transcripts, json!([]), "{transcripts}");
}

#[tokio::test]
async fn a_request_status_follows_the_board_while_people_poll_it() {
    let board = board().await;
    let id = board.unreal_chore("Check level 9").await;
    let me = As::Bearer(&board.person);
    let ask = format!("/tasks/{id}/copilot");
    let (status, _) = board.post(&ask, me, None).await;
    assert_eq!(status, StatusCode::CREATED);

    let (_, first) = board.get(&ask, me).await;
    let (_, again) = board.get(&ask, me).await;
    assert_eq!(first, again);
    assert_eq!(first["copilot"]["workers"], json!(["unreal-1"]));

    // A new matching agent shows at once: the board moved, so the demand
    // is computed again, with no wait for the cache to age.
    board
        .register(
            "unreal-2",
            "agent",
            "gautier",
            &[],
            json!({"app.unreal": "5.5"}),
        )
        .await;
    let (_, later) = board.get(&ask, me).await;
    assert_eq!(
        later["copilot"]["workers"],
        json!(["unreal-1", "unreal-2"]),
        "{later}"
    );
}
