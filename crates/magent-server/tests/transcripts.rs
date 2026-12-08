//! Week 2, T6.1 and T6.3: session transcripts over HTTP (D8). A person's
//! claim gets an upload token for that claim only; uploads wait on the
//! claim until the submit confirms them, and every other upload of the
//! claim is deleted when it ends.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::{TYPE, Tokens, new_worker, register, register_workers, repo};
use http_body_util::BodyExt;
use magent_core::WorkerKind;
use magent_server::{App, Config, FakeClock, router};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use tower::ServiceExt;

const TRANSCRIPT: &str = "{\"type\":\"user\",\"message\":\"[REDACTED:github]\"}\n";

struct Api {
    router: Router,
    app: App,
    tokens: Tokens,
    admin: String,
    /// gautier's record that may claim: a person at the CLI.
    desk: String,
    data: PathBuf,
    _dir: TempDir,
}

/// The repo policy, with people allowed to claim through `gautier-desk`.
async fn api() -> Api {
    let dir = tempfile::tempdir().unwrap();
    let policies = dir.path().join("policies");
    std::fs::create_dir(&policies).unwrap();
    let file = format!("{TYPE}.yaml");
    let policy = std::fs::read_to_string(repo("policies").join(&file))
        .unwrap()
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
    let data = dir.path().join("board.data");
    let config = Config {
        database: dir.path().join("board.sqlite"),
        policies,
        data_dir: data.clone(),
    };
    let app = App::open(&config, clock).await.unwrap();
    let admin = app.bootstrap_admin().await.unwrap().unwrap();
    let tokens = register_workers(&app).await;
    let desk = register(&app, new_worker("gautier-desk", WorkerKind::Human, &[TYPE])).await;
    Api {
        router: router(app.clone()),
        app,
        tokens,
        admin,
        desk,
        data,
        _dir: dir,
    }
}

impl Api {
    async fn raw(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Body,
    ) -> (StatusCode, Vec<u8>) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let response = self
            .router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, bytes.to_vec())
    }

    async fn call(
        &self,
        method: Method,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let body = body.map_or_else(Body::empty, |json| Body::from(json.to_string()));
        let (status, bytes) = self.raw(method, uri, Some(token), body).await;
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, json)
    }

    async fn post(&self, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call(Method::POST, uri, token, body).await
    }

    async fn create(&self, range: &str) -> String {
        let task = json!({
            "task_type": TYPE,
            "title": format!("Release notes for {range}"),
            "inputs": {"range": range},
            "source": {"system": "cli"},
        });
        let (status, body) = self.post("/tasks", &self.tokens.human, Some(task)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["task"]["id"].as_str().unwrap().to_owned()
    }

    /// Claim `id` as the holder of `token`: the lease, and the upload
    /// token if the claim came with one.
    async fn claim(&self, id: &str, token: &str) -> (String, Option<String>) {
        let (status, body) = self.post(&format!("/tasks/{id}/claim"), token, None).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let lease = body["lease"]["id"].as_str().unwrap().to_owned();
        let upload = body["upload"]["token"].as_str().map(str::to_owned);
        (lease, upload)
    }

    async fn upload(
        &self,
        lease: &str,
        token: Option<&str>,
        session: &str,
        text: &str,
    ) -> (StatusCode, Value) {
        let uri = format!("/leases/{lease}/transcripts?session={session}&redactions=1");
        let (status, bytes) = self
            .raw(Method::POST, &uri, token, Body::from(text.to_owned()))
            .await;
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// A refusal: the status and the rule it names.
    #[track_caller]
    fn refused(&self, (status, body): (StatusCode, Value), want: StatusCode, rule: &str) {
        assert_eq!(status, want, "{body}");
        assert_eq!(body["error"]["rule"], rule, "{body}");
    }

    /// Every transcript file under the data dir.
    fn files(&self) -> Vec<PathBuf> {
        fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.push(path);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.data, &mut out);
        out.sort();
        out
    }
}

/// T6.1: only the claim's own upload token uploads to it. No token, an
/// unknown one, the claimer's worker token, the admin token and another
/// claim's upload token are all refused, and none writes a file or an
/// event. Agents' claims get no upload token at all.
#[tokio::test]
async fn transcript_upload_needs_claim_scoped_token() {
    let api = api().await;
    let first = api.create("v1.2..v1.3").await;
    let second = api.create("v1.3..v1.4").await;
    let third = api.create("v1.4..v1.5").await;
    let (lease, upload) = api.claim(&first, &api.desk).await;
    let upload = upload.expect("a person's claim comes with an upload token");
    assert!(upload.starts_with("mgu_"), "{upload}");
    let (other_lease, other_upload) = api.claim(&second, &api.desk).await;
    let other_upload = other_upload.unwrap();
    let (_, agent_upload) = api.claim(&third, &api.tokens.agent).await;
    assert_eq!(agent_upload, None, "an agent's claim has no transcripts");
    let events_before = api.app.store().log().await.unwrap().len();

    let s = "session-1";
    api.refused(
        api.upload(&lease, None, s, TRANSCRIPT).await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
    );
    api.refused(
        api.upload(&lease, Some("mgu_not-a-token"), s, TRANSCRIPT)
            .await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
    );
    for board_token in [&api.desk, &api.admin, &api.tokens.agent] {
        api.refused(
            api.upload(&lease, Some(board_token), s, TRANSCRIPT).await,
            StatusCode::FORBIDDEN,
            "upload_scope",
        );
    }
    api.refused(
        api.upload(&lease, Some(&other_upload), s, TRANSCRIPT).await,
        StatusCode::FORBIDDEN,
        "upload_scope",
    );
    // The right token, but a session name that could be a path, or nothing.
    api.refused(
        api.upload(&lease, Some(&upload), "..%2Fescape", TRANSCRIPT)
            .await,
        StatusCode::BAD_REQUEST,
        "invalid_input",
    );
    api.refused(
        api.upload(&lease, Some(&upload), s, "").await,
        StatusCode::BAD_REQUEST,
        "invalid_input",
    );
    assert!(api.files().is_empty(), "{:?}", api.files());

    // The claim's own token: 201, one file, still no event.
    let (status, body) = api.upload(&lease, Some(&upload), s, TRANSCRIPT).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["transcript"]["session"], s);
    assert_eq!(body["transcript"]["task"], first.as_str());
    assert_eq!(body["transcript"]["lease"], lease.as_str());
    assert_eq!(body["transcript"]["bytes"], TRANSCRIPT.len());
    assert_eq!(body["transcript"]["redactions"], 1);
    assert_eq!(body["transcript"]["attached_at"], Value::Null);
    assert_eq!(api.files().len(), 1);
    let file = std::fs::read_to_string(&api.files()[0]).unwrap();
    assert_eq!(file, TRANSCRIPT);
    let path = api.files()[0].to_string_lossy().replace('\\', "/");
    assert!(
        path.contains(&format!("transcripts/{first}/{lease}/")),
        "{path}"
    );
    assert_eq!(api.app.store().log().await.unwrap().len(), events_before);

    // The other claim's token works on its own claim.
    let (status, _) = api
        .upload(&other_lease, Some(&other_upload), s, TRANSCRIPT)
        .await;
    assert_eq!(status, StatusCode::CREATED);

    // Only the holder (or the admin) lists a claim's uploads.
    let uri = format!("/leases/{lease}/transcripts");
    let (status, listed) = api.call(Method::GET, &uri, &api.desk, None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed.as_array().unwrap().len(), 1);
    let (status, _) = api.call(Method::GET, &uri, &api.admin, None).await;
    assert_eq!(status, StatusCode::OK);
    api.refused(
        api.call(Method::GET, &uri, &api.tokens.agent, None).await,
        StatusCode::FORBIDDEN,
        "upload_scope",
    );
}

/// T6.3 on the server: the submit attaches only the transcripts it lists,
/// each writing `transcript_attached` before `result_submitted`; the rest
/// are deleted. A claim that ends otherwise (release, cancel) deletes all of
/// its waiting uploads, and its token stops working (409, or 410 after a
/// cancel).
#[tokio::test]
async fn submit_attaches_confirmed_transcripts_and_drops_the_rest() {
    let api = api().await;
    let task = api.create("v1.2..v1.3").await;
    let (lease, upload) = api.claim(&task, &api.desk).await;
    let upload = upload.unwrap();

    let mut ids = Vec::new();
    for session in ["keep", "drop"] {
        let (status, body) = api.upload(&lease, Some(&upload), session, TRANSCRIPT).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        ids.push(body["transcript"]["id"].as_str().unwrap().to_owned());
    }
    // A second upload of a session replaces the first.
    let (status, body) = api
        .upload(&lease, Some(&upload), "keep", "{\"again\":1}\n")
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    ids[0] = body["transcript"]["id"].as_str().unwrap().to_owned();
    assert_eq!(api.files().len(), 2);

    // A transcript that is not this claim's is refused, and nothing lands.
    let (status, body) = api
        .post(
            &format!("/leases/{lease}/submit"),
            &api.desk,
            Some(json!({"result": {"markdown": "# v1.3"}, "transcripts": ["01KC9ZQ7H3M2N4P5R6S7T8V9W0"]})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(api.files().len(), 2);

    let (status, body) = api
        .post(
            &format!("/leases/{lease}/submit"),
            &api.desk,
            Some(json!({"result": {"markdown": "# v1.3"}, "transcripts": [ids[0]]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let types: Vec<&str> = body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"]["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["transcript_attached", "result_submitted"]);
    assert_eq!(body["events"][0]["kind"]["session"], "keep");
    assert_eq!(body["events"][0]["kind"]["transcript"], ids[0].as_str());
    assert_eq!(body["task"]["state"], "awaiting_approval");
    // The confirmed file stays, the other is gone.
    assert_eq!(api.files().len(), 1);

    // Reviewers find it on the task and read it.
    let (status, listed) = api
        .call(
            Method::GET,
            &format!("/tasks/{task}/transcripts"),
            &api.tokens.human,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["session"], "keep");
    assert!(listed[0]["attached_at"].is_string());
    let (status, bytes) = api
        .raw(
            Method::GET,
            &format!("/transcripts/{}", ids[0]),
            Some(&api.tokens.human),
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"{\"again\":1}\n");
    // The dropped one is not readable.
    let (status, _) = api
        .raw(
            Method::GET,
            &format!("/transcripts/{}", ids[1]),
            Some(&api.tokens.human),
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The claim ended: its token uploads nothing more.
    api.refused(
        api.upload(&lease, Some(&upload), "late", TRANSCRIPT).await,
        StatusCode::CONFLICT,
        "lease_mismatch",
    );

    // A released claim drops its uploads.
    let other = api.create("v1.3..v1.4").await;
    let (lease, upload) = api.claim(&other, &api.desk).await;
    let upload = upload.unwrap();
    api.upload(&lease, Some(&upload), "s", TRANSCRIPT).await;
    assert_eq!(api.files().len(), 2);
    let (status, _) = api
        .post(&format!("/leases/{lease}/release"), &api.desk, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(api.files().len(), 1);

    // A cancelled claim drops them too.
    let (lease, upload) = api.claim(&other, &api.desk).await;
    let upload = upload.unwrap();
    let (status, _) = api.upload(&lease, Some(&upload), "s", TRANSCRIPT).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = api
        .post(&format!("/tasks/{other}/cancel"), &api.tokens.human, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(api.files().len(), 1);

    let diff = api.app.store().check_projection().await.unwrap();
    assert!(diff.is_empty(), "projection differs from the log: {diff:?}");
}

/// A claim cancelled under its holder: a late upload, and a listing of the
/// claim's uploads, learn that the task was cancelled (410).
#[tokio::test]
async fn an_upload_to_a_cancelled_claim_is_refused() {
    let api = api().await;
    let task = api.create("v1.2..v1.3").await;
    let (lease, upload) = api.claim(&task, &api.desk).await;
    let upload = upload.unwrap();
    let (status, _) = api
        .post(&format!("/tasks/{task}/cancel"), &api.tokens.human, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    api.refused(
        api.upload(&lease, Some(&upload), "s", TRANSCRIPT).await,
        StatusCode::GONE,
        "lease_cancelled",
    );
    api.refused(
        api.call(
            Method::GET,
            &format!("/leases/{lease}/transcripts"),
            &api.desk,
            None,
        )
        .await,
        StatusCode::GONE,
        "lease_cancelled",
    );
    assert!(api.files().is_empty());
}
