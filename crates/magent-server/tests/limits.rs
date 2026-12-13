//! Week 7 day 6, design decision 19: limits.
//!
//! Every limit applies and the lowest wins: a pool's `max`, its task
//! types' `claim.max_concurrent`, what its provider has room for, its daily
//! budget (`max_worker_hours_per_day`) and the board's `--max-scaled`.
//! Demand names the one that binds; the scaler's capacity report records
//! `pool_capped` once when one starts binding and `pool_uncapped` once when
//! none does. The board itself refuses a claim past a type's limit and a
//! slot start past the budget or the ceiling.

mod common;

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::repo;
use http_body_util::BodyExt;
use magent_server::{App, Config, FakeClock, router};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

const CLASSIFY: &str = "classify-task";

const CLASSIFIERS: &str = "\
pool: classifiers
provider: fake
worker:
  kind: agent
  owner: gautier
  capabilities: [classify-task]
  labels: { net: internal }
scale:
  max: 3
";

/// A pool with a budget of one worker-hour a day. Its extra label makes it
/// the second choice for the classifiers' work.
const METERED: &str = "\
pool: metered
provider: fake
worker:
  kind: agent
  owner: gautier
  capabilities: [classify-task]
  labels: { net: internal, meter: \"true\" }
scale:
  max: 2
  max_worker_hours_per_day: 1
";

struct Board {
    router: Router,
    app: App,
    clock: Arc<FakeClock>,
    admin: String,
    gautier: String,
    scaler: String,
    _dir: TempDir,
}

fn config(dir: &Path) -> Config {
    Config {
        database: dir.join("board.sqlite"),
        data_dir: dir.join("board.data"),
        admins: vec!["gautier".to_owned()],
        policies: repo("policies"),
        pools: Some(dir.join("pools")),
    }
}

async fn board(max_scaled: Option<u32>) -> Board {
    let dir = tempfile::tempdir().unwrap();
    let pools = dir.path().join("pools");
    std::fs::create_dir_all(&pools).unwrap();
    std::fs::write(pools.join("classifiers.yaml"), CLASSIFIERS).unwrap();
    std::fs::write(pools.join("metered.yaml"), METERED).unwrap();
    // 03:20 UTC, so an hour later is still the same day.
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let app = App::open(&config(dir.path()), clock.clone())
        .await
        .unwrap()
        .with_max_scaled(max_scaled);
    let admin = app.bootstrap_admin().await.unwrap().unwrap();
    let mut board = Board {
        router: router(app.clone()),
        app,
        clock,
        admin,
        gautier: String::new(),
        scaler: String::new(),
        _dir: dir,
    };
    board.gautier = board.register("gautier", "human", &[], json!({})).await;
    board.scaler = board
        .register("scaler", "scaler", &["classifiers", "metered"], json!({}))
        .await;
    board
}

impl Board {
    async fn call(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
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
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, json)
    }

    async fn get(&self, uri: &str, token: &str) -> (StatusCode, Value) {
        self.call(Method::GET, uri, Some(token), None).await
    }

    async fn post(&self, uri: &str, token: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, uri, Some(token), Some(body)).await
    }

    async fn register(&self, id: &str, kind: &str, can: &[&str], labels: Value) -> String {
        let record = json!({
            "id": id, "kind": kind, "owner": "gautier", "capabilities": can,
            "version": "0.1.0", "labels": labels,
        });
        let (status, body) = self.post("/workers", &self.admin, record).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["token"].as_str().unwrap().to_owned()
    }

    async fn agent(&self, id: &str) -> String {
        self.register(id, "agent", &[CLASSIFY], json!({ "net": "internal" }))
            .await
    }

    async fn classify(&self) -> String {
        let task = json!({
            "task_type": CLASSIFY,
            "title": "Which type is this step?",
            "inputs": {"title": "Draft notes", "candidates": [{"type": "chore"}]},
            "source": {"system": "cli"},
            "requires": ["net=internal"],
        });
        let (status, body) = self.post("/tasks", &self.gautier, task).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["task"]["id"].as_str().unwrap().to_owned()
    }

    async fn claim_next(&self, token: &str) -> (StatusCode, Value) {
        self.post("/tasks/claim", token, json!({ "task_type": CLASSIFY }))
            .await
    }

    async fn set_max(&self, token: &str, max: Value) -> (StatusCode, Value) {
        self.post(
            &format!("/policies/{CLASSIFY}/max-concurrent"),
            token,
            json!({ "max": max, "reason": "the model's API allows one call at a time" }),
        )
        .await
    }

    async fn pool_demand(&self, pool: &str) -> Value {
        let (status, demand) = self.get("/demand", &self.admin).await;
        assert_eq!(status, StatusCode::OK, "{demand}");
        demand["pools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["pool"] == pool)
            .cloned()
            .unwrap()
    }

    async fn report(&self, pool: &str, running: u32, fits: u32) -> (StatusCode, Value) {
        self.post(
            &format!("/pools/{pool}/capacity"),
            &self.scaler,
            json!({ "running": running, "fits": fits }),
        )
        .await
    }

    async fn start(&self, token: &str, pool: &str, slot: u32) -> (StatusCode, Value) {
        let uri = format!("/pools/{pool}/slots/{slot}/start");
        self.call(Method::POST, &uri, Some(token), None).await
    }

    async fn pool(&self, pool: &str) -> Value {
        let (status, body) = self.get(&format!("/pools/{pool}"), &self.admin).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn assert_projection_exact(&self) {
        let diff = self.app.store().check_projection().await.unwrap();
        assert!(diff.is_empty(), "projection differs from the log: {diff:?}");
    }
}

fn kinds(events: &Value) -> Vec<&str> {
    events
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"]["type"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_type_with_max_concurrent_hands_out_no_more_claims_than_it_allows() {
    let board = board(None).await;
    let first = board.agent("first").await;
    let second = board.agent("second").await;

    // Only an admin person sets the limit, and each change says why.
    let (status, refused) = board.set_max(&first, json!(1)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    let (status, refused) = board.set_max(&board.gautier, json!(0)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, set) = board.set_max(&board.gautier, json!(1)).await;
    assert_eq!(status, StatusCode::OK, "{set}");
    assert_eq!(set["policy"]["policy"]["claim"]["max_concurrent"], 1);
    let event = &set["events"][0];
    assert_eq!(event["kind"]["type"], "max_concurrent_changed");
    assert_eq!(event["kind"]["to"], 1);
    assert!(event["kind"].get("from").is_none(), "{event}");
    assert_eq!(event["kind"]["channel"], "cli");
    let (status, same) = board.set_max(&board.gautier, json!(1)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "nothing to change: {same}");

    let one = board.classify().await;
    let two = board.classify().await;
    let (status, claimed) = board.claim_next(&first).await;
    assert_eq!(status, StatusCode::CREATED, "{claimed}");
    assert_eq!(claimed["task"]["id"], one);
    let lease = claimed["lease"]["id"].as_str().unwrap().to_owned();

    // The next claim of the type finds nothing to hand out, and a claim of
    // the other task by its id is refused, whoever asks.
    let (status, nothing) = board.claim_next(&second).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{nothing}");
    let (status, refused) = board
        .post(&format!("/tasks/{two}/claim"), &second, json!({}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["rule"], "claim.max_concurrent");

    // Demand counts only what may be claimed: the pool's limit from the
    // type is 0 more instances' worth of work, so it holds the pool at min.
    let share = board.pool_demand("classifiers").await;
    assert_eq!(share["queued"], 1);
    assert_eq!(share["asked"], 1);
    assert_eq!(share["limits"]["max_concurrent"], 0);
    assert_eq!(share["size"], 0);
    assert_eq!(share["capped_by"], "max_concurrent");

    // Once the first claim ends, the second goes through.
    let (status, released) = board
        .post(&format!("/leases/{lease}/release"), &first, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK, "{released}");
    let (status, claimed) = board.claim_next(&second).await;
    assert_eq!(status, StatusCode::CREATED, "{claimed}");

    // Taking the limit away is an event too, and the policy holds none.
    let (status, cleared) = board.set_max(&board.gautier, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["events"][0]["kind"]["from"], 1);
    assert!(cleared["events"][0]["kind"].get("to").is_none());
    assert!(
        cleared["policy"]["policy"]["claim"]
            .get("max_concurrent")
            .is_none()
    );
    let (status, claimed) = board.claim_next(&first).await;
    assert_eq!(status, StatusCode::CREATED, "{claimed}");
    board.assert_projection_exact().await;
}

#[tokio::test]
async fn demand_names_the_binding_limit_and_the_report_records_it_once() {
    let board = board(None).await;
    for _ in 0..3 {
        board.classify().await;
    }
    let share = board.pool_demand("classifiers").await;
    assert_eq!(share["asked"], 3);
    assert_eq!(share["size"], 3);
    assert_eq!(share["running"], 0);
    assert_eq!(share["limits"], json!({ "max": 3 }));
    assert!(share.get("capped_by").is_none(), "{share}");

    // The provider has room for one: the provider binds, and the report
    // records it once.
    let (status, reply) = board.report("classifiers", 0, 1).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["demand"]["size"], 1);
    assert_eq!(reply["demand"]["capped_by"], "provider");
    assert_eq!(reply["demand"]["capacity"]["fits"], 1);
    assert_eq!(kinds(&reply["events"]), ["pool_capped"]);
    let capped = &reply["events"][0];
    assert_eq!(
        capped["kind"],
        json!({ "type": "pool_capped", "limit": "provider", "asked": 3, "size": 1 })
    );
    assert!(capped["version"].is_null(), "a record takes no version");
    let (status, again) = board.report("classifiers", 0, 1).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(kinds(&again["events"]), Vec::<&str>::new());
    assert_eq!(
        board.pool_demand("classifiers").await["capped_by"],
        "provider"
    );

    // A lower limit takes over: a new pool_capped names it.
    let (status, _) = board.set_max(&board.gautier, json!(2)).await;
    assert_eq!(status, StatusCode::OK);
    let (_, reply) = board.report("classifiers", 0, 1).await;
    assert_eq!(
        kinds(&reply["events"]),
        Vec::<&str>::new(),
        "provider 1 < type 2"
    );
    let (_, reply) = board.report("classifiers", 0, 3).await;
    assert_eq!(reply["demand"]["capped_by"], "max_concurrent");
    assert_eq!(reply["demand"]["size"], 2);
    assert_eq!(kinds(&reply["events"]), ["pool_capped"]);

    // Room enough and no type limit: uncapped, once.
    board.set_max(&board.gautier, Value::Null).await;
    let (_, reply) = board.report("classifiers", 0, 3).await;
    assert!(reply["demand"].get("capped_by").is_none(), "{reply}");
    assert_eq!(
        reply["events"][0]["kind"],
        json!({ "type": "pool_uncapped", "limit": "max_concurrent" })
    );
    let (_, reply) = board.report("classifiers", 0, 3).await;
    assert_eq!(kinds(&reply["events"]), Vec::<&str>::new());

    // A stale report stops counting.
    board.report("classifiers", 0, 0).await;
    assert_eq!(board.pool_demand("classifiers").await["size"], 0);
    board.clock.advance(Duration::minutes(3));
    let share = board.pool_demand("classifiers").await;
    assert!(share["limits"].get("provider").is_none(), "{share}");
    assert_eq!(share["size"], 3);

    // The records change no pool: its revision is the seed's.
    let pool = board.pool("classifiers").await;
    assert_eq!(pool["revision"], 1);
    let events = kinds(&pool["events"]);
    assert_eq!(
        events,
        [
            "pool_created",
            "pool_capped",
            "pool_capped",
            "pool_uncapped",
            "pool_capped"
        ]
    );

    // Only the pool's scaler reports.
    let other = board
        .register("other", "scaler", &["metered"], json!({}))
        .await;
    let (status, refused) = board
        .post(
            "/pools/classifiers/capacity",
            &other,
            json!({ "running": 0, "fits": 9 }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error"]["rule"], "pool.not_scaler");
    board.assert_projection_exact().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_overlapping_reports_record_a_change_once() {
    let board = board(None).await;
    for _ in 0..3 {
        board.classify().await;
    }
    for round in 0..5 {
        // Two reports at once, from the scaler and from an admin: only one
        // records the change, whichever binds after it.
        let fits = if round % 2 == 0 { 1 } else { 3 };
        let (one, two) = tokio::join!(
            board.report("classifiers", 0, fits),
            board.post(
                "/pools/classifiers/capacity",
                &board.admin,
                json!({ "running": 0, "fits": fits }),
            ),
        );
        assert_eq!(one.0, StatusCode::OK, "{}", one.1);
        assert_eq!(two.0, StatusCode::OK, "{}", two.1);
        let (first, second) = (kinds(&one.1["events"]), kinds(&two.1["events"]));
        let recorded = first.len() + second.len();
        assert_eq!(recorded, 1, "round {round}: {} {}", one.1, two.1);
    }
    let pool = board.pool("classifiers").await;
    assert_eq!(
        kinds(&pool["events"]),
        [
            "pool_created",
            "pool_capped",
            "pool_uncapped",
            "pool_capped",
            "pool_uncapped",
            "pool_capped"
        ]
    );
    board.assert_projection_exact().await;
}

#[tokio::test]
async fn the_board_ceiling_refuses_a_start_past_it() {
    let board = board(Some(1)).await;
    let (status, started) = board.start(&board.scaler, "classifiers", 1).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    // Starting the same slot again adds nothing, so it may.
    let (status, again) = board.start(&board.scaler, "classifiers", 1).await;
    assert_eq!(status, StatusCode::CREATED, "{again}");
    // Any other slot, in any pool, would pass the ceiling.
    for (pool, slot) in [("classifiers", 2), ("metered", 1)] {
        let (status, refused) = board.start(&board.scaler, pool, slot).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["error"]["rule"], "pool.capped");
    }
    board.classify().await;
    board.classify().await;
    let share = board.pool_demand("classifiers").await;
    assert_eq!(share["running"], 1);
    assert_eq!(share["limits"]["board"], 1);
    assert_eq!(share["capped_by"], "board");
    let metered = board.pool_demand("metered").await;
    assert_eq!(metered["limits"]["board"], 0);
    board.assert_projection_exact().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_racing_starts_never_pass_the_ceiling_together() {
    let board = board(Some(2)).await;
    let (status, started) = board.start(&board.scaler, "classifiers", 1).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    for round in 0..5 {
        // One worker runs and the ceiling is 2: of two new slots started
        // at once, from two pools, only one gets in.
        let start = |uri: &'static str| {
            let router = board.router.clone();
            let request = Request::builder()
                .method(Method::POST)
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {}", board.scaler))
                .body(Body::empty())
                .unwrap();
            tokio::spawn(async move {
                let response = router.oneshot(request).await.unwrap();
                let status = response.status();
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            })
        };
        let one = start("/pools/classifiers/slots/2/start");
        let two = start("/pools/metered/slots/1/start");
        let (one, two) = (one.await.unwrap(), two.await.unwrap());
        let won = [&one, &two]
            .iter()
            .filter(|(status, _)| *status == StatusCode::CREATED)
            .count();
        assert_eq!(won, 1, "round {round}: {one:?} {two:?}");
        for (status, body) in [&one, &two] {
            assert!(
                *status == StatusCode::CREATED || body["error"]["rule"] == "pool.capped",
                "{status} {body}"
            );
        }
        // Stop whichever got in, for the next round.
        let (pool, slot) = if one.0 == StatusCode::CREATED {
            ("classifiers", 2)
        } else {
            ("metered", 1)
        };
        let (status, stopped) = board
            .post(
                &format!("/pools/{pool}/slots/{slot}/stop"),
                &board.scaler,
                json!({ "reason": "next round" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{stopped}");
    }
    board.assert_projection_exact().await;
}

#[tokio::test]
async fn a_spent_budget_refuses_a_start_until_the_next_day() {
    let board = board(None).await;
    let (status, started) = board.start(&board.scaler, "metered", 1).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let share = board.pool_demand("metered").await;
    assert_eq!(share["budget"]["hours_per_day"], 1.0);
    assert_eq!(share["budget"]["used_hours"], 0.0);
    assert!(share["limits"].get("budget").is_none(), "{share}");

    // Half an hour in, half the budget is used.
    board.clock.advance(Duration::minutes(30));
    let used = board.pool_demand("metered").await["budget"]["used_hours"]
        .as_f64()
        .unwrap();
    assert!((used - 0.5).abs() < 1e-9, "{used}");

    // An hour in, it is spent: no new instance starts today, and the pool
    // is held at 0, so the scaler stops its idle instance.
    board.clock.advance(Duration::minutes(31));
    let (status, refused) = board.start(&board.scaler, "metered", 2).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["rule"], "pool.capped");
    let share = board.pool_demand("metered").await;
    assert_eq!(share["limits"]["budget"], 0);
    assert_eq!(share["size"], 0);
    let (status, stopped) = board
        .post(
            "/pools/metered/slots/1/stop",
            &board.scaler,
            json!({ "reason": "its budget is spent" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{stopped}");

    // A new day, a new budget.
    board.clock.advance(Duration::days(1));
    let share = board.pool_demand("metered").await;
    assert_eq!(share["budget"]["used_hours"], 0.0);
    let (status, started) = board.start(&board.scaler, "metered", 2).await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    board.assert_projection_exact().await;
}

#[tokio::test]
async fn two_racing_claims_never_pass_the_limit_together() {
    let board = board(None).await;
    let (status, _) = board.set_max(&board.gautier, json!(1)).await;
    assert_eq!(status, StatusCode::OK);
    for round in 0..5 {
        let a = board.agent(&format!("a-{round}")).await;
        let b = board.agent(&format!("b-{round}")).await;
        board.classify().await;
        board.classify().await;
        let (one, two) = tokio::join!(board.claim_next(&a), board.claim_next(&b));
        let won = [&one, &two]
            .iter()
            .filter(|(status, _)| *status == StatusCode::CREATED)
            .count();
        assert_eq!(won, 1, "{one:?} {two:?}");
        for (status, body) in [&one, &two] {
            assert!(
                *status == StatusCode::CREATED
                    || *status == StatusCode::NO_CONTENT
                    || body["error"]["rule"] == "claim.max_concurrent",
                "{status} {body}"
            );
        }
        // Free the claim for the next round.
        let lease = [&one, &two]
            .iter()
            .find(|(status, _)| *status == StatusCode::CREATED)
            .map(|(_, body)| body["lease"]["id"].as_str().unwrap().to_owned())
            .unwrap();
        let holder = if one.0 == StatusCode::CREATED { &a } else { &b };
        let (status, _) = board
            .post(&format!("/leases/{lease}/release"), holder, json!({}))
            .await;
        assert_eq!(status, StatusCode::OK);
    }
    board.assert_projection_exact().await;
}
