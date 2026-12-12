//! Week 6, design decision 17: a worker on another machine joins with a
//! one-time code, and the board slows down guessers.
//!
//! The admin invites a worker and gets a code, never a token; the join
//! trades the code for the token once. A used, replaced or expired code is
//! refused alike. `POST /join` allows 5 tries a minute per address, and an
//! address that sends 5 unknown tokens in a minute is answered 429 until
//! the minute is up. `GET /workers/{id}/tasks` folds a worker's claims from
//! the event log.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use common::{AGENT, HUMAN, TYPE, Tokens, register_workers, repo};
use http_body_util::BodyExt;
use magent_server::{App, Cidr, Config, FakeClock, JOIN_CODE_PREFIX, router};
use serde_json::{Value, json};
use sqlx::{Connection, SqliteConnection};
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

struct Api {
    router: Router,
    app: App,
    clock: Arc<FakeClock>,
    admin: String,
    tokens: Tokens,
    dir: TempDir,
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

/// Who a request comes from: a TCP peer, and what it says it forwards.
#[derive(Clone, Copy)]
struct From<'a> {
    peer: Option<&'a str>,
    forwarded_for: Option<&'a str>,
}

const NOWHERE: From<'static> = From {
    peer: None,
    forwarded_for: None,
};

fn peer(addr: &str) -> From<'_> {
    From {
        peer: Some(addr),
        forwarded_for: None,
    }
}

async fn api_with(configure: impl FnOnce(App) -> App) -> Api {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(
        OffsetDateTime::from_unix_timestamp(1_796_700_000).unwrap(),
    ));
    let config = Config {
        database: dir.path().join("board.sqlite"),
        data_dir: dir.path().join("board.data"),
        admins: Vec::new(),
        policies: repo("policies"),
        pools: None,
    };
    let app = configure(App::open(&config, clock.clone()).await.unwrap());
    let admin = app.bootstrap_admin().await.unwrap().unwrap();
    let tokens = register_workers(&app).await;
    Api {
        router: router(app.clone()),
        app,
        clock,
        admin,
        tokens,
        dir,
    }
}

async fn api() -> Api {
    api_with(|app| app).await
}

impl Api {
    async fn call(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
        from: From<'_>,
    ) -> Answer {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if let Some(xff) = from.forwarded_for {
            request = request.header("X-Forwarded-For", xff);
        }
        let body = body.map_or_else(Body::empty, |json| Body::from(json.to_string()));
        let mut request = request.body(body).unwrap();
        if let Some(addr) = from.peer {
            let addr: SocketAddr = addr.parse().unwrap();
            request.extensions_mut().insert(ConnectInfo(addr));
        }
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        Answer {
            status,
            headers,
            body,
        }
    }

    async fn invite(&self, id: &str, body: Option<Value>) -> Answer {
        let uri = format!("/workers/{id}/invite");
        self.call(Method::POST, &uri, Some(&self.admin), body, NOWHERE)
            .await
    }

    async fn join(&self, code: &str, from: From<'_>) -> Answer {
        self.call(
            Method::POST,
            "/join",
            None,
            Some(json!({ "code": code })),
            from,
        )
        .await
    }

    async fn inbox(&self, token: &str, from: From<'_>) -> StatusCode {
        self.call(Method::GET, "/inbox", Some(token), None, from)
            .await
            .status
    }

    async fn db(&self) -> SqliteConnection {
        let url = format!(
            "sqlite://{}",
            self.dir.path().join("board.sqlite").display()
        );
        SqliteConnection::connect(&url).await.unwrap()
    }
}

fn laptop() -> Value {
    json!({
        "kind": "agent",
        "owner": HUMAN,
        "capabilities": [TYPE],
        "labels": { "os": "linux" },
        "version": "0.2.0",
    })
}

#[tokio::test]
async fn an_invite_gives_a_code_and_the_join_trades_it_for_a_token_once() {
    let api = api().await;
    let invite = api.invite("laptop-agent", Some(laptop())).await;
    assert_eq!(invite.status, StatusCode::CREATED, "{}", invite.body);
    let code = invite.body["code"].as_str().unwrap().to_owned();
    assert!(code.starts_with(JOIN_CODE_PREFIX));
    assert!(
        invite.body.get("token").is_none(),
        "an invite shows no token"
    );
    assert_eq!(invite.body["worker"]["id"], "laptop-agent");
    assert_eq!(invite.body["worker"]["version"], "0.2.0");
    assert_eq!(invite.body["worker"]["labels"], json!({ "os": "linux" }));
    assert_eq!(invite.headers[header::CACHE_CONTROL], "no-store");
    let expires = OffsetDateTime::parse(
        invite.body["expires_at"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    assert_eq!(expires - api.app.now(), Duration::minutes(15));

    let joined = api.join(&code, peer("192.0.2.10:50000")).await;
    assert_eq!(joined.status, StatusCode::CREATED, "{}", joined.body);
    let token = joined.body["token"].as_str().unwrap();
    assert_eq!(joined.body["worker"]["id"], "laptop-agent");
    assert_eq!(api.inbox(token, NOWHERE).await, StatusCode::OK);

    // The code worked once and is gone.
    let again = api.join(&code, peer("192.0.2.10:50000")).await;
    assert_eq!(again.status, StatusCode::UNAUTHORIZED);
    assert_eq!(again.body["error"]["rule"], "join.invalid_code");
    assert_eq!(api.app.store().join_code_count().await.unwrap(), 0);

    // The join is the worker's token rotation, recorded as the worker's.
    let show = api
        .call(
            Method::GET,
            "/workers/laptop-agent",
            Some(&api.admin),
            None,
            NOWHERE,
        )
        .await;
    let events = show.body["events"].as_array().unwrap();
    let kinds: Vec<&str> = events
        .iter()
        .map(|e| e["kind"]["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "worker_registered",
            "worker_token_rotated",
            "worker_token_rotated"
        ]
    );
    assert_eq!(events[2]["actor"]["worker"], "laptop-agent");
}

#[tokio::test]
async fn an_existing_worker_is_invited_without_a_body_and_its_old_token_ends_on_join() {
    let api = api().await;
    let invite = api.invite(AGENT, None).await;
    assert_eq!(invite.status, StatusCode::CREATED, "{}", invite.body);
    // Until the join, the worker keeps working with its token.
    assert_eq!(api.inbox(&api.tokens.agent, NOWHERE).await, StatusCode::OK);
    let code = invite.body["code"].as_str().unwrap();
    let joined = api.join(code, NOWHERE).await;
    assert_eq!(joined.status, StatusCode::CREATED);
    assert_eq!(
        api.inbox(&api.tokens.agent, NOWHERE).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn an_expired_or_replaced_code_is_refused_like_an_unknown_one() {
    let api = api().await;
    let first = api.invite(AGENT, None).await.body["code"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = api.invite(AGENT, None).await.body["code"]
        .as_str()
        .unwrap()
        .to_owned();
    // The newer invite replaced the first code.
    let replaced = api.join(&first, NOWHERE).await;
    assert_eq!(replaced.status, StatusCode::UNAUTHORIZED);
    assert_eq!(replaced.body["error"]["rule"], "join.invalid_code");

    api.clock.advance(Duration::minutes(15));
    let expired = api.join(&second, NOWHERE).await;
    assert_eq!(expired.status, StatusCode::UNAUTHORIZED);
    assert_eq!(expired.body, replaced.body, "the same answer tells nothing");

    let made_up = api
        .join(&format!("{JOIN_CODE_PREFIX}{}", "0".repeat(64)), NOWHERE)
        .await;
    assert_eq!(made_up.body, replaced.body);
    let not_a_code = api.join("mgt_not-a-join-code", NOWHERE).await;
    assert_eq!(not_a_code.body, replaced.body);
}

#[tokio::test]
async fn only_the_admin_invites_and_only_an_active_worker() {
    let api = api().await;
    for token in [&api.tokens.agent, &api.tokens.human, &api.tokens.connector] {
        let answer = api
            .call(
                Method::POST,
                "/workers/x/invite",
                Some(token),
                Some(laptop()),
                NOWHERE,
            )
            .await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
        assert_eq!(answer.body["error"]["rule"], "scope");
    }
    assert!(api.app.store().worker(&"x".into()).await.unwrap().is_none());

    let unknown = api.invite("nobody", None).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    let exists = api.invite(AGENT, Some(laptop())).await;
    assert_eq!(exists.status, StatusCode::CONFLICT);
    assert_eq!(exists.body["error"]["rule"], "already_exists");
    let bad = api.invite("bad%21id", Some(laptop())).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.body);

    let disable = format!("/workers/{AGENT}/disable");
    api.call(Method::POST, &disable, Some(&api.admin), None, NOWHERE)
        .await;
    let disabled = api.invite(AGENT, None).await;
    assert_eq!(disabled.status, StatusCode::CONFLICT);
    assert_eq!(disabled.body["error"]["rule"], "invalid_state");
}

#[tokio::test]
async fn a_worker_disabled_after_its_invite_cannot_join() {
    let api = api().await;
    let code = api.invite(AGENT, None).await.body["code"]
        .as_str()
        .unwrap()
        .to_owned();
    let disable = format!("/workers/{AGENT}/disable");
    api.call(Method::POST, &disable, Some(&api.admin), None, NOWHERE)
        .await;
    let joined = api.join(&code, NOWHERE).await;
    assert_eq!(joined.status, StatusCode::CONFLICT, "{}", joined.body);
    assert!(joined.body.get("token").is_none());
    assert_eq!(
        api.join(&code, NOWHERE).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_board_keeps_only_a_hash_of_each_join_code() {
    let api = api().await;
    let code = api.invite(AGENT, None).await.body["code"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut db = api.db().await;
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT hash, worker_id FROM join_codes")
        .fetch_all(&mut db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, magent_server::hash_token(&code));
    assert_eq!(rows[0].1, AGENT);
    let dump: Vec<String> = sqlx::query_scalar("SELECT payload FROM events")
        .fetch_all(&mut db)
        .await
        .unwrap();
    assert!(dump.iter().all(|p| !p.contains(&code)));
}

#[tokio::test]
async fn join_allows_five_tries_a_minute_per_address() {
    let api = api().await;
    let code = api.invite(AGENT, None).await.body["code"]
        .as_str()
        .unwrap()
        .to_owned();
    let guesser = peer("203.0.113.5:40000");
    for n in 0..5 {
        let guess = format!("{JOIN_CODE_PREFIX}{n:064}");
        assert_eq!(
            api.join(&guess, guesser).await.status,
            StatusCode::UNAUTHORIZED
        );
    }
    // The sixth try is refused before the code is even looked at, right
    // code or not.
    let limited = api.join(&code, guesser).await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.body["error"]["rule"], "rate_limited");
    assert_eq!(limited.headers[header::RETRY_AFTER], "60");
    // Another address is not slowed down by it.
    let other = api.join(&code, peer("198.51.100.20:40000")).await;
    assert_eq!(other.status, StatusCode::CREATED, "{}", other.body);

    // A minute later the guesser may try again.
    api.clock.advance(Duration::seconds(30));
    let still = api.join("x", guesser).await;
    assert_eq!(still.headers[header::RETRY_AFTER], "30");
    api.clock.advance(Duration::seconds(30));
    assert_eq!(
        api.join("x", guesser).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn failed_tokens_slow_an_address_down() {
    let api = api().await;
    let guesser = peer("203.0.113.5:40000");
    let elsewhere = peer("198.51.100.20:40000");
    for n in 0..5 {
        let guess = format!("mgt_{n:064}");
        assert_eq!(api.inbox(&guess, guesser).await, StatusCode::UNAUTHORIZED);
    }
    // Now even a good token from that address waits, and says how long.
    let limited = api
        .call(
            Method::GET,
            "/inbox",
            Some(&api.tokens.human),
            None,
            guesser,
        )
        .await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.headers[header::RETRY_AFTER], "60");
    // So does a sign-in, so the sign-in page is no way around it.
    let sign_in = api
        .router
        .clone()
        .oneshot({
            let mut r = Request::post("/session")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"token": api.tokens.human}).to_string()))
                .unwrap();
            r.extensions_mut().insert(ConnectInfo(
                "203.0.113.5:40001".parse::<SocketAddr>().unwrap(),
            ));
            r
        })
        .await
        .unwrap();
    assert_eq!(sign_in.status(), StatusCode::TOO_MANY_REQUESTS);
    // Others are not, and neither is loopback, where local workers run.
    assert_eq!(
        api.inbox(&api.tokens.human, elsewhere).await,
        StatusCode::OK
    );
    for _ in 0..10 {
        api.inbox("mgt_wrong", peer("127.0.0.1:1")).await;
    }
    assert_eq!(
        api.inbox(&api.tokens.human, peer("127.0.0.1:1")).await,
        StatusCode::OK
    );
    // A request without a token is not slowed down: it guesses nothing.
    assert_eq!(
        api.call(Method::GET, "/health", None, None, guesser)
            .await
            .status,
        StatusCode::OK
    );

    api.clock.advance(Duration::minutes(1));
    assert_eq!(api.inbox(&api.tokens.human, guesser).await, StatusCode::OK);
}

#[tokio::test]
async fn failed_sign_ins_count_against_the_address() {
    let api = api().await;
    let sign_in = |token: String| {
        let router = api.router.clone();
        async move {
            let mut r = Request::post("/session")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "token": token }).to_string()))
                .unwrap();
            r.extensions_mut()
                .insert(ConnectInfo("203.0.113.9:1".parse::<SocketAddr>().unwrap()));
            router.oneshot(r).await.unwrap().status()
        }
    };
    for n in 0..5 {
        assert_eq!(
            sign_in(format!("mgt_{n:064}")).await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        sign_in(api.tokens.human.clone()).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        api.inbox(&api.tokens.human, peer("203.0.113.9:2")).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn a_trusted_proxy_names_the_client_and_nobody_else_does() {
    let proxy: Cidr = "172.16.0.0/12".parse().unwrap();
    let api = api_with(|app| app.with_trusted_proxies(vec![proxy])).await;
    let through_proxy = |client: &'static str| From {
        peer: Some("172.18.0.3:55000"),
        forwarded_for: Some(client),
    };
    // Behind the proxy, each client has its own window: a guesser...
    for n in 0..5 {
        let guess = format!("mgt_{n:064}");
        api.inbox(&guess, through_proxy("203.0.113.5")).await;
    }
    assert_eq!(
        api.inbox(&api.tokens.human, through_proxy("203.0.113.5"))
            .await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // ...does not lock out everyone else behind the same proxy, and a
    // client cannot pick its address by sending one before the proxy's.
    assert_eq!(
        api.inbox(&api.tokens.human, through_proxy("198.51.100.1"))
            .await,
        StatusCode::OK
    );
    assert_eq!(
        api.inbox(
            &api.tokens.human,
            through_proxy("198.51.100.1, 203.0.113.5")
        )
        .await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // A peer that is not the proxy is keyed by its own address, whatever
    // it forwards: naming the blocked client changes nothing for it.
    let spoofer = From {
        peer: Some("192.0.2.99:1"),
        forwarded_for: Some("203.0.113.5"),
    };
    assert_eq!(api.inbox(&api.tokens.human, spoofer).await, StatusCode::OK);
    for n in 0..5 {
        let guess = format!("mgt_{n:064}");
        api.inbox(&guess, spoofer).await;
    }
    assert_eq!(
        api.inbox(&api.tokens.human, peer("192.0.2.99:2")).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn only_a_trusted_proxy_says_a_worker_came_over_tls() {
    let proxy: Cidr = "172.16.0.0/12".parse().unwrap();
    let api = api_with(|app| app.with_trusted_proxies(vec![proxy])).await;
    let seen_over_tls = |peer: &'static str| {
        let api = &api;
        async move {
            let mut request = Request::get("/inbox")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", api.tokens.agent),
                )
                .header("X-Forwarded-Proto", "https")
                .body(Body::empty())
                .unwrap();
            let addr: SocketAddr = peer.parse().unwrap();
            request.extensions_mut().insert(ConnectInfo(addr));
            let response = api.router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let one = api
                .call(
                    Method::GET,
                    &format!("/workers/{AGENT}"),
                    Some(&api.admin),
                    None,
                    NOWHERE,
                )
                .await;
            one.body["seen"]["tls"].clone()
        }
    };
    // A client that says https itself, over plain HTTP, is not believed...
    assert_eq!(seen_over_tls("192.0.2.99:1").await, false);
    // ...the board's proxy is.
    assert_eq!(seen_over_tls("172.18.0.3:55000").await, true);
}

#[tokio::test]
async fn the_tls_root_is_served_and_fingerprinted_in_invites() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.crt");
    let without = api().await;
    let none = without
        .call(Method::GET, "/tls/root.pem", None, None, NOWHERE)
        .await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);
    assert!(
        without
            .invite(AGENT, None)
            .await
            .body
            .get("ca_fingerprint")
            .is_none()
    );

    let path = root.clone();
    let api = api_with(move |app| app.with_tls_root(Some(path))).await;
    // The proxy may create its root after the board starts.
    assert_eq!(
        api.call(Method::GET, "/tls/root.pem", None, None, NOWHERE)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    std::fs::write(&root, TEST_ROOT).unwrap();
    let served = api
        .router
        .clone()
        .oneshot(Request::get("/tls/root.pem").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(served.status(), StatusCode::OK);
    let bytes = served.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], TEST_ROOT.as_bytes());
    let invite = api.invite(AGENT, None).await;
    let fingerprint = invite.body["ca_fingerprint"].as_str().unwrap();
    assert_eq!(
        Some(fingerprint.to_owned()),
        magent_server::pem_fingerprint(TEST_ROOT.as_bytes())
    );
    assert_eq!(fingerprint.len(), 64);
}

/// Any self-signed certificate will do: only its bytes are fingerprinted.
const TEST_ROOT: &str = "-----BEGIN CERTIFICATE-----
MIIBeTCCAR+gAwIBAgIUZo2mYcoqZibKVyGWx1HqMSxZlXMwCgYIKoZIzj0EAwIw
EjEQMA4GA1UEAwwHdGVzdCBjYTAeFw0yNjEyMTExMzA1NTRaFw0zNjEyMDgxMzA1
NTRaMBIxEDAOBgNVBAMMB3Rlc3QgY2EwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNC
AARVJXqj+ITdzJOT+RMzHdYvDZbFKZ1TmUygE0VGbNCJqKqrlZtsfxwWaVco6nM4
dGVlRNBXPDVbbKZeyX9c52afo1MwUTAdBgNVHQ4EFgQUYBl+XdpeyEzNC6uGu00k
boewFaswHwYDVR0jBBgwFoAUYBl+XdpeyEzNC6uGu00kboewFaswDwYDVR0TAQH/
BAUwAwEB/zAKBggqhkjOPQQDAgNIADBFAiB+QcxxAVa/PgpQSitVo7FdhtwQNne/
PO+r8sPJBhxdtAIhAMoui61z9OscVdonFPc44gvHiSYjaPiak0kdK6USVP/L
-----END CERTIFICATE-----
";

#[tokio::test]
async fn worker_tasks_lists_its_claims_now_and_before_with_their_outcome() {
    let api = api().await;
    let human = api.tokens.human.clone();
    let agent = api.tokens.agent.clone();
    let create = |title: &'static str| {
        let api = &api;
        let human = human.clone();
        async move {
            let task = api
                .call(
                    Method::POST,
                    "/tasks",
                    Some(&human),
                    Some(json!({
                        "task_type": TYPE,
                        "title": title,
                        "inputs": {"range": "v1.0..v1.1"},
                        "source": {"system": "cli"},
                    })),
                    NOWHERE,
                )
                .await;
            assert_eq!(task.status, StatusCode::CREATED, "{}", task.body);
            task.body["task"]["id"].as_str().unwrap().to_owned()
        }
    };
    let claim = |id: String| {
        let api = &api;
        let agent = agent.clone();
        async move {
            let claimed = api
                .call(
                    Method::POST,
                    &format!("/tasks/{id}/claim"),
                    Some(&agent),
                    None,
                    NOWHERE,
                )
                .await;
            assert_eq!(claimed.status, StatusCode::CREATED, "{}", claimed.body);
            claimed.body["lease"]["id"].as_str().unwrap().to_owned()
        }
    };
    let post = |uri: String, token: String, body: Option<Value>| {
        let api = &api;
        async move {
            let answer = api
                .call(Method::POST, &uri, Some(&token), body, NOWHERE)
                .await;
            assert!(answer.status.is_success(), "{uri}: {}", answer.body);
        }
    };
    let result = json!({"result": {"markdown": "# v1.1"}});

    // Approved: claimed, submitted, approved.
    let approved = create("approved one").await;
    let lease = claim(approved.clone()).await;
    post(
        format!("/leases/{lease}/submit"),
        agent.clone(),
        Some(result.clone()),
    )
    .await;
    post(format!("/tasks/{approved}/approve"), human.clone(), None).await;
    // Rejected, then claimed again and still held.
    let again = create("rejected, then held").await;
    let lease = claim(again.clone()).await;
    post(
        format!("/leases/{lease}/submit"),
        agent.clone(),
        Some(result.clone()),
    )
    .await;
    post(
        format!("/tasks/{again}/reject"),
        human.clone(),
        Some(json!({"feedback": "too long"})),
    )
    .await;
    let held = claim(again.clone()).await;
    post(format!("/leases/{held}/heartbeat"), agent.clone(), None).await;
    // Released.
    let released = create("released one").await;
    let lease = claim(released.clone()).await;
    post(format!("/leases/{lease}/release"), agent.clone(), None).await;
    // Cancelled while it was held.
    let cancelled = create("cancelled while held").await;
    claim(cancelled.clone()).await;
    post(
        format!("/tasks/{cancelled}/cancel"),
        human.clone(),
        Some(json!({"reason": "not needed"})),
    )
    .await;
    // Waiting for a person still.
    let waiting = create("waiting").await;
    let lease = claim(waiting.clone()).await;
    post(
        format!("/leases/{lease}/submit"),
        agent.clone(),
        Some(result),
    )
    .await;

    let history = api
        .call(
            Method::GET,
            &format!("/workers/{AGENT}/tasks"),
            Some(&human),
            None,
            NOWHERE,
        )
        .await;
    assert_eq!(history.status, StatusCode::OK, "{}", history.body);
    let current = history.body["current"].as_array().unwrap();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0]["task"], again.as_str());
    assert_eq!(current[0]["outcome"], "in_progress");
    assert_eq!(current[0]["lease"], held.as_str());
    assert!(current[0].get("ended_at").is_none());

    let past: Vec<(String, String, Option<String>)> = history.body["past"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["title"].as_str().unwrap().to_owned(),
                c["outcome"].as_str().unwrap().to_owned(),
                c["reason"].as_str().map(str::to_owned),
            )
        })
        .collect();
    let row =
        |t: &str, o: &str, r: Option<&str>| (t.to_owned(), o.to_owned(), r.map(str::to_owned));
    assert_eq!(
        past,
        [
            row("waiting", "awaiting_approval", None),
            row("cancelled while held", "cancelled", Some("not needed")),
            row("released one", "released", None),
            row("rejected, then held", "rejected", Some("too long")),
            row("approved one", "approved", None),
        ]
    );

    let limited = api
        .call(
            Method::GET,
            &format!("/workers/{AGENT}/tasks?limit=2"),
            Some(&human),
            None,
            NOWHERE,
        )
        .await;
    assert_eq!(limited.body["past"].as_array().unwrap().len(), 2);
    assert_eq!(limited.body["current"].as_array().unwrap().len(), 1);

    let unknown = api
        .call(
            Method::GET,
            "/workers/nobody/tasks",
            Some(&human),
            None,
            NOWHERE,
        )
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    let anonymous = api
        .call(
            Method::GET,
            &format!("/workers/{AGENT}/tasks"),
            None,
            None,
            NOWHERE,
        )
        .await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
}

/// A joining worker hands the pinned PEM to Node, which trusts every
/// certificate in it, so a fingerprint must cover the whole file: a CA
/// appended behind the real root must not pass the pin.
#[tokio::test]
async fn a_pem_with_more_than_the_root_is_neither_fingerprinted_nor_served() {
    let two = format!("{TEST_ROOT}{TEST_ROOT}");
    let with_key = format!(
        "{TEST_ROOT}-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIA==\n-----END PRIVATE KEY-----\n"
    );
    assert!(magent_server::pem_fingerprint(TEST_ROOT.as_bytes()).is_some());
    assert_eq!(magent_server::pem_fingerprint(two.as_bytes()), None);
    assert_eq!(magent_server::pem_fingerprint(with_key.as_bytes()), None);
    assert_eq!(magent_server::pem_fingerprint(b""), None);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.crt");
    std::fs::write(&root, &two).unwrap();
    let path = root.clone();
    let api = api_with(move |app| app.with_tls_root(Some(path))).await;
    assert_eq!(
        api.call(Method::GET, "/tls/root.pem", None, None, NOWHERE)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert!(
        api.invite(AGENT, None)
            .await
            .body
            .get("ca_fingerprint")
            .is_none()
    );
}
