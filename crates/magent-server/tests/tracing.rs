//! Week 6, day 6, design decision 14: a run is one trace. Each task command
//! is a span in its run's trace, a claim answers with its trace context,
//! spans carry no content, and with tracing off nothing changes.

mod common;

use std::collections::HashSet;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::{HUMAN, new_worker, register};
use http_body_util::BodyExt;
use magent_core::WorkerKind;
use magent_server::{App, Config, FakeClock, attr, parse_traceparent, router};
use opentelemetry::trace::{SpanId, Status, TracerProvider as _};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use tower::ServiceExt;

const AGENT: &str = "trace-agent";
/// Every piece of content the test sends; none may reach a span.
const SECRETS: [&str; 7] = [
    "SECRET-TITLE",
    "SECRET-INPUT",
    "SECRET-STEP",
    "SECRET-RESULT",
    "SECRET-COMMENT",
    "SECRET-FEEDBACK",
    "mgt_",
];
/// A caller's own trace, as the GitHub intake would send it.
const INTAKE: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";

const POLICIES: &[(&str, &str)] = &[
    (
        "run",
        "type: run\nautonomy: L2\ncreate: {kinds: [human]}\nclaim: {kinds: [agent]}\n\
         approve: {kinds: [human]}\nlease_seconds: 60\n\
         spawn: {types: [step], max_children: 3, max_depth: 1}\n\
         input_schema: {type: object}\n",
    ),
    (
        "step",
        "type: step\nautonomy: L2\ncreate: {kinds: [human, pipeline]}\nclaim: {kinds: [agent]}\n\
         approve: {kinds: [human]}\nlease_seconds: 60\ninput_schema: {type: object}\n",
    ),
];

struct Board {
    router: Router,
    agent: String,
    human: String,
    exporter: Option<(InMemorySpanExporter, SdkTracerProvider)>,
    _dir: TempDir,
}

async fn board(traced: bool) -> Board {
    let dir = tempfile::tempdir().unwrap();
    let policies = dir.path().join("policies");
    std::fs::create_dir(&policies).unwrap();
    for (name, text) in POLICIES {
        std::fs::write(policies.join(format!("{name}.yaml")), text).unwrap();
    }
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies,
        pools: None,
    };
    let clock = Arc::new(FakeClock::new(OffsetDateTime::now_utc()));
    let mut app = App::open(&config, clock).await.unwrap();
    let exporter = if traced {
        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build();
        app = app.with_tracer(provider.tracer(attr::SCOPE));
        Some((exporter, provider))
    } else {
        None
    };
    let agent = register(&app, new_worker(AGENT, WorkerKind::Agent, &["run", "step"])).await;
    let human = register(&app, new_worker(HUMAN, WorkerKind::Human, &[])).await;
    Board {
        router: router(app),
        agent,
        human,
        exporter,
        _dir: dir,
    }
}

impl Board {
    async fn call(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
        traceparent: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        if let Some(tp) = traceparent {
            request = request.header("traceparent", tp);
        }
        let request = match body {
            Some(body) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, body)
    }

    fn spans(&self) -> Vec<SpanData> {
        let (exporter, provider) = self.exporter.as_ref().expect("traced");
        provider.force_flush().unwrap();
        exporter.get_finished_spans().unwrap()
    }

    /// Create a run, claim it, heartbeat and submit a plan of two steps,
    /// approve it, comment, then claim the first step, submit and reject
    /// it. Returns the run's id, the claim answers and the first child.
    async fn whole_run(&self) -> (String, Value, Value, String) {
        let (status, created) = self
            .call(
                Method::POST,
                "/tasks",
                &self.human,
                Some(json!({
                    "task_type": "run",
                    "title": "SECRET-TITLE",
                    "inputs": {"note": "SECRET-INPUT"},
                    "source": {"system": "cli"},
                })),
                Some(INTAKE),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let run = created["task"]["id"].as_str().unwrap().to_owned();

        let (status, claim) = self
            .call(
                Method::POST,
                &format!("/tasks/{run}/claim"),
                &self.agent,
                None,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{claim}");
        let lease = claim["lease"]["id"].as_str().unwrap().to_owned();
        let (status, _) = self
            .call(
                Method::POST,
                &format!("/leases/{lease}/heartbeat"),
                &self.agent,
                None,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        // A second heartbeat writes nothing, and gets no span.
        let (status, _) = self
            .call(
                Method::POST,
                &format!("/leases/{lease}/heartbeat"),
                &self.agent,
                None,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        // A second claim of the same run is refused, and traced as such.
        let (status, _) = self
            .call(
                Method::POST,
                &format!("/tasks/{run}/claim"),
                &self.agent,
                None,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let plan = json!({"children": [
            {"step": "a", "type": "step", "title": "SECRET-STEP one",
             "inputs": {"text": "SECRET-INPUT"}},
            {"step": "b", "type": "step", "title": "SECRET-STEP two",
             "inputs": {"text": "SECRET-RESULT"}, "deps": ["a"]},
        ]});
        // A traceparent from another trace is ignored.
        let (status, body) = self
            .call(
                Method::POST,
                &format!("/leases/{lease}/submit"),
                &self.agent,
                Some(json!({"result": plan})),
                Some("00-11111111111111111111111111111111-2222222222222222-01"),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = self
            .call(
                Method::POST,
                &format!("/tasks/{run}/approve"),
                &self.human,
                None,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let child = body["cascade"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"]["type"] == "task_created" && e["kind"]["state"] == "queued")
            .expect("the first step is queued")["task_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (status, _) = self
            .call(
                Method::POST,
                &format!("/tasks/{run}/comments"),
                &self.human,
                Some(json!({"body": "SECRET-COMMENT"})),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::CREATED);

        let (status, step_claim) = self
            .call(
                Method::POST,
                &format!("/tasks/{child}/claim"),
                &self.agent,
                None,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{step_claim}");
        let step_lease = step_claim["lease"]["id"].as_str().unwrap().to_owned();
        let (status, body) = self
            .call(
                Method::POST,
                &format!("/leases/{step_lease}/submit"),
                &self.agent,
                Some(json!({"result": {"text": "SECRET-RESULT"}})),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = self
            .call(
                Method::POST,
                &format!("/tasks/{child}/reject"),
                &self.human,
                Some(json!({"feedback": "SECRET-FEEDBACK"})),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        (run, claim, step_claim, child)
    }
}

fn attribute(span: &SpanData, key: &str) -> Option<String> {
    span.attributes
        .iter()
        .find(|kv| kv.key.as_str() == key)
        .map(|kv| kv.value.to_string())
}

#[tokio::test]
async fn a_run_is_one_trace_and_a_claim_answers_with_its_context() {
    let board = board(true).await;
    let (run, claim, step_claim, child) = board.whole_run().await;
    let intake = parse_traceparent(INTAKE).unwrap();
    let trace_id = format!("{:032x}", intake.trace_id());

    // The claims answer with the run's trace, which continues the intake's.
    for claim in [&claim, &step_claim] {
        assert_eq!(claim["trace"]["trace_id"], trace_id, "{claim}");
        let context = parse_traceparent(claim["trace"]["traceparent"].as_str().unwrap())
            .expect("a valid traceparent");
        assert_eq!(context.trace_id(), intake.trace_id());
    }
    // Task detail finds the run's trace from any of its tasks.
    for task in [&run, &child] {
        let (status, body) = board
            .call(
                Method::GET,
                &format!("/tasks/{task}/trace"),
                &board.human,
                None,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({"run": run, "trace_id": trace_id}));
    }

    let spans = board.spans();
    let names: Vec<&str> = spans.iter().map(|s| s.name.as_ref()).collect();
    assert_eq!(
        names,
        [
            "task.create",
            "claim",
            "heartbeat",
            "claim",
            "submit",
            "task.approve",
            "task.comment",
            "claim",
            "submit",
            "task.reject",
        ],
        "{names:?}"
    );
    // One trace.
    assert!(
        spans
            .iter()
            .all(|s| s.span_context.trace_id() == intake.trace_id())
    );
    let span_id = |traceparent: &Value| {
        parse_traceparent(traceparent.as_str().unwrap())
            .unwrap()
            .span_id()
    };
    let create = &spans[0];
    // The run's create is the trace's root on the board, below the intake.
    assert_eq!(create.parent_span_id, intake.span_id());
    let root = create.span_context.span_id();
    let run_claim = span_id(&claim["trace"]["traceparent"]);
    let step_claim_id = span_id(&step_claim["trace"]["traceparent"]);
    let parent_of = |i: usize| spans[i].parent_span_id;
    assert_eq!(spans[1].span_context.span_id(), run_claim);
    assert_eq!(parent_of(1), root);
    // The heartbeat and the submit continue their claim; the submit's
    // header from another trace was ignored.
    assert_eq!(parent_of(2), run_claim);
    assert_eq!(parent_of(4), run_claim);
    // The refused claim, the approve and the comment hang off the run.
    for i in [3, 5, 6] {
        assert_eq!(parent_of(i), root, "{}", spans[i].name);
    }
    // The child's claim joins the run's trace, its submit the claim.
    assert_eq!(spans[7].span_context.span_id(), step_claim_id);
    assert_eq!(parent_of(7), root);
    assert_eq!(parent_of(8), step_claim_id);
    assert_eq!(parent_of(9), root);
    assert_eq!(attribute(&spans[7], attr::RUN_ID), Some(run.clone()));
    assert_eq!(attribute(&spans[7], attr::TASK_ID), Some(child.clone()));

    // What the spans say: ids, types, states, rules and counts.
    assert_eq!(
        attribute(&spans[1], attr::TASK_TYPE).as_deref(),
        Some("run")
    );
    assert_eq!(
        attribute(&spans[1], attr::WORKER_ID).as_deref(),
        Some(AGENT)
    );
    assert_eq!(
        attribute(&spans[1], attr::TASK_STATE).as_deref(),
        Some("claimed")
    );
    assert_eq!(attribute(&spans[5], attr::CHILDREN).as_deref(), Some("2"));
    assert_eq!(
        attribute(&spans[3], attr::OUTCOME).as_deref(),
        Some("refused")
    );
    assert_eq!(
        attribute(&spans[3], attr::RULE).as_deref(),
        Some("invalid_state")
    );
    assert!(matches!(spans[3].status, Status::Error { .. }));
    assert_eq!(spans[1].status, Status::Unset);
}

#[tokio::test]
async fn spans_carry_no_content() {
    let board = board(true).await;
    board.whole_run().await;
    let spans = board.spans();
    assert!(!spans.is_empty());
    for span in &spans {
        let mut text = vec![span.name.to_string(), format!("{:?}", span.status)];
        for kv in &span.attributes {
            text.push(kv.key.to_string());
            text.push(kv.value.to_string());
        }
        for event in span.events.iter() {
            text.push(event.name.to_string());
        }
        for secret in SECRETS {
            for field in &text {
                assert!(
                    !field.contains(secret),
                    "span {} carries {secret:?}: {field}",
                    span.name
                );
            }
        }
        // Only the board's own attribute names.
        for kv in &span.attributes {
            assert!(kv.key.as_str().starts_with("magent."), "{}", kv.key);
        }
    }
    // The tokens the run used are not there either.
    let all: String = spans
        .iter()
        .flat_map(|s| s.attributes.iter().map(|kv| kv.value.to_string()))
        .collect();
    assert!(!all.contains(&board.agent) && !all.contains(&board.human));
}

#[tokio::test]
async fn with_tracing_off_nothing_is_kept_or_answered() {
    let board = board(false).await;
    let (run, claim, step_claim, child) = board.whole_run().await;
    assert!(claim.get("trace").is_none(), "{claim}");
    assert!(step_claim.get("trace").is_none(), "{step_claim}");
    for task in [&run, &child] {
        let (status, body) = board
            .call(
                Method::GET,
                &format!("/tasks/{task}/trace"),
                &board.human,
                None,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({"run": run, "trace_id": null}));
    }
}

#[tokio::test]
async fn a_run_with_no_caller_trace_starts_its_own_and_ids_differ_per_run() {
    let board = board(true).await;
    let mut traces = HashSet::new();
    for _ in 0..2 {
        let (status, created) = board
            .call(
                Method::POST,
                "/tasks",
                &board.human,
                Some(json!({
                    "task_type": "run",
                    "title": "t",
                    "inputs": {},
                    "source": {"system": "cli"},
                })),
                // Malformed: ignored.
                Some("not-a-traceparent"),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED);
        let run = created["task"]["id"].as_str().unwrap().to_owned();
        let (_, claim) = board
            .call(
                Method::POST,
                &format!("/tasks/{run}/claim"),
                &board.agent,
                None,
                None,
            )
            .await;
        traces.insert(claim["trace"]["trace_id"].as_str().unwrap().to_owned());
    }
    assert_eq!(traces.len(), 2);
    let spans = board.spans();
    let creates: Vec<_> = spans.iter().filter(|s| s.name == "task.create").collect();
    assert_eq!(creates.len(), 2);
    assert!(creates.iter().all(|s| s.parent_span_id == SpanId::INVALID));
}
