//! The HTTP API: JSON over axum, one route per task command plus reads.
//!
//! Every command route builds a [`Command`] and passes it to [`App::handle`],
//! so HTTP adds no rules of its own: it maps the bearer token to an actor and
//! a scope ([`App::authenticate`]), and the outcome to a status code.
//!
//! | Route                        | Does                                      |
//! |------------------------------|-------------------------------------------|
//! | `POST /tasks`                | create; 201, or 200 on a repeated key     |
//! | `GET /tasks`                 | list, filtered by `?state=` and `?type=`  |
//! | `GET /tasks/{id}`            | one task                                  |
//! | `PATCH /tasks/{id}`          | update, with `expected_version`           |
//! | `POST /tasks/{id}/cancel`    | cancel, with an optional `reason` and `expected_version`; ends a claim |
//! | `POST /tasks/{id}/comments`  | comment; 201                              |
//! | `POST /tasks/{id}/approve`   | accept a result awaiting approval; done   |
//! | `POST /tasks/{id}/reject`    | send it back to the queue with `feedback` |
//! | `GET /tasks/{id}/events`     | the task's events, refusals included      |
//! | `GET /tasks/{id}/trace`      | the task's run and its trace id, once tracing has one |
//! | `GET /inbox`                 | what the token may `claim` and `review`, newest first |
//! | `POST /tasks/claim`          | claim the next queued task of a type; 201, or 204 if none; `modes: [copilot, auto]` takes a copilot request first |
//! | `POST /tasks/{id}/claim`     | claim one task; 201; `mode: copilot` takes its copilot request |
//! | `GET /tasks/{id}/copilot`    | where the task's copilot request stands, or `null` |
//! | `POST /tasks/{id}/copilot`   | a person asks for a worker as copilot; the queued task is held for them; 201 |
//! | `POST /tasks/{id}/copilot/cancel` | withdraw a request no worker took, with an optional `reason` |
//! | `GET /leases/{id}/messages`  | a copilot chat after `?after=`, waiting up to `?wait=` seconds (25 at most) for news; its person and worker only |
//! | `POST /leases/{id}/messages` | say something in a copilot chat; the worker may add a `proposal`; 201 |
//! | `POST /leases/{id}/heartbeat`| keep a lease alive; the first starts the task |
//! | `POST /leases/{id}/release`  | hand the task back to the queue           |
//! | `POST /leases/{id}/submit`   | submit the `result`, attaching the confirmed `transcripts`, and with `chat: true` a copilot chat |
//! | `POST /leases/{id}/transcripts` | upload a redacted transcript, with the claim's upload token; 201 |
//! | `GET /leases/{id}/transcripts`  | the claim's uploads, for its holder     |
//! | `GET /tasks/{id}/transcripts`   | the transcripts attached to a task, for its readers |
//! | `GET /transcripts/{id}`         | one attached transcript, as JSON lines, for its readers |
//! | `GET /policies`              | each task type's autonomy, intake, schemas, revision and whether the caller `can_create` it |
//! | `POST /policies`             | create a task type from the chore template; admin people only; 201 |
//! | `GET /policies/{type}`       | one task type's policy document and its policy events |
//! | `POST /policies/{type}/rung` | move the type to another rung, with a `reason`; admin people only |
//! | `GET /pools`                 | every pool, for any valid token |
//! | `GET /pools/{name}`          | one pool and its events |
//! | `PATCH /pools/{name}`        | change a pool with a merge patch and a `reason`; admin people only |
//! | `GET /pools/{name}/slots`    | the pool's slots: each one's worker, its status, the tasks it holds and since when it has been idle |
//! | `POST /pools/{name}/slots/{n}/start` | bring slot n's worker in line with the pool, enable it, and answer with a one-time join `code`; the admin token or a scaler of the pool; 201 |
//! | `POST /pools/{name}/slots/{n}/stop`  | disable slot n's worker, with a `reason`; the admin token or a scaler of the pool |
//! | `POST /pools/{name}/scaled`  | record a scale step: `from`, `to`, `queued`, `wanted`; the admin token or a scaler of the pool |
//! | `GET /demand`                | the queued and claimed work by type and requirements, with the workers and pools that could take it |
//! | `GET /metrics/ladder`        | the ladder's counts and rates, as `board metrics --json`; `?type=` keeps one type |
//! | `POST /session`              | sign a person in with their human worker's token; 201 with a session cookie |
//! | `GET /session`               | the signed-in person, whether they are an `admin` person, and the session's CSRF token |
//! | `DELETE /session`            | sign out; 204 |
//! | `POST /workers`              | register a worker; 201 with its token     |
//! | `GET /workers`               | every worker, with when and from where it was last `seen` |
//! | `GET /workers/{id}`          | one worker, with its events and when it was last `seen` |
//! | `POST /workers/{id}/disable` | disable; revokes its tokens, releases its leases |
//! | `POST /workers/{id}/enable`  | enable a disabled worker                  |
//! | `POST /workers/{id}/capabilities` | replace its capabilities             |
//! | `POST /workers/{id}/labels`  | replace its `labels`, with a `reason`; admin token only |
//! | `POST /workers/{id}/rotate-token` | issue a new token, revoking the old; from the web UI, a join code instead of the token |
//! | `POST /workers/{id}/invite`  | a one-time join code for the worker, registering it if the body describes a new one; 201 |
//! | `GET /workers/{id}/tasks`    | the worker's claims: `current` ones and `past` ones with their outcome, from the event log |
//! | `POST /join`                 | trade a join code for the worker's new token; no token needed, 5 tries a minute per address; 201 |
//! | `GET /tls/root.pem`          | the TLS proxy's certificate authority, when `--tls-root` names one; no token |
//! | `GET /health`                | `{"status": "ok"}`; no token              |
//! | `GET /ui/…`                  | the web UI's static files, under a strict CSP ([`crate::ui`]); no token |
//!
//! A person's claim also answers with an `upload` token (D8): scoped to that
//! one claim, it uploads transcripts and does nothing else. An upload is not
//! a command and writes no event; the submit that confirms it writes
//! `transcript_attached`.
//!
//! A claim of a task with deps also answers with `dep_results`: each dep's
//! step name (for a pipeline child) and its applied result (week 3, T2.2).
//!
//! When tracing is on (design decision 14, [`crate::trace`]), a claim also
//! answers with `trace`: the run's `trace_id` and the claim's
//! `traceparent`. A create or a submit may send a `traceparent` header.
//!
//! A claim and a heartbeat also answer with the live `lease` (id, worker,
//! expiry), so a worker knows its lease id and when to heartbeat next. Both
//! take an optional `version`: the version the worker runs. One that differs
//! from the registry's writes `worker_version_changed` before the command.
//!
//! A web UI session (week 6, design decision 13) stands in for a bearer
//! token: a request with no `Authorization` header and a live session
//! cookie acts as the person who signed in. Every such request other than a
//! `GET` or `HEAD` must also send the session's CSRF token in
//! `X-CSRF-Token`, or it is refused 403 `csrf` before anything runs.
//!
//! Week 6, design decision 17: an address that sends
//! [`crate::FAILED_TOKENS_PER_MINUTE`] unknown tokens in a minute (to any
//! route, or to `POST /session`) is answered 429 `rate_limited`, with
//! `Retry-After`, on every request that sends a token until the minute is
//! up; loopback is exempt. `POST /join` allows
//! [`crate::JOIN_TRIES_PER_MINUTE`] tries a minute per address, whatever
//! their outcome.
//!
//! The registry routes need the admin token. Disable, enable, rotate-token
//! and invite also take an admin person's web UI session (week 6, day 5);
//! never their bearer token, so a copilot acting as its owner cannot. Register
//! and rotate-token answer with the new `token` once: the board keeps only
//! its hash. Rotate-token from a session answers with a join `code` instead,
//! so the token never reaches the page.
//!
//! `seen` is when a worker's token or session last reached the board, from
//! which `address`, whether that is this machine (`local`), and whether it
//! came through TLS at the proxy. It is kept in memory: empty after a
//! restart, and never an event.
//!
//! Errors are `{"error": {"rule", "reason", "event"?}}`: 400 for a malformed
//! request or invalid inputs, 401 for a missing, unknown or revoked token,
//! 403 when the token's scope or the actor may not issue the command, 404
//! for an unknown task or worker, 409 for a stale `expected_version` (on an
//! update, or on a cancel that sends one), a task whose
//! state forbids the command, or a lease that is not live, and 410 for a lease
//! whose task was cancelled. A refused command also names its `command_rejected` event.

use std::collections::BTreeMap;
use std::net::IpAddr;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path, Query, State};
use axum::http::Method;
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use magent_core::{
    Actor, Autonomy, ClaimTarget, Command, Event, EventKind, Labels, LeaseId, LiveLease, NewTask,
    NewTaskType, NewWorker, PolicyRecord, PoolRecord, Rejection, Task, TaskId, TaskPatch,
    TaskState, TranscriptId, Worker, WorkerId, WorkerKind,
};
use magent_policy::{IntakeRule, Policy, check_type_name};
use magent_store::{StoreError, StoredTranscript};
use opentelemetry::trace::SpanContext;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use ulid::Ulid;

use crate::app::{App, DepResult, HandleError, Outcome, Principal, Refusal};
use crate::inbox::{Inbox, TaskView};
use crate::join::{InviteRefusal, JOIN_CODE_PREFIX, JoinRefusal};
use crate::limits::{client_address, counts_failures, from_trusted_proxy};
use crate::presence::Seen;
use crate::sessions::{CSRF_HEADER, SESSION_COOKIE, SESSION_HOURS, SignInRefusal};
use crate::trace::{ClaimTrace, TRACEPARENT, parse_traceparent};
use crate::transcripts::{MAX_TRANSCRIPT_BYTES, UploadRefusal, UploadToken};

#[derive(Clone)]
struct ApiState {
    app: App,
}

/// The task API, ready to serve. Each request's bearer token is looked up
/// in the board's tokens table ([`App::authenticate`]).
pub fn router(app: App) -> Router {
    let state = ApiState { app };
    Router::new()
        .route("/tasks", get(list_tasks).post(create_task))
        .route("/tasks/{id}", get(show_task).patch(update_task))
        .route("/tasks/{id}/events", get(task_events))
        .route("/tasks/{id}/trace", get(task_trace))
        .route("/tasks/{id}/cancel", post(cancel_task))
        .route("/tasks/{id}/comments", post(comment_task))
        .route("/tasks/{id}/approve", post(approve_task))
        .route("/tasks/{id}/reject", post(reject_task))
        .route("/tasks/claim", post(claim_next))
        .route("/inbox", get(inbox))
        .route("/tasks/{id}/claim", post(claim_task))
        .route(
            "/tasks/{id}/copilot",
            get(show_copilot).post(request_copilot),
        )
        .route("/tasks/{id}/copilot/cancel", post(cancel_copilot))
        .route(
            "/leases/{id}/messages",
            get(read_messages).post(post_message),
        )
        .route("/leases/{id}/heartbeat", post(heartbeat))
        .route("/leases/{id}/release", post(release))
        .route("/leases/{id}/submit", post(submit))
        .route(
            "/leases/{id}/transcripts",
            post(upload_transcript)
                .layer(DefaultBodyLimit::max(MAX_TRANSCRIPT_BYTES))
                .get(claim_transcripts),
        )
        .route("/tasks/{id}/transcripts", get(task_transcripts))
        .route("/transcripts/{id}", get(download_transcript))
        .route("/policies", get(list_policies).post(create_task_type))
        .route("/policies/{type}", get(show_policy))
        .route("/policies/{type}/rung", post(set_rung))
        .route("/policies/{type}/max-concurrent", post(set_max_concurrent))
        .route("/pools", get(list_pools))
        .route("/pools/{name}", get(show_pool).patch(change_pool))
        .route("/pools/{name}/slots", get(pool_slots))
        .route("/pools/{name}/slots/{slot}/start", post(start_slot))
        .route("/pools/{name}/slots/{slot}/stop", post(stop_slot))
        .route("/pools/{name}/scaled", post(record_scale))
        .route("/pools/{name}/capacity", post(report_capacity))
        .route("/demand", get(show_demand))
        .route("/metrics/ladder", get(ladder_metrics))
        .route("/session", post(sign_in).get(show_session).delete(sign_out))
        .route("/workers", get(list_workers).post(register_worker))
        .route("/workers/{id}", get(show_worker))
        .route("/workers/{id}/disable", post(disable_worker))
        .route("/workers/{id}/enable", post(enable_worker))
        .route("/workers/{id}/capabilities", post(change_capabilities))
        .route("/workers/{id}/labels", post(change_labels))
        .route("/workers/{id}/rotate-token", post(rotate_token))
        .route("/workers/{id}/invite", post(invite_worker))
        .route("/workers/{id}/tasks", get(worker_tasks))
        .route("/join", post(join))
        .route("/tls/root.pem", get(tls_root))
        .route("/health", get(health))
        .merge(crate::ui::routes())
        .with_state(state)
}

/// Whether the board answers, for health checks. It needs no token and
/// reads nothing, so it says only that the server is up.
async fn health() -> Json<Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

// ---- auth ----------------------------------------------------------------

/// Who the request speaks for: its bearer token, or else its web UI session
/// cookie (week 6, design decision 13). An unknown or revoked token, an
/// expired session, or neither, is a 401 before any command runs; a
/// session's write without its CSRF token is a 403.
struct Caller(Principal);

/// The value of one cookie in the request's `Cookie` headers.
fn cookie<'a>(parts: &'a Parts, name: &str) -> Option<&'a str> {
    parts
        .headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.trim())
        .filter(|value| !value.is_empty())
}

/// Whether the method changes nothing, so a session needs no CSRF token.
fn is_read(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD)
}

impl FromRequestParts<ApiState> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &ApiState,
    ) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim);
        let principal = match token {
            Some(token) if !token.is_empty() => {
                let ip =
                    counts_failures(client_address(parts, &state.app.limits().trusted_proxies));
                let now = state.app.now();
                if let Some(ip) = ip
                    && let Some(wait) = state.app.limits().failed_tokens.blocked(ip, now)
                {
                    return Err(ApiError::rate_limited(wait));
                }
                let principal = state.app.authenticate(token).await?;
                if let (None, Some(ip)) = (&principal, ip) {
                    state.app.limits().failed_tokens.record(ip, now);
                }
                principal
            }
            Some(_) => None,
            None => match cookie(parts, SESSION_COOKIE) {
                Some(secret) => match state.app.session(secret).await? {
                    Some(session) => {
                        if !is_read(&parts.method) {
                            check_csrf(parts, &session.csrf)?;
                        }
                        Some(session.principal)
                    }
                    None => None,
                },
                None => None,
            },
        };
        match principal {
            // A scaler's token reads demand and pools and acts on its
            // pools' slots; every other route is refused before it runs.
            Some(principal)
                if principal.scope == magent_policy::Scope::Scaler
                    && !scaler_route(parts.uri.path()) =>
            {
                Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "policy.scope",
                    "a scaler token reads demand and pools and starts and stops its pools' slots, \
                     nothing else",
                ))
            }
            Some(principal) => {
                let trusted = &state.app.limits().trusted_proxies;
                let address = client_address(parts, trusted);
                // Any client can send `X-Forwarded-Proto`; the Workers tab
                // shows `tls` as a fact, so only a trusted proxy's counts.
                let tls = behind_tls(&parts.headers) && from_trusted_proxy(parts, trusted);
                state
                    .app
                    .presence()
                    .note(&principal.actor, state.app.now(), address, tls);
                Ok(Caller(principal))
            }
            None => Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "a valid bearer token or a signed-in session is required",
            )),
        }
    }
}

/// Whether a scaler's token may reach `path` (week 7, design decision 19):
/// demand and the pools' routes only. What it may do there is then the
/// command's to check.
fn scaler_route(path: &str) -> bool {
    path == "/demand" || path == "/pools" || path.starts_with("/pools/")
}

/// The caller of a registry route: disable, enable, rotate-token, invite.
///
/// The registry is the admin token's (design decision 17), and also, from
/// week 6 day 5, an admin person's (`board serve --admin`) signed in to the
/// web UI: the Workers tab invites, rotates and disables. Only through a
/// session, so neither a copilot, whose token acts as its owner, nor a
/// task body steering one, ever reaches the registry. The event records
/// the person, not the admin token.
struct Registrar {
    principal: Principal,
    /// Whether an admin person's session carried the request.
    person: bool,
}

impl FromRequestParts<ApiState> for Registrar {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &ApiState,
    ) -> Result<Self, Self::Rejection> {
        let Caller(mut principal) = Caller::from_request_parts(parts, state).await?;
        let via_session = parts.headers.get(header::AUTHORIZATION).is_none();
        let person = via_session
            && principal.scope != magent_policy::Scope::Admin
            && matches!(&principal.actor, Actor::Human { id, .. } if state.app.is_admin_person(id));
        if person {
            principal.scope = magent_policy::Scope::Admin;
        }
        Ok(Registrar { principal, person })
    }
}

impl Registrar {
    /// From a session, rotate-token and invite never reach a worker that acts
    /// as another person (a `human` or `copilot` someone else owns): its join
    /// code would give the admin person that person's token, and so a way
    /// round the rule that another person approves a result. The admin token
    /// still may.
    fn check_target(&self, id: &WorkerId, kind: WorkerKind, owner: &str) -> Result<(), ApiError> {
        let acts_as_person = matches!(kind, WorkerKind::Human | WorkerKind::Copilot);
        let own = matches!(&self.principal.actor, Actor::Human { id, .. } if id == owner);
        if self.person && acts_as_person && !own {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "registry.another_person",
                format!(
                    "worker {id} acts as {owner}; only the admin token rotates or invites another person's worker"
                ),
            ));
        }
        Ok(())
    }

    /// [`Registrar::check_target`] for a worker in the registry; one that
    /// is not there is left to the command, which refuses it.
    async fn check_existing(&self, state: &ApiState, id: &WorkerId) -> Result<(), ApiError> {
        if !self.person {
            return Ok(());
        }
        match state.app.store().worker(id).await? {
            Some(worker) => self.check_target(id, worker.kind, &worker.owner),
            None => Ok(()),
        }
    }
}

/// The client's address, for the rate limits: the TCP peer, or what a
/// trusted proxy says in `X-Forwarded-For`; `None` in-process.
struct ClientIp(Option<IpAddr>);

impl FromRequestParts<ApiState> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &ApiState,
    ) -> Result<Self, Self::Rejection> {
        Ok(ClientIp(client_address(
            parts,
            &state.app.limits().trusted_proxies,
        )))
    }
}

/// A session's write must name its CSRF token: another site can make the
/// browser send the cookie, but cannot read the token to send with it.
fn check_csrf(parts: &Parts, expected: &str) -> Result<(), ApiError> {
    let sent = parts
        .headers
        .get(CSRF_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim);
    if sent.is_some_and(|sent| same_secret(sent.as_bytes(), expected.as_bytes())) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "csrf",
            "a signed-in write must send the session's CSRF token in X-CSRF-Token",
        ))
    }
}

/// Compare two secrets in time that depends only on their length, so the
/// answer's timing says nothing about how many leading bytes matched.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

// ---- request bodies --------------------------------------------------------

#[derive(Deserialize)]
struct UpdateBody {
    expected_version: u64,
    #[serde(flatten)]
    patch: TaskPatch,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct CancelBody {
    #[serde(default)]
    reason: Option<String>,
    /// Optional, unlike an update's: a cancel without one applies to the
    /// task as it is (week 4, T1.1).
    #[serde(default)]
    expected_version: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommentBody {
    body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RejectBody {
    feedback: String,
}

/// `{"task_type": T}` for the next task of one type, or (week 7)
/// `{"task_types": [T, U]}` for the next of any of them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimNextBody {
    #[serde(default)]
    task_type: Option<String>,
    #[serde(default)]
    task_types: Option<Vec<String>>,
    #[serde(default)]
    version: Option<String>,
    /// What the worker accepts (week 7, day 7): `auto`, the queue as
    /// before, and `copilot`, a person's copilot request. `[auto]` when
    /// left out.
    #[serde(default)]
    modes: Option<Vec<ClaimMode>>,
}

/// How a worker works a claim (week 7, day 7).
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ClaimMode {
    /// On its own, from the queue.
    Auto,
    /// As a person's copilot, chatting with them in the task view.
    Copilot,
}

/// A claim of one task: empty, the worker's version, or the `copilot` mode
/// to take the task's copilot request (week 7, day 7).
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ClaimTaskBody {
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    mode: Option<ClaimMode>,
}

/// A chat message (week 7, day 7).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageBody {
    body: String,
    /// A result the worker proposes; the person may submit it.
    #[serde(default)]
    proposal: Option<Value>,
}

/// A read of a chat: the messages after `after`, waiting up to `wait`
/// seconds for one.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct MessagesQuery {
    #[serde(default)]
    after: i64,
    #[serde(default)]
    wait: u64,
}

/// A heartbeat: empty, or the worker's version.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct VersionBody {
    #[serde(default)]
    version: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct DisableBody {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CapabilitiesBody {
    capabilities: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LabelsBody {
    labels: Labels,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmitBody {
    result: Value,
    /// The uploaded transcripts the holder confirmed (D8).
    #[serde(default)]
    transcripts: Vec<TranscriptId>,
    /// Week 7, day 7: the person of a copilot claim attaches its chat as
    /// the claim's transcript.
    #[serde(default)]
    chat: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadQuery {
    session: String,
    #[serde(default)]
    redactions: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    #[serde(default)]
    state: Option<TaskState>,
    #[serde(default, rename = "type")]
    task_type: Option<String>,
}

/// Parse a JSON body. Bodies are read as bytes, not with axum's `Json`
/// extractor, so every malformed body is a 400 with the API's error shape
/// and no `Content-Type` is required.
fn parse<T: DeserializeOwned>(body: &Bytes) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|e| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            format!("request body: {e}"),
        )
    })
}

fn task_id(raw: &str) -> Result<TaskId, ApiError> {
    raw.parse().map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_id",
            format!("{raw:?} is not a task id"),
        )
    })
}

fn lease_id(raw: &str) -> Result<LeaseId, ApiError> {
    raw.parse().map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_id",
            format!("{raw:?} is not a lease id"),
        )
    })
}

/// A body whose fields are all optional may also be empty.
fn optional_body<T: DeserializeOwned + Default>(body: &Bytes) -> Result<T, ApiError> {
    if body.is_empty() {
        Ok(T::default())
    } else {
        parse(body)
    }
}

/// Report the version a worker sent with a claim or a heartbeat, and act at
/// it. An empty version is a malformed request.
async fn with_version(
    state: &ApiState,
    principal: Principal,
    version: Option<String>,
) -> Result<Principal, ApiError> {
    match version {
        None => Ok(principal),
        Some(v) if v.trim().is_empty() => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "version is empty",
        )),
        Some(v) => Ok(state.app.report_version(principal, &v).await?),
    }
}

/// Bodies that carry nothing may be empty or `{}`.
fn empty_body(body: &Bytes) -> Result<(), ApiError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Empty {}

    if body.is_empty() {
        Ok(())
    } else {
        parse::<Empty>(body).map(|_| ())
    }
}

// ---- responses ---------------------------------------------------------------

/// What an accepted command returns: the task after it, and the events it
/// wrote (none for a repeated create).
#[derive(Serialize)]
struct CommandBody {
    task: Option<Task>,
    events: Vec<Event>,
    /// After a claim or a heartbeat: the lease as it now stands.
    #[serde(skip_serializing_if = "Option::is_none")]
    lease: Option<LeaseBody>,
    /// After a person's claim: the claim's transcript upload token, once.
    #[serde(skip_serializing_if = "Option::is_none")]
    upload: Option<UploadToken>,
    /// After a claim of a task with deps: each dep's step and applied
    /// result (week 3, T2.2).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    dep_results: Vec<DepResult>,
    /// What the command set off in other tasks: a pipeline run's children,
    /// the cancels of a cancelled run's open children, `task_unblocked`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    cascade: Vec<Event>,
    /// After a claim, when tracing is on: the run's `trace_id` and the
    /// claim's `traceparent`, so the worker's spans join the run's trace
    /// (design decision 14).
    #[serde(skip_serializing_if = "Option::is_none")]
    trace: Option<ClaimTrace>,
}

/// What an accepted registry command returns.
#[derive(Serialize)]
struct WorkerCommandBody {
    worker: Worker,
    events: Vec<Event>,
    /// After a disable: the leases it released.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    released: Vec<Event>,
    /// After a register or a rotate: the new token, shown this once.
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<String>,
}

/// One worker and its stream, and when it last reached the board.
#[derive(Serialize)]
struct WorkerBody {
    worker: Worker,
    events: Vec<Event>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seen: Option<Seen>,
}

/// A worker in `GET /workers`: the registry's record, and when it last
/// reached the board since the board started (week 6, day 5).
#[derive(Serialize)]
struct WorkerItem {
    #[serde(flatten)]
    worker: Worker,
    #[serde(skip_serializing_if = "Option::is_none")]
    seen: Option<Seen>,
}

#[derive(Serialize)]
struct LeaseBody {
    id: LeaseId,
    task: TaskId,
    worker: WorkerId,
    #[serde(with = "time::serde::rfc3339")]
    expires_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    last_heartbeat: Option<OffsetDateTime>,
}

impl LeaseBody {
    fn new(task: TaskId, live: LiveLease) -> Self {
        LeaseBody {
            id: live.lease,
            task,
            worker: live.worker,
            expires_at: live.expires_at,
            last_heartbeat: live.last_heartbeat,
        }
    }
}

#[derive(Serialize)]
struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Serialize)]
struct ErrorDetail {
    rule: String,
    reason: String,
    /// The `command_rejected` event that records a refusal.
    #[serde(skip_serializing_if = "Option::is_none")]
    event: Option<Ulid>,
}

/// An error response.
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    rule: String,
    reason: String,
    event: Option<Ulid>,
    /// For a 429: how many seconds to wait, sent as `Retry-After`.
    retry_after: Option<u64>,
}

impl ApiError {
    fn new(status: StatusCode, rule: &str, reason: impl Into<String>) -> Self {
        ApiError {
            status,
            rule: rule.to_owned(),
            reason: reason.into(),
            event: None,
            retry_after: None,
        }
    }

    /// Too many tries from one address: wait `secs` seconds.
    fn rate_limited(secs: u64) -> Self {
        ApiError {
            retry_after: Some(secs),
            ..ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                format!("too many tries from this address; try again in {secs} s"),
            )
        }
    }

    fn not_found(id: TaskId) -> Self {
        ApiError::new(
            StatusCode::NOT_FOUND,
            Rejection::TaskNotFound.rule(),
            format!("task {id} not found"),
        )
    }

    fn refused(refusal: &Refusal, event: &Event) -> Self {
        let reason = match refusal {
            Refusal::Policy(denial) => denial.reason.clone(),
            Refusal::State(rejection) => rejection.to_string(),
        };
        ApiError {
            status: refusal_status(refusal),
            rule: refusal.rule().to_owned(),
            reason,
            event: Some(event.id),
            retry_after: None,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ErrorBody {
            error: ErrorDetail {
                rule: self.rule,
                reason: self.reason,
                event: self.event,
            },
        };
        let mut response = (self.status, Json(body)).into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        if let Some(secs) = self.retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(secs));
        }
        response
    }
}

impl From<HandleError> for ApiError {
    fn from(err: HandleError) -> Self {
        match err {
            HandleError::Store(err) => err.into(),
            HandleError::Io(err) => {
                tracing::error!(error = %err, "data dir error");
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "internal error",
                )
            }
        }
    }
}

impl From<StoreError> for ApiError {
    fn from(err: StoreError) -> Self {
        match err {
            // Another writer changed the task between the read and the
            // append; nothing was written and the client may retry.
            StoreError::VersionConflict { .. } => ApiError::new(
                StatusCode::CONFLICT,
                "version_conflict",
                format!("{err}; read it again and retry"),
            ),
            StoreError::PolicyConflict { .. } => ApiError::new(
                StatusCode::CONFLICT,
                "version_conflict",
                format!("{err}; read it again and retry"),
            ),
            StoreError::LeaseTaken { .. } => {
                ApiError::new(StatusCode::CONFLICT, "lease_taken", err.to_string())
            }
            err => {
                tracing::error!(error = %err, "store error");
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "internal error",
                )
            }
        }
    }
}

/// The status code for a refused command.
pub fn refusal_status(refusal: &Refusal) -> StatusCode {
    match refusal {
        Refusal::Policy(denial) if denial.rule.is_invalid_input() => StatusCode::BAD_REQUEST,
        // A limit holds now and may not later: like a conflict, not a
        // right the caller lacks (week 7, day 6).
        Refusal::Policy(denial) if denial.rule == magent_policy::DenyRule::PoolCapped => {
            StatusCode::CONFLICT
        }
        Refusal::Policy(_) => StatusCode::FORBIDDEN,
        Refusal::State(rejection) => match rejection {
            Rejection::TaskNotFound | Rejection::WorkerNotFound => StatusCode::NOT_FOUND,
            Rejection::InvalidInput { .. } | Rejection::InvalidPlan { .. } => {
                StatusCode::BAD_REQUEST
            }
            Rejection::ActorNotAllowed { .. }
            | Rejection::NotLeaseHolder
            | Rejection::Requirements { .. }
            | Rejection::CopilotPersonSubmits { .. } => StatusCode::FORBIDDEN,
            // Change C: the task was cancelled under the worker.
            Rejection::LeaseCancelled { .. } => StatusCode::GONE,
            Rejection::AlreadyExists
            | Rejection::VersionConflict { .. }
            | Rejection::InvalidState { .. }
            | Rejection::WorkerState { .. }
            | Rejection::LeaseMismatch { .. }
            | Rejection::LeaseExpired { .. }
            | Rejection::LeaseNotExpired { .. }
            | Rejection::Concurrency { .. }
            | Rejection::CopilotHeld { .. }
            | Rejection::NoCopilotRequest => StatusCode::CONFLICT,
        },
    }
}

/// Run a command and turn its outcome into a response. `success` is the
/// status for an accepted command.
async fn run(
    state: &ApiState,
    principal: Principal,
    command: Command,
    success: StatusCode,
) -> Result<Response, ApiError> {
    run_with(state, principal, command, success, None).await
}

/// [`run`] for a request that may carry its own W3C trace context.
async fn run_with(
    state: &ApiState,
    principal: Principal,
    command: Command,
    success: StatusCode,
    incoming: Option<SpanContext>,
) -> Result<Response, ApiError> {
    let kind = principal.actor.kind();
    let (outcome, trace) = state
        .app
        .handle_traced(principal, command.clone(), incoming)
        .await?;
    match outcome {
        Outcome::Accepted {
            events,
            task,
            cascade,
        } => {
            let upload = match (&command, live_lease_of(&command, &events)) {
                (Command::Claim { .. }, Some(lease)) => {
                    state.app.issue_upload_token(kind, lease).await?
                }
                _ => None,
            };
            let dep_results = match (&command, &task) {
                (Command::Claim { .. }, Some(task)) if !task.deps.is_empty() => {
                    state.app.dep_results(task).await?
                }
                _ => Vec::new(),
            };
            let lease = match live_lease_of(&command, &events) {
                Some(id) => state
                    .app
                    .store()
                    .lease(id)
                    .await?
                    .map(|(task, live)| LeaseBody::new(task, live)),
                None => None,
            };
            let body = CommandBody {
                task,
                events,
                lease,
                upload,
                dep_results,
                cascade,
                trace,
            };
            Ok((success, Json(body)).into_response())
        }
        Outcome::Existing { task } => Ok((
            StatusCode::OK,
            Json(CommandBody {
                task: Some(task),
                events: Vec::new(),
                lease: None,
                upload: None,
                dep_results: Vec::new(),
                cascade: Vec::new(),
                trace: None,
            }),
        )
            .into_response()),
        Outcome::Refused { refusal, event } => Err(ApiError::refused(&refusal, &event)),
        Outcome::PolicyAccepted { events, policy } => {
            let body = PolicyCommandBody { policy, events };
            Ok((success, Json(body)).into_response())
        }
        Outcome::PoolAccepted { events, pool } => {
            let body = PoolCommandBody { pool, events };
            Ok((success, Json(body)).into_response())
        }
        Outcome::SlotAccepted {
            events,
            worker,
            join,
        } => {
            let body = SlotCommandBody {
                worker,
                events,
                join,
            };
            Ok((success, [no_store()], Json(body)).into_response())
        }
        Outcome::CapacityAccepted { events, demand } => {
            let body = CapacityCommandBody { demand, events };
            Ok((success, Json(body)).into_response())
        }
        Outcome::NothingToClaim => Ok(StatusCode::NO_CONTENT.into_response()),
        Outcome::WorkerAccepted {
            events,
            worker,
            released,
            token,
        } => {
            let body = WorkerCommandBody {
                worker,
                events,
                released,
                token,
            };
            Ok((success, Json(body)).into_response())
        }
    }
}

/// The lease an accepted claim or heartbeat leaves live, to report back.
fn live_lease_of(command: &Command, events: &[Event]) -> Option<LeaseId> {
    match command {
        Command::Heartbeat { lease } => Some(*lease),
        Command::Claim { .. } => events.iter().find_map(|e| match e.kind {
            EventKind::TaskClaimed { lease, .. } => Some(lease),
            _ => None,
        }),
        _ => None,
    }
}

// ---- handlers ----------------------------------------------------------------

async fn create_task(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let new: NewTask = parse(&body)?;
    let command = Command::Create(new);
    run_with(
        &state,
        principal,
        command,
        StatusCode::CREATED,
        incoming_trace(&headers),
    )
    .await
}

/// The caller's own trace context, from a valid `traceparent` header.
fn incoming_trace(headers: &HeaderMap) -> Option<SpanContext> {
    headers
        .get(TRACEPARENT)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_traceparent)
}

async fn update_task(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let id = task_id(&id)?;
    let UpdateBody {
        expected_version,
        patch,
    } = parse(&body)?;
    let command = Command::Update {
        id,
        expected_version,
        patch,
    };
    run(&state, principal, command, StatusCode::OK).await
}

async fn cancel_task(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let id = task_id(&id)?;
    let CancelBody {
        reason,
        expected_version,
    } = if body.is_empty() {
        CancelBody::default()
    } else {
        parse(&body)?
    };
    let command = Command::Cancel {
        id,
        reason,
        expected_version,
    };
    run(&state, principal, command, StatusCode::OK).await
}

/// The approval gate: a person other than the submitter accepts the result
/// of a task awaiting approval. No body.
async fn approve_task(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = task_id(&id)?;
    run(&state, principal, Command::Approve { id }, StatusCode::OK).await
}

/// The approval gate: send the result back to the queue with feedback for
/// the next attempt. `{"feedback": "..."}`, which must not be blank.
async fn reject_task(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let id = task_id(&id)?;
    let RejectBody { feedback } = parse(&body)?;
    run(
        &state,
        principal,
        Command::Reject { id, feedback },
        StatusCode::OK,
    )
    .await
}

async fn comment_task(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let id = task_id(&id)?;
    let CommentBody { body } = parse(&body)?;
    run(
        &state,
        principal,
        Command::Comment { id, body },
        StatusCode::CREATED,
    )
    .await
}

async fn list_tasks(
    State(state): State<ApiState>,
    Caller(_): Caller,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Vec<TaskView>>, ApiError> {
    let Query(query) = query
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "invalid_query", e.body_text()))?;
    let mut tasks = state.app.store().tasks().await?;
    tasks.retain(|task| {
        query.state.is_none_or(|s| task.state == s)
            && query
                .task_type
                .as_deref()
                .is_none_or(|t| task.task_type == t)
    });
    Ok(Json(state.app.task_views(tasks).await?))
}

/// What the token's holder may do next: queued tasks it may claim and
/// results it may review, newest first (week 2, T4.1).
async fn inbox(
    State(state): State<ApiState>,
    Caller(principal): Caller,
) -> Result<Json<Inbox>, ApiError> {
    Ok(Json(state.app.inbox(&principal).await?))
}

async fn show_task(
    State(state): State<ApiState>,
    Caller(_): Caller,
    Path(id): Path<String>,
) -> Result<Json<TaskView>, ApiError> {
    let id = task_id(&id)?;
    match state.app.store().task(id).await? {
        Some(task) => {
            let mut views = state.app.task_views(vec![task]).await?;
            Ok(Json(views.remove(0)))
        }
        None => Err(ApiError::not_found(id)),
    }
}

/// `GET /tasks/{id}/trace`: the run the task belongs to and its trace id,
/// `null` while tracing is off or before the run's first traced command.
#[derive(Serialize)]
struct TraceBody {
    run: TaskId,
    trace_id: Option<String>,
}

async fn task_trace(
    State(state): State<ApiState>,
    Caller(_): Caller,
    Path(id): Path<String>,
) -> Result<Json<TraceBody>, ApiError> {
    let id = task_id(&id)?;
    let Some(task) = state.app.store().task(id).await? else {
        return Err(ApiError::not_found(id));
    };
    let (run, trace_id) = state.app.run_trace(&task).await?;
    Ok(Json(TraceBody { run, trace_id }))
}

async fn task_events(
    State(state): State<ApiState>,
    Caller(_): Caller,
    Path(id): Path<String>,
) -> Result<Json<Vec<Event>>, ApiError> {
    let id = task_id(&id)?;
    if state.app.store().task(id).await?.is_none() {
        return Err(ApiError::not_found(id));
    }
    Ok(Json(state.app.store().task_events(id).await?))
}

async fn claim_next(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    body: Bytes,
) -> Result<Response, ApiError> {
    let ClaimNextBody {
        task_type,
        task_types,
        version,
        modes,
    } = parse(&body)?;
    let modes = modes.unwrap_or_else(|| vec![ClaimMode::Auto]);
    let auto = modes.contains(&ClaimMode::Auto);
    let copilot = modes.contains(&ClaimMode::Copilot);
    if modes.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "modes lists auto, copilot or both",
        ));
    }
    let target = match (task_type, task_types) {
        (Some(task_type), None) => Some(ClaimTarget::Next { task_type }),
        (None, Some(task_types)) if !task_types.is_empty() => Some(ClaimTarget::Any { task_types }),
        (None, None) if !auto => None,
        _ => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_body",
                "name the task type in task_type, or a non-empty list in task_types, not both",
            ));
        }
    };
    let principal = with_version(&state, principal, version).await?;
    // Week 7, day 7: a worker that accepts copilot requests takes the
    // oldest one its labels meet first; people are waiting on those.
    if copilot
        && let Actor::Agent { worker, .. } = &principal.actor
        && let Some(record) = state.app.store().worker(worker).await?
    {
        // A request refused with a conflict, and why.
        let mut refused: Option<(TaskId, ApiError)> = None;
        for _ in 0..COPILOT_CLAIM_ATTEMPTS {
            let Some(id) = state.app.next_copilot_request(&record.labels).await? else {
                // Another worker took the last one first: nothing waits.
                break;
            };
            if let Some((last, err)) = refused.take()
                && last == id
            {
                // The same request is refused again (a pool's cap, say):
                // the queue, if the worker takes it, or the refusal.
                if auto {
                    break;
                }
                return Err(err);
            }
            let command = Command::Claim {
                target: ClaimTarget::Copilot { id },
            };
            match run(&state, principal.clone(), command, StatusCode::CREATED).await {
                // Another worker took it first, or a limit came to hold
                // it: read the requests again for the next one.
                Err(err) if err.status == StatusCode::CONFLICT => refused = Some((id, err)),
                answer => return answer,
            }
        }
    }
    match target {
        Some(target) if auto => {
            run(
                &state,
                principal,
                Command::Claim { target },
                StatusCode::CREATED,
            )
            .await
        }
        _ => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

async fn claim_task(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let id = task_id(&id)?;
    let ClaimTaskBody { version, mode } = optional_body(&body)?;
    let principal = with_version(&state, principal, version).await?;
    let target = match mode {
        Some(ClaimMode::Copilot) => ClaimTarget::Copilot { id },
        Some(ClaimMode::Auto) | None => ClaimTarget::Task { id },
    };
    run(
        &state,
        principal,
        Command::Claim { target },
        StatusCode::CREATED,
    )
    .await
}

// ---- copilot mode (week 7, day 7) --------------------------------------

/// Ask for any matching worker to work the task as the caller's copilot.
/// No body.
async fn request_copilot(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let id = task_id(&id)?;
    empty_body(&body)?;
    run(
        &state,
        principal,
        Command::RequestCopilot { id },
        StatusCode::CREATED,
    )
    .await
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct CancelCopilotBody {
    #[serde(default)]
    reason: Option<String>,
}

/// Withdraw a copilot request no worker has taken yet.
async fn cancel_copilot(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let id = task_id(&id)?;
    let CancelCopilotBody { reason } = optional_body(&body)?;
    run(
        &state,
        principal,
        Command::CancelCopilotRequest { id, reason },
        StatusCode::OK,
    )
    .await
}

#[derive(Serialize)]
struct CopilotBody {
    copilot: Option<crate::copilot::CopilotStatus>,
}

/// Where the task's copilot request stands; `null` without one.
async fn show_copilot(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
) -> Result<Json<CopilotBody>, ApiError> {
    let id = task_id(&id)?;
    let Some(task) = state.app.store().task(id).await? else {
        return Err(ApiError::not_found(id));
    };
    let copilot = state.app.copilot_status(&task, &principal).await?;
    Ok(Json(CopilotBody { copilot }))
}

impl From<crate::copilot::ChatRefusal> for ApiError {
    fn from(refusal: crate::copilot::ChatRefusal) -> Self {
        use crate::copilot::ChatRefusal;
        let status = match refusal {
            ChatRefusal::LeaseEnded(_) | ChatRefusal::NotCopilot(_) | ChatRefusal::ChatFull(_) => {
                StatusCode::CONFLICT
            }
            ChatRefusal::LeaseCancelled(_) => StatusCode::GONE,
            ChatRefusal::NotParty(_) => StatusCode::FORBIDDEN,
            ChatRefusal::Invalid(_) | ChatRefusal::Proposal(_) => StatusCode::BAD_REQUEST,
        };
        ApiError::new(status, refusal.rule(), refusal.reason())
    }
}

#[derive(Serialize)]
struct MessagesBody {
    messages: Vec<magent_store::ChatMessage>,
}

/// The chat of a live copilot claim after `after`, for its person or its
/// worker; with none yet, waits up to `wait` seconds (25 at most).
async fn read_messages(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    query: Result<Query<MessagesQuery>, QueryRejection>,
) -> Result<Json<MessagesBody>, ApiError> {
    let lease = lease_id(&id)?;
    let Query(MessagesQuery { after, wait }) = query
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "invalid_query", e.body_text()))?;
    let messages = state
        .app
        .read_messages(
            &principal,
            lease,
            after,
            std::time::Duration::from_secs(wait),
        )
        .await??;
    Ok(Json(MessagesBody { messages }))
}

/// Say something in a live copilot claim's chat: the person, or the worker,
/// which may also propose a result.
async fn post_message(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let lease = lease_id(&id)?;
    let MessageBody { body, proposal } = parse(&body)?;
    let message = state
        .app
        .post_message(&principal, lease, &body, proposal)
        .await??;
    Ok((StatusCode::CREATED, Json(message)).into_response())
}

async fn heartbeat(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let lease = lease_id(&id)?;
    let VersionBody { version } = optional_body(&body)?;
    let principal = with_version(&state, principal, version).await?;
    run(
        &state,
        principal,
        Command::Heartbeat { lease },
        StatusCode::OK,
    )
    .await
}

async fn release(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let lease = lease_id(&id)?;
    empty_body(&body)?;
    run(
        &state,
        principal,
        Command::Release { lease },
        StatusCode::OK,
    )
    .await
}

async fn submit(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let lease = lease_id(&id)?;
    let SubmitBody {
        result,
        mut transcripts,
        chat,
    } = parse(&body)?;
    // Week 7, day 7: the person keeps a copilot claim's chat as its
    // transcript; the submit attaches it with the rest.
    if chat && let Some(id) = state.app.chat_transcript(&principal, lease).await?? {
        transcripts.push(id);
    }
    run_with(
        &state,
        principal,
        Command::Submit {
            lease,
            result,
            transcripts,
        },
        StatusCode::OK,
        incoming_trace(&headers),
    )
    .await
}

// ---- transcripts (D8) ------------------------------------------------------

impl From<UploadRefusal> for ApiError {
    fn from(refusal: UploadRefusal) -> Self {
        let status = match refusal {
            UploadRefusal::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            UploadRefusal::Forbidden(_) => StatusCode::FORBIDDEN,
            UploadRefusal::LeaseEnded(_) => StatusCode::CONFLICT,
            UploadRefusal::LeaseCancelled(_) => StatusCode::GONE,
            UploadRefusal::Invalid(_) => StatusCode::BAD_REQUEST,
            UploadRefusal::NotFound(_) => StatusCode::NOT_FOUND,
            UploadRefusal::NotReader(_) => StatusCode::FORBIDDEN,
        };
        ApiError::new(status, refusal.rule(), refusal.reason())
    }
}

#[derive(Serialize)]
struct TranscriptBody {
    transcript: StoredTranscript,
}

/// Upload one redacted transcript: the body is the JSON lines text, the
/// query names the `session` and how many `redactions` the CLI made. Only
/// the claim's upload token is accepted, so this route reads the bearer
/// itself rather than through [`Caller`].
async fn upload_transcript(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    query: Result<Query<UploadQuery>, QueryRejection>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let lease = lease_id(&id)?;
    let Query(UploadQuery {
        session,
        redactions,
    }) = query
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "invalid_query", e.body_text()))?;
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);
    let transcript = state
        .app
        .upload_transcript(token, lease, &session, redactions, &body)
        .await??;
    Ok((StatusCode::CREATED, Json(TranscriptBody { transcript })).into_response())
}

/// The uploads of a live claim, attached or waiting, for its holder.
async fn claim_transcripts(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
) -> Result<Json<Vec<StoredTranscript>>, ApiError> {
    let lease = lease_id(&id)?;
    Ok(Json(state.app.claim_transcripts(&principal, lease).await??))
}

/// The transcripts attached to a task, oldest first, for the readers the
/// type's `transcripts.read` rule allows (T2.4).
async fn task_transcripts(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
) -> Result<Json<Vec<StoredTranscript>>, ApiError> {
    let id = task_id(&id)?;
    if state.app.store().task(id).await?.is_none() {
        return Err(ApiError::not_found(id));
    }
    Ok(Json(state.app.task_transcripts(&principal, id).await??))
}

/// One attached transcript's file, as JSON lines.
async fn download_transcript(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id: TranscriptId = id.parse().map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_id",
            format!("{id:?} is not a transcript id"),
        )
    })?;
    let (_, bytes) = state.app.attached_transcript(&principal, id).await??;
    Ok(([(header::CONTENT_TYPE, "application/x-ndjson")], bytes).into_response())
}

// ---- registry ----------------------------------------------------------------

/// One task type as a client sees it: enough for a connector to map
/// outside work onto it (week 3, T4.2), for Claude to know what a result
/// must hold, and for the UI's New task form (week 6). Who may create,
/// claim or approve stays on the board; `can_create` says only whether the
/// caller may create one.
#[derive(Serialize)]
struct PolicyBody {
    task_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    autonomy: Autonomy,
    intake: IntakeRule,
    input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_schema: Option<Value>,
    /// The number of events in the type's policy stream: send it back as
    /// `expected_revision` to change the rung only if nobody did since.
    revision: u64,
    /// Whether the caller may create a task of the type, by the checks a
    /// create would meet, computed like `/inbox`.
    can_create: bool,
}

impl PolicyBody {
    fn new(policy: &Policy, revision: u64, can_create: bool) -> Self {
        PolicyBody {
            task_type: policy.task_type().to_owned(),
            description: policy.description().map(str::to_owned),
            autonomy: policy.autonomy(),
            intake: policy.intake().clone(),
            input_schema: policy.input_schema().source().clone(),
            output_schema: policy.output_schema().map(|s| s.source().clone()),
            revision,
            can_create,
        }
    }
}

/// Every task type, in name order, for any valid token.
async fn list_policies(
    State(state): State<ApiState>,
    Caller(principal): Caller,
) -> Result<Json<Vec<PolicyBody>>, ApiError> {
    let policies = state.app.policies();
    let revisions: BTreeMap<String, u64> = state
        .app
        .store()
        .policies()
        .await?
        .into_iter()
        .map(|r| (r.task_type, r.revision))
        .collect();
    let can_create = state.app.can_create(&principal).await?;
    Ok(Json(
        policies
            .iter()
            .map(|p| {
                PolicyBody::new(
                    p,
                    revisions.get(p.task_type()).copied().unwrap_or_default(),
                    can_create.iter().any(|t| t == p.task_type()),
                )
            })
            .collect(),
    ))
}

/// One task type: the policy document as the log holds it, every default
/// filled in, and the events of its policy stream, refusals included, so
/// the ladder's history shows who moved it, when and why.
#[derive(Serialize)]
struct PolicyDetailBody {
    policy: PolicyRecord,
    events: Vec<Event>,
}

async fn show_policy(
    State(state): State<ApiState>,
    Caller(_): Caller,
    Path(task_type): Path<String>,
) -> Result<Json<PolicyDetailBody>, ApiError> {
    let Some(policy) = state.app.store().policy(&task_type).await? else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "policy.unknown_task_type",
            format!("no policy for task type {task_type:?}"),
        ));
    };
    let events = state.app.store().policy_events(&task_type).await?;
    Ok(Json(PolicyDetailBody { policy, events }))
}

/// What an accepted policy command returns: the type's policy after it,
/// and the event it wrote.
#[derive(Serialize)]
struct PolicyCommandBody {
    policy: PolicyRecord,
    events: Vec<Event>,
}

/// `POST /policies`: the New type form, or `board policy create`, or
/// Claude's `create_task_type`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateTypeBody {
    #[serde(rename = "type")]
    name: String,
    #[serde(default)]
    description: Option<String>,
    autonomy: Autonomy,
    #[serde(default)]
    input_schema: Option<Value>,
    #[serde(default)]
    output_schema: Option<Value>,
    reason: String,
    #[serde(default)]
    channel: Option<String>,
}

/// `POST /policies/{type}/rung`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetRungBody {
    to: Autonomy,
    reason: String,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    expected_revision: Option<u64>,
}

/// Where a policy change came from: `ui` for a signed-in session, whatever
/// the body says; otherwise the body's `channel` (`cli` or `mcp`), `cli` if
/// it names none.
fn channel_of(headers: &HeaderMap, sent: Option<String>) -> String {
    if headers.get(header::AUTHORIZATION).is_none() && cookie_in(headers, SESSION_COOKIE) {
        "ui".to_owned()
    } else {
        sent.unwrap_or_else(|| "cli".to_owned())
    }
}

fn cookie_in(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .any(|(key, _)| key == name)
}

async fn create_task_type(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let CreateTypeBody {
        name,
        description,
        autonomy,
        input_schema,
        output_schema,
        reason,
        channel,
    } = parse(&body)?;
    // A name that could not name a stream or a file is malformed, not a
    // decision to record.
    check_type_name(&name)
        .map_err(|reason| ApiError::new(StatusCode::BAD_REQUEST, "invalid_request", reason))?;
    let command = Command::CreateTaskType {
        new: NewTaskType {
            name,
            description,
            autonomy,
            input_schema,
            output_schema,
        },
        reason,
        channel: channel_of(&headers, channel),
    };
    run(&state, principal, command, StatusCode::CREATED).await
}

async fn set_rung(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(task_type): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let SetRungBody {
        to,
        reason,
        channel,
        expected_revision,
    } = parse(&body)?;
    if state.app.store().policy(&task_type).await?.is_none() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "policy.unknown_task_type",
            format!("no policy for task type {task_type:?}"),
        ));
    }
    let command = Command::SetRung {
        task_type,
        to,
        reason,
        channel: channel_of(&headers, channel),
        expected_revision,
    };
    run(&state, principal, command, StatusCode::OK).await
}

/// `POST /policies/{type}/max-concurrent`: `max` a number of claims, or
/// null to take the limit away.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetMaxConcurrentBody {
    max: Option<u32>,
    reason: String,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    expected_revision: Option<u64>,
}

async fn set_max_concurrent(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(task_type): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let SetMaxConcurrentBody {
        max,
        reason,
        channel,
        expected_revision,
    } = parse(&body)?;
    if state.app.store().policy(&task_type).await?.is_none() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "policy.unknown_task_type",
            format!("no policy for task type {task_type:?}"),
        ));
    }
    let command = Command::SetMaxConcurrent {
        task_type,
        max,
        reason,
        channel: channel_of(&headers, channel),
        expected_revision,
    };
    run(&state, principal, command, StatusCode::OK).await
}

// ---- pools and demand (week 7, design decision 19) -------------------------

/// One pool as a client sees it: the pool document as the log holds it,
/// every default filled in, and its revision, to send back as
/// `expected_revision`.
#[derive(Serialize)]
struct PoolBody {
    name: String,
    pool: Value,
    revision: u64,
}

impl From<PoolRecord> for PoolBody {
    fn from(record: PoolRecord) -> Self {
        PoolBody {
            name: record.name,
            pool: record.pool,
            revision: record.revision,
        }
    }
}

/// Every pool, in name order, for any valid token.
async fn list_pools(
    State(state): State<ApiState>,
    Caller(_): Caller,
) -> Result<Json<Vec<PoolBody>>, ApiError> {
    let pools = state.app.store().pools().await?;
    Ok(Json(pools.into_iter().map(PoolBody::from).collect()))
}

/// One pool and the events of its stream, refusals included, so its
/// history shows who changed it, when, why and through which channel.
#[derive(Serialize)]
struct PoolDetailBody {
    #[serde(flatten)]
    pool: PoolBody,
    events: Vec<Event>,
}

fn unknown_pool(name: &str) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "pool.unknown",
        format!("no pool named {name:?}"),
    )
}

async fn show_pool(
    State(state): State<ApiState>,
    Caller(_): Caller,
    Path(name): Path<String>,
) -> Result<Json<PoolDetailBody>, ApiError> {
    let Some(pool) = state.app.store().pool(&name).await? else {
        return Err(unknown_pool(&name));
    };
    let events = state.app.store().pool_events(&name).await?;
    Ok(Json(PoolDetailBody {
        pool: pool.into(),
        events,
    }))
}

/// `PATCH /pools/{name}`: `changes` is a JSON merge patch over the pool
/// file, such as `{"scale": {"max": 5}}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangePoolBody {
    changes: Value,
    reason: String,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    expected_revision: Option<u64>,
}

/// What an accepted pool command returns: the pool after it, and the
/// event it wrote.
#[derive(Serialize)]
struct PoolCommandBody {
    pool: PoolRecord,
    events: Vec<Event>,
}

async fn change_pool(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let ChangePoolBody {
        changes,
        reason,
        channel,
        expected_revision,
    } = parse(&body)?;
    if state.app.store().pool(&name).await?.is_none() {
        return Err(unknown_pool(&name));
    }
    let command = Command::ChangePool {
        pool: name,
        changes,
        reason,
        channel: channel_of(&headers, channel),
        expected_revision,
    };
    run(&state, principal, command, StatusCode::OK).await
}

/// What a slot command returns: the slot's worker, what bringing it in
/// line wrote, and for a start the one-time `code` its instance joins with.
#[derive(Serialize)]
struct SlotCommandBody {
    worker: Option<Worker>,
    events: Vec<Event>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    join: Option<crate::pools::SlotJoin>,
}

/// The pool's slots, for the scaler and any valid token.
async fn pool_slots(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(name): Path<String>,
) -> Result<Json<Vec<crate::pools::SlotView>>, ApiError> {
    let Some(record) = state.app.store().pool(&name).await? else {
        return Err(unknown_pool(&name));
    };
    // A scaler token reads the slots of the pools it scales, and no
    // other: that is how a scaler learns, before it starts anything,
    // which pools to leave alone.
    if principal.scope == magent_policy::Scope::Scaler {
        let scaler = match &principal.actor {
            Actor::Scaler { name } => state.app.store().worker(&WorkerId(name.clone())).await?,
            _ => None,
        };
        magent_policy::authorize_scaler(&principal.actor, principal.scope, scaler.as_ref(), &name)
            .map_err(|denial| {
                ApiError::new(StatusCode::FORBIDDEN, denial.rule.as_str(), denial.reason)
            })?;
    }
    let pool = magent_policy::Pool::from_value(&record.pool).map_err(|err| {
        ApiError::new(
            StatusCode::CONFLICT,
            "pool.invalid",
            format!("the pool on record no longer loads: {err}"),
        )
    })?;
    Ok(Json(state.app.slots(&pool).await?))
}

/// A slot number in a path: a positive whole number.
fn slot_number(raw: &str) -> Result<u32, ApiError> {
    raw.parse::<u32>().ok().filter(|n| *n > 0).ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_path",
            format!("slot: a number from 1, not {raw:?}"),
        )
    })
}

/// `POST /pools/{name}/slots/{n}/start`: bring the slot's worker in line
/// and issue the join code its instance trades for a token.
async fn start_slot(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path((name, slot)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let slot = slot_number(&slot)?;
    if state.app.store().pool(&name).await?.is_none() {
        return Err(unknown_pool(&name));
    }
    let command = Command::StartSlot { pool: name, slot };
    run(&state, principal, command, StatusCode::CREATED).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopSlotBody {
    reason: String,
}

/// `POST /pools/{name}/slots/{n}/stop`: disable the slot's worker, which
/// revokes its token and releases its claims.
async fn stop_slot(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path((name, slot)): Path<(String, String)>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let slot = slot_number(&slot)?;
    let StopSlotBody { reason } = parse(&body)?;
    if state.app.store().pool(&name).await?.is_none() {
        return Err(unknown_pool(&name));
    }
    let command = Command::StopSlot {
        pool: name,
        slot,
        reason,
    };
    run(&state, principal, command, StatusCode::OK).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordScaleBody {
    from: u32,
    to: u32,
    queued: u64,
    wanted: u32,
}

/// `POST /pools/{name}/scaled`: the scaler's record of a scale step.
async fn record_scale(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let RecordScaleBody {
        from,
        to,
        queued,
        wanted,
    } = parse(&body)?;
    if state.app.store().pool(&name).await?.is_none() {
        return Err(unknown_pool(&name));
    }
    let command = Command::RecordScale {
        pool: name,
        from,
        to,
        queued,
        wanted,
    };
    run(&state, principal, command, StatusCode::CREATED).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CapacityBody {
    running: u32,
    fits: u32,
}

/// What a capacity report returns: the pool's share of demand with the
/// report applied, and the `pool_capped` or `pool_uncapped` it set off.
#[derive(Serialize)]
struct CapacityCommandBody {
    demand: crate::pools::PoolDemand,
    events: Vec<Event>,
}

/// `POST /pools/{name}/capacity`: the scaler's report of what the pool's
/// provider runs and has room for (week 7, day 6).
async fn report_capacity(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let CapacityBody { running, fits } = parse(&body)?;
    if state.app.store().pool(&name).await?.is_none() {
        return Err(unknown_pool(&name));
    }
    let command = Command::ReportCapacity {
        pool: name,
        running,
        fits,
    };
    run(&state, principal, command, StatusCode::OK).await
}

/// The queued and claimed work, grouped by type and requirements, with
/// the workers and pools that could take it, for any valid token.
async fn show_demand(
    State(state): State<ApiState>,
    Caller(_): Caller,
) -> Result<Json<crate::pools::Demand>, ApiError> {
    Ok(Json(state.app.demand().await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LadderQuery {
    #[serde(default, rename = "type")]
    task_type: Option<String>,
}

/// The ladder's counts and rates per task type and worker version, for any
/// valid token (week 6, design decision 13): what `board metrics --json`
/// prints, from the same function, so the UI and the CLI never disagree.
async fn ladder_metrics(
    State(state): State<ApiState>,
    Caller(_): Caller,
    query: Result<Query<LadderQuery>, QueryRejection>,
) -> Result<Json<magent_core::Metrics>, ApiError> {
    let Query(LadderQuery { task_type }) = query
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "invalid_query", e.body_text()))?;
    let mut report = state.app.store().ladder_metrics().await?;
    if let Some(only) = &task_type {
        report.retain_type(only);
    }
    Ok(Json(report))
}

// ---- web UI sessions (week 6, design decision 13) --------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignInBody {
    token: String,
}

/// What the page learns about its session: who, until when, and the CSRF
/// token for its writes. Never the session's secret, which stays in the
/// cookie.
#[derive(Serialize)]
struct SessionBody {
    worker: Worker,
    /// Whether the person is an admin person (`board serve --admin`): the
    /// page offers type, rung and worker changes only then. The board
    /// checks again on each one.
    admin: bool,
    /// The trace viewer the task page links a run's trace to
    /// (`board serve --trace-ui`), or `null` for no link.
    trace_ui: Option<String>,
    csrf_token: String,
    #[serde(with = "time::serde::rfc3339")]
    expires_at: OffsetDateTime,
}

/// The `Set-Cookie` value for a session's secret, or for removing it. The
/// cookie is `Secure` when the request came through TLS at a proxy that
/// says so (Caddy sets `X-Forwarded-Proto`); a board on loopback serves
/// plain HTTP, where browsers would drop a `Secure` cookie.
fn session_cookie(parts_secure: bool, value: &str, max_age: i64) -> HeaderValue {
    let secure = if parts_secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{SESSION_COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"
    ))
    .expect("a session cookie is a valid header value")
}

fn behind_tls(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("https"))
}

/// Sign a person in: their `human` worker's token, sent once as JSON, is
/// swapped for a session cookie. Every other token is refused 403
/// `session.people_only`; an unknown or revoked one 401. The body must be
/// `application/json`, so a cross-site form cannot sign anyone in.
async fn sign_in(
    State(state): State<ApiState>,
    ClientIp(ip): ClientIp,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    // Unknown tokens count against the address here as on any route, so
    // the sign-in page is no way around the limit.
    let ip = counts_failures(ip);
    let now = state.app.now();
    if let Some(ip) = ip
        && let Some(wait) = state.app.limits().failed_tokens.blocked(ip, now)
    {
        return Err(ApiError::rate_limited(wait));
    }
    let json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
    if !json {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid_body",
            "sign in with a JSON body: Content-Type: application/json",
        ));
    }
    let SignInBody { token } = parse(&body)?;
    let signed_in = match state.app.sign_in(token.trim()).await? {
        Ok(signed_in) => signed_in,
        Err(SignInRefusal::UnknownToken) => {
            if let Some(ip) = ip {
                state.app.limits().failed_tokens.record(ip, now);
            }
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "the board does not know this token, or it was revoked",
            ));
        }
        Err(SignInRefusal::NotAPerson(what)) => {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "session.people_only",
                format!(
                    "only a person signs in, with the token of their own human worker; this is {what}"
                ),
            ));
        }
    };
    let cookie = session_cookie(
        behind_tls(&headers),
        &signed_in.secret,
        SESSION_HOURS * 3600,
    );
    let body = SessionBody {
        admin: state.app.is_admin_person(&signed_in.worker.owner),
        trace_ui: state.app.trace_ui().map(str::to_owned),
        worker: signed_in.worker,
        csrf_token: signed_in.csrf,
        expires_at: signed_in.expires_at,
    };
    Ok((
        StatusCode::CREATED,
        [(header::SET_COOKIE, cookie), no_store()],
        Json(body),
    )
        .into_response())
}

fn no_store() -> (header::HeaderName, HeaderValue) {
    (header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
}

/// The live session a request's cookie names, or 401.
async fn session_of(
    state: &ApiState,
    parts: &Parts,
) -> Result<(String, crate::sessions::LiveSession), ApiError> {
    let unauthorized = || {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "no signed-in session: sign in with POST /session",
        )
    };
    let secret = cookie(parts, SESSION_COOKIE).ok_or_else(unauthorized)?;
    let session = state.app.session(secret).await?.ok_or_else(unauthorized)?;
    Ok((secret.to_owned(), session))
}

/// Who is signed in, and the CSRF token the page sends with its writes.
async fn show_session(
    State(state): State<ApiState>,
    request: axum::extract::Request,
) -> Result<Response, ApiError> {
    let (parts, _) = request.into_parts();
    let (_, session) = session_of(&state, &parts).await?;
    let body = SessionBody {
        admin: state.app.is_admin_person(&session.worker.owner),
        trace_ui: state.app.trace_ui().map(str::to_owned),
        worker: session.worker,
        csrf_token: session.csrf,
        expires_at: session.expires_at,
    };
    Ok(([no_store()], Json(body)).into_response())
}

/// Sign out: the session ends on the board and the cookie is cleared. Needs
/// the CSRF token, like every other write.
async fn sign_out(
    State(state): State<ApiState>,
    request: axum::extract::Request,
) -> Result<Response, ApiError> {
    let (parts, _) = request.into_parts();
    let (secret, session) = session_of(&state, &parts).await?;
    check_csrf(&parts, &session.csrf)?;
    state.app.sign_out(&secret).await?;
    let cookie = session_cookie(behind_tls(&parts.headers), "", 0);
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response())
}

fn worker_id(raw: &str) -> WorkerId {
    WorkerId::from(raw)
}

async fn register_worker(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    body: Bytes,
) -> Result<Response, ApiError> {
    let new: NewWorker = parse(&body)?;
    let command = Command::RegisterWorker(new);
    run(&state, principal, command, StatusCode::CREATED).await
}

/// Reads of the registry need a token, like task reads; any scope will do.
async fn list_workers(
    State(state): State<ApiState>,
    Caller(_): Caller,
) -> Result<Json<Vec<WorkerItem>>, ApiError> {
    let workers = state.app.store().workers().await?;
    let presence = state.app.presence();
    Ok(Json(
        workers
            .into_iter()
            .map(|worker| WorkerItem {
                seen: presence.get(&worker.id),
                worker,
            })
            .collect(),
    ))
}

async fn show_worker(
    State(state): State<ApiState>,
    Caller(_): Caller,
    Path(id): Path<String>,
) -> Result<Json<WorkerBody>, ApiError> {
    let id = worker_id(&id);
    let Some(worker) = state.app.store().worker(&id).await? else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            Rejection::WorkerNotFound.rule(),
            format!("worker {id} not found"),
        ));
    };
    let events = state.app.store().worker_events(&id).await?;
    let seen = state.app.presence().get(&id);
    Ok(Json(WorkerBody {
        worker,
        events,
        seen,
    }))
}

async fn disable_worker(
    State(state): State<ApiState>,
    Registrar { principal, .. }: Registrar,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let DisableBody { reason } = optional_body(&body)?;
    let command = Command::DisableWorker {
        worker: worker_id(&id),
        reason,
    };
    run(&state, principal, command, StatusCode::OK).await
}

async fn enable_worker(
    State(state): State<ApiState>,
    Registrar { principal, .. }: Registrar,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    empty_body(&body)?;
    let command = Command::EnableWorker {
        worker: worker_id(&id),
    };
    run(&state, principal, command, StatusCode::OK).await
}

async fn change_capabilities(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let CapabilitiesBody { capabilities } = parse(&body)?;
    let command = Command::ChangeCapabilities {
        worker: worker_id(&id),
        capabilities,
    };
    run(&state, principal, command, StatusCode::OK).await
}

/// Labels decide which tasks a worker may claim (week 7, design decision
/// 18), so only the admin scope changes them, like capabilities; a worker
/// never sets its own.
async fn change_labels(
    State(state): State<ApiState>,
    Caller(principal): Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let LabelsBody { labels, reason } = parse(&body)?;
    let command = Command::ChangeLabels {
        worker: worker_id(&id),
        labels,
        reason,
    };
    run(&state, principal, command, StatusCode::OK).await
}

async fn rotate_token(
    State(state): State<ApiState>,
    registrar: Registrar,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    empty_body(&body)?;
    let id = worker_id(&id);
    registrar.check_existing(&state, &id).await?;
    let Registrar { principal, person } = registrar;
    let command = Command::RotateToken { worker: id.clone() };
    if !person {
        return run(&state, principal, command, StatusCode::OK).await;
    }
    // From the web UI, a new token is never shown (design decision 17):
    // the old one stops working now, the new one is dropped unseen, and
    // the answer is a join code that the worker's machine trades for a
    // token of its own, as for an invite. The code is issued first: if the
    // invite is refused (an unknown or disabled worker) or fails, nothing
    // was revoked, so the worker is never left with neither a token nor a
    // code. A rotate does not touch the waiting code.
    let mut response = invite_answer(&state, principal.clone(), &id, None).await?;
    let rotated = match state.app.handle_as(principal, command).await? {
        Outcome::WorkerAccepted { events, .. } => events,
        Outcome::Refused { refusal, event } => return Err(ApiError::refused(&refusal, &event)),
        other => unreachable!("a rotate answers {other:?}"),
    };
    response.events.splice(0..0, rotated);
    Ok((StatusCode::OK, [no_store()], Json(response)).into_response())
}

// ---- remote workers (week 6, design decision 17) ---------------------------

/// `POST /workers/{id}/invite`: empty for a worker that exists, or the rest
/// of a register's body to register a new one first.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InviteBody {
    kind: magent_core::WorkerKind,
    owner: String,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    labels: Labels,
    #[serde(default = "default_version")]
    version: String,
}

fn default_version() -> String {
    "0.1.0".to_owned()
}

/// What an invite answers, once: the code, never a token.
#[derive(Serialize)]
struct InviteAnswer {
    worker: Worker,
    code: String,
    #[serde(with = "time::serde::rfc3339")]
    expires_at: OffsetDateTime,
    /// What registering a new worker wrote.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    events: Vec<Event>,
    /// The SHA-256 of the TLS proxy's certificate authority, for
    /// `board worker join --fingerprint`.
    #[serde(skip_serializing_if = "Option::is_none")]
    ca_fingerprint: Option<String>,
}

async fn invite_worker(
    State(state): State<ApiState>,
    registrar: Registrar,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let id = worker_id(&id);
    let register = if body.is_empty() {
        registrar.check_existing(&state, &id).await?;
        None
    } else {
        let InviteBody {
            kind,
            owner,
            capabilities,
            labels,
            version,
        } = parse(&body)?;
        registrar.check_target(&id, kind, &owner)?;
        Some(NewWorker {
            id: id.clone(),
            kind,
            owner,
            capabilities,
            version,
            labels,
        })
    };
    let body = invite_answer(&state, registrar.principal, &id, register).await?;
    Ok((StatusCode::CREATED, [no_store()], Json(body)).into_response())
}

/// Issue a join code for the worker, registering it first if `register`
/// describes a new one.
async fn invite_answer(
    state: &ApiState,
    principal: Principal,
    id: &WorkerId,
    register: Option<NewWorker>,
) -> Result<InviteAnswer, ApiError> {
    let invite = match state.app.invite(principal, id, register).await? {
        Ok(invite) => invite,
        Err(InviteRefusal::NotAdmin) => {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "scope",
                "only the admin token, or an admin person signed in to the web UI, invites a worker",
            ));
        }
        Err(InviteRefusal::UnknownWorker) => {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                Rejection::WorkerNotFound.rule(),
                format!("worker {id} not found; send its kind and owner to register it"),
            ));
        }
        Err(InviteRefusal::Exists) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "already_exists",
                format!("worker {id} exists; invite it with an empty body"),
            ));
        }
        Err(InviteRefusal::Disabled) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "invalid_state",
                format!("worker {id} is disabled; enable it before inviting it"),
            ));
        }
        Err(InviteRefusal::Refused { refusal, event }) => {
            return Err(ApiError::refused(&refusal, &event));
        }
    };
    Ok(InviteAnswer {
        worker: invite.worker,
        code: invite.code,
        expires_at: invite.expires_at,
        events: invite.events,
        ca_fingerprint: invite.ca_fingerprint,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinBody {
    code: String,
}

/// What a join answers, once: the worker and its new token.
#[derive(Serialize)]
struct JoinAnswer {
    worker: Worker,
    token: String,
    events: Vec<Event>,
}

/// `POST /join`: trade a join code for the worker's token. No token is
/// needed, so every try counts against the address, and an unknown, used
/// or expired code gets the same answer.
async fn join(
    State(state): State<ApiState>,
    ClientIp(ip): ClientIp,
    body: Bytes,
) -> Result<Response, ApiError> {
    // In-process callers (the tests) share one bucket rather than none.
    let key = ip.unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
    if let Err(wait) = state.app.limits().join.try_hit(key, state.app.now()) {
        return Err(ApiError::rate_limited(wait));
    }
    let JoinBody { code } = parse(&body)?;
    let code = code.trim();
    let joined = if code.starts_with(JOIN_CODE_PREFIX) {
        state.app.join(code).await?
    } else {
        Err(JoinRefusal::UnknownCode)
    };
    match joined {
        Ok(joined) => {
            let body = JoinAnswer {
                worker: joined.worker,
                token: joined.token,
                events: joined.events,
            };
            Ok((StatusCode::CREATED, [no_store()], Json(body)).into_response())
        }
        Err(JoinRefusal::UnknownCode) => Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "join.invalid_code",
            "the board does not know this join code, or it was used or expired; ask for a new invite",
        )),
        Err(JoinRefusal::Disabled) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "invalid_state",
            "the worker was disabled after the invite; the code is used up",
        )),
    }
}

/// The TLS proxy's certificate authority, as PEM, for `board worker join`
/// to check against the fingerprint the invite showed. Public: it is the
/// certificate every TLS client of the board is sent anyway.
async fn tls_root(State(state): State<ApiState>) -> Result<Response, ApiError> {
    match state.app.tls_root() {
        Some(pem) => Ok(([(header::CONTENT_TYPE, "application/x-pem-file")], pem).into_response()),
        None => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "tls.no_root",
            "this board names no certificate authority of its own (board serve --tls-root)",
        )),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerTasksQuery {
    #[serde(default)]
    limit: Option<usize>,
}

/// How many copilot requests one claim tries before it answers with the
/// queue or nothing: each refused one is moved past (week 7, day 7).
const COPILOT_CLAIM_ATTEMPTS: usize = 8;

/// How many past claims `GET /workers/{id}/tasks` answers with at most,
/// unless `?limit=` says fewer.
const MAX_PAST_CLAIMS: usize = 500;
const DEFAULT_PAST_CLAIMS: usize = 50;

/// `GET /workers/{id}/tasks`: the claims a worker holds now and the ones it
/// held before, newest first, each with how it ended, folded from the
/// events of the tasks it claimed. For any valid token, like the worker.
async fn worker_tasks(
    State(state): State<ApiState>,
    Caller(_): Caller,
    Path(id): Path<String>,
    query: Result<Query<WorkerTasksQuery>, QueryRejection>,
) -> Result<Json<magent_core::WorkerHistory>, ApiError> {
    let Query(WorkerTasksQuery { limit }) = query
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "invalid_query", e.body_text()))?;
    let id = worker_id(&id);
    if state.app.store().worker(&id).await?.is_none() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            Rejection::WorkerNotFound.rule(),
            format!("worker {id} not found"),
        ));
    }
    let events = state.app.store().worker_task_events(&id).await?;
    let mut history = magent_core::worker_history(&id, &events);
    history
        .past
        .truncate(limit.unwrap_or(DEFAULT_PAST_CLAIMS).min(MAX_PAST_CLAIMS));
    Ok(Json(history))
}
