//! T6.2: end-to-end tests. Each test starts a real `board serve` process on
//! a temp database and a free port, then drives it with the `board` CLI (as
//! separate processes) and with raw HTTP.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use assert_cmd::assert::Assert;
use serde_json::{Value, json};
use tempfile::TempDir;

const BOARD: &str = env!("CARGO_BIN_EXE_board");
const HUMAN: &str = "dev-human-gautier";
const AGENT: &str = "dev-agent-release-notes";
const TYPE: &str = "release-notes.draft";
/// How long to wait for the server to start or a lease to be swept.
const PATIENCE: Duration = Duration::from_secs(30);

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

/// A `board serve` process, killed when dropped.
struct Board {
    child: Child,
    url: String,
    db: PathBuf,
    /// The admin token the server printed at startup, if it printed one.
    admin: Option<String>,
    /// Taken by `stop`, so the database outlives the server.
    dir: Option<TempDir>,
}

impl Board {
    /// Serve the repo's policy, with its lease shortened to `lease_seconds`
    /// if given, and a sweeper that runs every 100 ms.
    fn start(lease_seconds: Option<u32>) -> Board {
        let dir = tempfile::tempdir().unwrap();
        let policies = dir.path().join("policies");
        std::fs::create_dir(&policies).unwrap();
        let file = format!("{TYPE}.yaml");
        let mut policy = std::fs::read_to_string(repo("policies").join(&file)).unwrap();
        if let Some(seconds) = lease_seconds {
            policy = policy.replacen(
                "lease_seconds: 300",
                &format!("lease_seconds: {seconds}"),
                1,
            );
            assert!(policy.contains(&format!("lease_seconds: {seconds}\n")));
        }
        std::fs::write(policies.join(file), policy).unwrap();
        Board::serve(dir, &policies, true)
    }

    /// Serve the database in `dir`, with the dev workers and tokens or
    /// without (`--no-dev-fixtures`).
    fn serve(dir: TempDir, policies: &Path, dev_fixtures: bool) -> Board {
        let db = dir.path().join("board.sqlite");
        let mut command = Command::new(BOARD);
        command
            .arg("serve")
            .arg("--db")
            .arg(&db)
            .arg("--policies")
            .arg(policies);
        if dev_fixtures {
            command
                .arg("--workers")
                .arg(repo("fixtures/workers.dev.yaml"))
                .arg("--tokens")
                .arg(repo("fixtures/tokens.dev.yaml"));
        } else {
            command.arg("--no-dev-fixtures");
        }
        let mut child = command
            .args(["--addr", "127.0.0.1:0", "--sweep-ms", "100"])
            .env("RUST_LOG", "warn")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Read stderr on a thread, so a full pipe never blocks the server,
        // and pick the admin token and the address out of their lines. The
        // admin line, when there is one, comes first.
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("[serve] {line}");
                if line.starts_with("board: admin token") || line.starts_with("board: serving ") {
                    let _ = tx.send(line);
                }
            }
        });
        let mut admin = None;
        let url = loop {
            match rx.recv_timeout(PATIENCE) {
                Ok(line) => match line.strip_prefix("board: serving ") {
                    Some(url) => break url.to_owned(),
                    None => admin = line.rsplit(' ').next().map(str::to_owned),
                },
                Err(_) => {
                    let _ = child.kill();
                    panic!("board serve did not start; see its [serve] output above");
                }
            }
        };
        Board {
            child,
            url,
            db,
            admin,
            dir: Some(dir),
        }
    }

    /// A `board` client command against this server, acting with `token`.
    fn cli(&self, token: &str, args: &[&str]) -> assert_cmd::Command {
        let mut cmd = assert_cmd::Command::new(BOARD);
        cmd.args(args)
            .env("BOARD_URL", &self.url)
            .env("BOARD_TOKEN", token)
            .timeout(PATIENCE);
        cmd
    }

    /// Run a client command with `--json` that must succeed; its answer.
    fn json(&self, token: &str, args: &[&str]) -> Value {
        let mut args = args.to_vec();
        args.push("--json");
        let out = self.cli(token, &args).assert().success();
        stdout_json(&out)
    }

    fn task(&self, id: &str) -> Value {
        self.json(HUMAN, &["task", "show", id])
    }

    fn events(&self, id: &str) -> Vec<Value> {
        let events = self.json(HUMAN, &["task", "events", id]);
        events.as_array().unwrap().clone()
    }

    /// `board replay --check` on this server's database.
    fn replay_check(&self) -> Assert {
        assert_cmd::Command::new(BOARD)
            .arg("replay")
            .arg("--check")
            .arg("--db")
            .arg(&self.db)
            .timeout(PATIENCE)
            .assert()
    }

    /// Raw HTTP: one request, its status and JSON body (`Null` if empty).
    fn http(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (u16, Value) {
        let url = format!("{}{path}", self.url);
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let mut request = reqwest::Client::new().request(method, url);
                if let Some(token) = token {
                    request = request.bearer_auth(token);
                }
                if let Some(body) = body {
                    request = request.json(&body);
                }
                let response = request.send().await.unwrap();
                let status = response.status().as_u16();
                let bytes = response.bytes().await.unwrap();
                let body = if bytes.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_slice(&bytes).unwrap()
                };
                (status, body)
            })
    }

    /// Kill the server; the database stays until the returned dir drops.
    fn stop(mut self) -> (TempDir, PathBuf) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        (self.dir.take().unwrap(), self.db.clone())
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn stdout_json(out: &Assert) -> Value {
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("stdout is not one JSON value ({e}): {stdout:?}"))
}

fn stderr(out: &Assert) -> String {
    String::from_utf8_lossy(&out.get_output().stderr).into_owned()
}

fn event_types(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|e| e["kind"]["type"].as_str().unwrap())
        .collect()
}

fn create(board: &Board, range: &str) -> String {
    let reply = board.json(
        HUMAN,
        &[
            "task",
            "create",
            "--type",
            TYPE,
            "--input",
            &format!("range={range}"),
        ],
    );
    reply["task"]["id"].as_str().unwrap().to_owned()
}

/// D4: create, update, cancel and comment over HTTP and with `board task`.
#[test]
fn cli_task_lifecycle() {
    let board = Board::start(None);

    // The Definition of done's own example, in human output.
    let out = board
        .cli(
            HUMAN,
            &[
                "task",
                "create",
                "--type",
                TYPE,
                "--input",
                "range=v1.2..v1.3",
            ],
        )
        .assert()
        .success();
    let line = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(line.starts_with("created "), "{line}");
    assert!(line.contains("queued"), "{line}");
    let id = line.split_whitespace().nth(1).unwrap().to_owned();

    let task = board.task(&id);
    assert_eq!(task["inputs"], json!({ "range": "v1.2..v1.3" }));
    assert_eq!(task["source"]["system"], "cli");
    assert_eq!(
        task["created_by"],
        json!({ "kind": "human", "id": "gautier", "worker": "gautier" })
    );
    assert_eq!(task["version"], 1);

    // Update: inputs merge into the current ones, the version is read first.
    let reply = board.json(
        HUMAN,
        &[
            "task",
            "update",
            &id,
            "--title",
            "Notes for 1.3",
            "--priority",
            "5",
            "--input-json",
            "langs=[\"fr\"]",
        ],
    );
    assert_eq!(reply["task"]["title"], "Notes for 1.3");
    assert_eq!(reply["task"]["priority"], 5);
    assert_eq!(
        reply["task"]["inputs"],
        json!({ "range": "v1.2..v1.3", "langs": ["fr"] })
    );
    assert_eq!(reply["task"]["version"], 2);

    // A stale expected version is refused with 409 and recorded.
    let out = board
        .cli(
            HUMAN,
            &[
                "task",
                "update",
                &id,
                "--title",
                "x",
                "--expected-version",
                "1",
            ],
        )
        .assert()
        .failure()
        .code(1);
    assert!(
        stderr(&out).contains("409 version_conflict"),
        "{}",
        stderr(&out)
    );

    // Inputs that break the type's schema are refused with 400.
    let out = board
        .cli(HUMAN, &["task", "update", &id, "--input", "range=nope"])
        .assert()
        .failure();
    assert!(
        stderr(&out).contains("400 policy.input_schema"),
        "{}",
        stderr(&out)
    );

    // An agent may not create this type: 403, recorded.
    let out = board
        .cli(
            AGENT,
            &["task", "create", "--type", TYPE, "--input", "range=v1..v2"],
        )
        .assert()
        .failure();
    assert!(stderr(&out).contains("403 policy."), "{}", stderr(&out));

    let reply = board.json(HUMAN, &["task", "comment", &id, "ship it"]);
    assert_eq!(reply["task"]["version"], 3);

    let listed = board.json(
        HUMAN,
        &["task", "list", "--state", "queued", "--type", TYPE],
    );
    let ids: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [id.as_str()]);

    let reply = board.json(HUMAN, &["task", "cancel", &id, "--reason", "superseded"]);
    assert_eq!(reply["task"]["state"], "cancelled");
    assert_eq!(
        event_types(&board.events(&id)),
        [
            "task_created",
            "task_updated",
            "command_rejected",
            "command_rejected",
            "comment_added",
            "task_cancelled"
        ]
    );

    // Raw HTTP: a repeated idempotency key returns the first task.
    let body = json!({
        "task_type": TYPE, "title": "by http", "inputs": { "range": "v2.0..v2.1" },
        "source": { "system": "e2e" }, "idempotency_key": "e2e:1",
    });
    let (status, first) = board.http("POST", "/tasks", Some(HUMAN), Some(body.clone()));
    assert_eq!(status, 201);
    let (status, again) = board.http("POST", "/tasks", Some(HUMAN), Some(body));
    assert_eq!(status, 200);
    assert_eq!(again["task"]["id"], first["task"]["id"]);
    assert_eq!(again["events"], json!([]));
    // The CLI reports the same key as the existing task.
    let out = board
        .cli(
            HUMAN,
            &[
                "task",
                "create",
                "--type",
                TYPE,
                "--input",
                "range=v2.0..v2.1",
                "--idempotency-key",
                "e2e:1",
            ],
        )
        .assert()
        .success();
    let line = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(
        line.starts_with(&format!(
            "existing {}",
            first["task"]["id"].as_str().unwrap()
        )),
        "{line}"
    );

    // No token, or an unknown one: 401, and the CLI says so.
    let (status, error) = board.http("GET", "/tasks", None, None);
    assert_eq!(status, 401);
    assert_eq!(error["error"]["rule"], "unauthorized");
    let out = board
        .cli("not-a-token", &["task", "list"])
        .assert()
        .failure();
    assert!(
        stderr(&out).contains("401 unauthorized"),
        "{}",
        stderr(&out)
    );

    // The projection matches the log, live and after the server stops.
    board.replay_check().success();
    let (_dir, db) = board.stop();
    assert_cmd::Command::new(BOARD)
        .arg("replay")
        .arg("--check")
        .arg("--db")
        .arg(&db)
        .assert()
        .success();
}

/// D2 over the CLI: claim, heartbeat, submit (L2 waits for approval),
/// release, and a claim of an empty queue.
#[test]
fn cli_lease_lifecycle() {
    let board = Board::start(None);
    let id = create(&board, "v1.2..v1.3");

    let reply = board.json(AGENT, &["claim", "--type", TYPE]);
    assert_eq!(reply["task"]["id"], id.as_str());
    assert_eq!(reply["task"]["state"], "claimed");
    let lease = reply["lease"]["id"].as_str().unwrap().to_owned();

    // A claimed task is frozen.
    let out = board
        .cli(HUMAN, &["task", "update", &id, "--title", "x"])
        .assert()
        .failure();
    assert!(
        stderr(&out).contains("409 invalid_state"),
        "{}",
        stderr(&out)
    );

    let reply = board.json(AGENT, &["heartbeat", &lease]);
    assert_eq!(reply["task"]["state"], "in_progress");

    // A result that breaks the output schema is refused; the lease stays.
    let out = board
        .cli(AGENT, &["submit", &lease, "--result", "{}"])
        .assert()
        .failure();
    assert!(stderr(&out).contains("400 "), "{}", stderr(&out));

    let reply = board.json(
        AGENT,
        &["submit", &lease, "--result", r##"{"markdown":"# 1.3"}"##],
    );
    assert_eq!(reply["task"]["state"], "awaiting_approval");
    assert_eq!(reply["task"]["holder"], Value::Null);

    // Release hands a task back to the queue.
    let other = create(&board, "v1.3..v1.4");
    let reply = board.json(AGENT, &["claim", &other]);
    let lease = reply["lease"]["id"].as_str().unwrap().to_owned();
    let reply = board.json(AGENT, &["release", &lease]);
    assert_eq!(reply["task"]["state"], "queued");

    // A human may not claim: the policy's claim rule names agents only.
    let out = board.cli(HUMAN, &["claim", &other]).assert().failure();
    assert!(stderr(&out).contains("403 policy."), "{}", stderr(&out));

    // Nothing queued of the type: exit 0, nothing on stdout.
    board.json(AGENT, &["claim", "--type", TYPE]);
    let out = board
        .cli(AGENT, &["claim", "--type", TYPE])
        .assert()
        .success();
    assert!(out.get_output().stdout.is_empty());
    assert!(stderr(&out).contains("nothing to claim"));

    board.replay_check().success();
}

/// D2: a worker killed mid-task loses its lease, and the task goes back to
/// the queue for the next worker.
#[test]
fn killed_worker_releases_task() {
    let board = Board::start(Some(2));
    let id = create(&board, "v1.2..v1.3");

    // The worker: `board claim --hold` heartbeats every third of the lease.
    let mut worker = Command::new(BOARD)
        .args(["claim", "--type", TYPE, "--hold", "--json"])
        .env("BOARD_URL", &board.url)
        .env("BOARD_TOKEN", AGENT)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let claimed = first_line(worker.stdout.take().unwrap());
    let claimed: Value = serde_json::from_str(&claimed).unwrap();
    assert_eq!(claimed["task"]["id"], id.as_str());
    let lease = claimed["lease"]["id"].as_str().unwrap().to_owned();

    // Alive and heartbeating, it keeps the task past the 2-second lease.
    thread::sleep(Duration::from_secs(4));
    let task = board.task(&id);
    assert_eq!(task["state"], "in_progress", "{task}");
    assert_eq!(task["holder"], "release-notes-agent");

    // Killed outright: no release, no more heartbeats.
    worker.kill().unwrap();
    worker.wait().unwrap();

    let deadline = Instant::now() + PATIENCE;
    while board.task(&id)["state"] != "queued" {
        assert!(
            Instant::now() < deadline,
            "the task never went back to the queue"
        );
        thread::sleep(Duration::from_millis(200));
    }
    let events = board.events(&id);
    let expired = events.last().unwrap();
    assert_eq!(expired["kind"]["type"], "lease_expired");
    assert_eq!(expired["kind"]["lease"], lease.as_str());
    assert_eq!(expired["actor"], json!({ "kind": "system" }));
    assert!(expired["kind"]["last_heartbeat"].is_string());
    assert_eq!(
        event_types(&events),
        [
            "task_created",
            "task_claimed",
            "task_started",
            "lease_expired"
        ]
    );

    // The dead worker's lease is gone; the next claim gets the task anew.
    let out = board.cli(AGENT, &["heartbeat", &lease]).assert().failure();
    assert!(
        stderr(&out).contains("409 lease_mismatch"),
        "{}",
        stderr(&out)
    );
    let reply = board.json(AGENT, &["claim", "--type", TYPE]);
    assert_eq!(reply["task"]["id"], id.as_str());
    assert_ne!(reply["lease"]["id"], lease.as_str());

    board.replay_check().success();
}

/// T3.1 through the binary: a broken policy stops `board serve` before it
/// serves anything, naming the file.
#[test]
fn serve_refuses_a_broken_policy() {
    let dir = tempfile::tempdir().unwrap();
    let policies = dir.path().join("policies");
    std::fs::create_dir(&policies).unwrap();
    std::fs::write(
        policies.join(format!("{TYPE}.yaml")),
        "type: [not, a, string]\n",
    )
    .unwrap();
    let out = assert_cmd::Command::new(BOARD)
        .arg("serve")
        .arg("--db")
        .arg(dir.path().join("board.sqlite"))
        .arg("--policies")
        .arg(&policies)
        .arg("--workers")
        .arg(repo("fixtures/workers.dev.yaml"))
        .arg("--tokens")
        .arg(repo("fixtures/tokens.dev.yaml"))
        .args(["--addr", "127.0.0.1:0"])
        .timeout(PATIENCE)
        .assert()
        .failure();
    let err = stderr(&out);
    assert!(err.contains(&format!("{TYPE}.yaml")), "{err}");
    assert!(!err.contains("serving"), "{err}");
    assert!(!dir.path().join("board.sqlite").exists());
}

/// `board replay --check` fails on a database whose table drifted from the
/// log, and `--rebuild` repairs it.
#[test]
fn replay_check_catches_a_drifted_table() {
    let board = Board::start(None);
    let id = create(&board, "v1.2..v1.3");
    let (_dir, db) = board.stop();

    // Drift the projection behind the log's back.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(drift(&db, &id));

    let out = assert_cmd::Command::new(BOARD)
        .arg("replay")
        .arg("--check")
        .arg("--db")
        .arg(&db)
        .assert()
        .failure();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(
        stdout.contains(&format!("changed (differs from the log): {id}")),
        "{stdout}"
    );

    assert_cmd::Command::new(BOARD)
        .arg("replay")
        .arg("--rebuild")
        .arg("--db")
        .arg(&db)
        .assert()
        .success();
    assert_cmd::Command::new(BOARD)
        .arg("replay")
        .arg("--check")
        .arg("--db")
        .arg(&db)
        .assert()
        .success();
}

fn first_line(stdout: ChildStdout) -> String {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    rx.recv_timeout(PATIENCE)
        .expect("the worker printed no lease")
}

/// Change a task's title in the `tasks` table without an event.
async fn drift(db: &Path, id: &str) {
    use sqlx::ConnectOptions;
    let mut conn = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(db)
        .connect()
        .await
        .unwrap();
    let done = sqlx::query("UPDATE tasks SET title = 'tampered' WHERE id = ?")
        .bind(id)
        .execute(&mut conn)
        .await
        .unwrap();
    assert_eq!(done.rows_affected(), 1);
}

/// Week 2 T1.2 through the binary: the first `board serve` on a database
/// prints one admin token, which works; a second start prints none, and
/// the same token still works. Without the dev fixtures, the dev tokens
/// are unknown (401).
#[test]
fn the_first_start_prints_one_admin_token() {
    let dir = tempfile::tempdir().unwrap();
    let policies = repo("policies");
    let board = Board::serve(dir, &policies, false);
    let admin = board.admin.clone().expect("the first start prints a token");
    assert!(admin.starts_with("mgt_"), "{admin}");
    assert_eq!(admin.len(), "mgt_".len() + 64);

    let (status, tasks) = board.http("GET", "/tasks", Some(&admin), None);
    assert_eq!(status, 200);
    assert_eq!(tasks, json!([]));
    let (status, body) = board.http("GET", "/tasks", Some(HUMAN), None);
    assert_eq!(status, 401, "{body}");

    // The token is nowhere in the database: only its hash.
    let (dir, db) = board.stop();
    let bytes = std::fs::read(&db).unwrap();
    let needle = admin.as_bytes();
    assert!(!bytes.windows(needle.len()).any(|w| w == needle));

    let again = Board::serve(dir, &policies, false);
    assert_eq!(again.admin, None, "a second start prints no token");
    let (status, _) = again.http("GET", "/tasks", Some(&admin), None);
    assert_eq!(status, 200);
}

/// Week 2 T1.3 through the binary: a connector token creates tasks but
/// may not claim them (403, recorded), and an unknown token is a 401.
#[test]
fn tokens_are_scoped_through_the_binary() {
    let board = Board::start(None);
    let id = create(&board, "v1.2..v1.3");
    let out = board
        .cli("dev-connector-github", &["claim", &id])
        .assert()
        .failure();
    let err = stderr(&out);
    assert!(err.contains("403 policy.scope"), "{err}");
    let events = board.events(&id);
    let last = events.last().unwrap();
    assert_eq!(last["kind"]["rule"], "policy.scope");

    let out = board
        .cli("mgt_not-issued", &["task", "list"])
        .assert()
        .failure();
    assert!(stderr(&out).contains("401"), "{}", stderr(&out));
    board.replay_check().success();
}
