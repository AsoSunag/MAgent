//! T6.2: end-to-end tests. Each test starts a real `board serve` process on
//! a temp database and a free port, then drives it with the `board` CLI (as
//! separate processes) and with raw HTTP.

use std::ffi::OsStr;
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
    /// The tokens `board worker register` printed for the release notes
    /// agent, a person and a connector; empty until `start` registers them.
    agent: String,
    human: String,
    connector: String,
    /// Taken by `stop`, so the database outlives the server.
    dir: Option<TempDir>,
}

impl Board {
    /// Serve the repo's policy, with its lease shortened to `lease_seconds`
    /// if given, and a sweeper that runs every 100 ms.
    fn start(lease_seconds: Option<u32>) -> Board {
        Board::start_with(lease_seconds, |policy| policy)
    }

    /// [`Board::start`] with the policy changed by `edit` first.
    fn start_with(lease_seconds: Option<u32>, edit: impl FnOnce(String) -> String) -> Board {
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
        let policy = edit(policy);
        std::fs::write(policies.join(file), policy).unwrap();
        let mut board = Board::serve(dir, &policies);
        board.agent = board.register(&[
            "--id",
            "release-notes-agent",
            "--kind",
            "agent",
            "--can",
            TYPE,
        ]);
        board.human = board.register(&["--id", "gautier", "--kind", "human"]);
        board.connector = board.register(&["--id", "github", "--kind", "connector"]);
        board
    }

    /// Register a worker owned by gautier with `board worker register`, as
    /// the admin; return the token it printed.
    fn register(&self, args: &[&str]) -> String {
        let admin = self
            .admin
            .clone()
            .expect("a new board printed its admin token");
        let mut all = vec!["worker", "register", "--owner", "gautier"];
        all.extend_from_slice(args);
        let reply = self.json(&admin, &all);
        reply["token"]
            .as_str()
            .expect("register prints a token")
            .to_owned()
    }

    /// Serve the database in `dir`, with no workers but those it holds.
    fn serve(dir: TempDir, policies: &Path) -> Board {
        Board::serve_with(dir, policies, &[])
    }

    /// [`Board::serve`] with more `board serve` arguments.
    fn serve_with(dir: TempDir, policies: &Path, extra: &[&OsStr]) -> Board {
        let db = dir.path().join("board.sqlite");
        let mut command = Command::new(BOARD);
        command
            .arg("serve")
            .arg("--db")
            .arg(&db)
            .arg("--policies")
            .arg(policies)
            .args(extra);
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
            agent: String::new(),
            human: String::new(),
            connector: String::new(),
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
        self.json(&self.human, &["task", "show", id])
    }

    fn events(&self, id: &str) -> Vec<Value> {
        let events = self.json(&self.human, &["task", "events", id]);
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
                // The binary installs its TLS provider in main; a test
                // process has to do the same before building a client.
                let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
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
        &board.human,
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
            &board.human,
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
        &board.human,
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
            &board.human,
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
        .cli(
            &board.human,
            &["task", "update", &id, "--input", "range=nope"],
        )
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
            &board.agent,
            &["task", "create", "--type", TYPE, "--input", "range=v1..v2"],
        )
        .assert()
        .failure();
    assert!(stderr(&out).contains("403 policy."), "{}", stderr(&out));

    let reply = board.json(&board.human, &["task", "comment", &id, "ship it"]);
    assert_eq!(reply["task"]["version"], 3);

    let listed = board.json(
        &board.human,
        &["task", "list", "--state", "queued", "--type", TYPE],
    );
    let ids: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [id.as_str()]);

    let reply = board.json(
        &board.human,
        &["task", "cancel", &id, "--reason", "superseded"],
    );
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
    let (status, first) = board.http("POST", "/tasks", Some(&board.human), Some(body.clone()));
    assert_eq!(status, 201);
    let (status, again) = board.http("POST", "/tasks", Some(&board.human), Some(body));
    assert_eq!(status, 200);
    assert_eq!(again["task"]["id"], first["task"]["id"]);
    assert_eq!(again["events"], json!([]));
    // The CLI reports the same key as the existing task.
    let out = board
        .cli(
            &board.human,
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

    let reply = board.json(&board.agent, &["claim", "--type", TYPE]);
    assert_eq!(reply["task"]["id"], id.as_str());
    assert_eq!(reply["task"]["state"], "claimed");
    let lease = reply["lease"]["id"].as_str().unwrap().to_owned();

    // A claimed task is frozen.
    let out = board
        .cli(&board.human, &["task", "update", &id, "--title", "x"])
        .assert()
        .failure();
    assert!(
        stderr(&out).contains("409 invalid_state"),
        "{}",
        stderr(&out)
    );

    let reply = board.json(&board.agent, &["heartbeat", &lease]);
    assert_eq!(reply["task"]["state"], "in_progress");

    // A result that breaks the output schema is refused; the lease stays.
    let out = board
        .cli(&board.agent, &["submit", &lease, "--result", "{}"])
        .assert()
        .failure();
    assert!(stderr(&out).contains("400 "), "{}", stderr(&out));

    let reply = board.json(
        &board.agent,
        &["submit", &lease, "--result", r##"{"markdown":"# 1.3"}"##],
    );
    assert_eq!(reply["task"]["state"], "awaiting_approval");
    assert_eq!(reply["task"]["holder"], Value::Null);

    // Release hands a task back to the queue.
    let other = create(&board, "v1.3..v1.4");
    let reply = board.json(&board.agent, &["claim", &other]);
    let lease = reply["lease"]["id"].as_str().unwrap().to_owned();
    let reply = board.json(&board.agent, &["release", &lease]);
    assert_eq!(reply["task"]["state"], "queued");

    // A person may not claim this type: the repo policy names agents only.
    let out = board
        .cli(&board.human, &["claim", &other])
        .assert()
        .failure();
    assert!(stderr(&out).contains("403 policy."), "{}", stderr(&out));

    // Nothing queued of the type: exit 0, nothing on stdout.
    board.json(&board.agent, &["claim", "--type", TYPE]);
    let out = board
        .cli(&board.agent, &["claim", "--type", TYPE])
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
        .env("BOARD_TOKEN", &board.agent)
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
    let out = board
        .cli(&board.agent, &["heartbeat", &lease])
        .assert()
        .failure();
    assert!(
        stderr(&out).contains("409 lease_mismatch"),
        "{}",
        stderr(&out)
    );
    let reply = board.json(&board.agent, &["claim", "--type", TYPE]);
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
/// the same token still works. The retired dev tokens are unknown (401).
#[test]
fn the_first_start_prints_one_admin_token() {
    let dir = tempfile::tempdir().unwrap();
    let policies = repo("policies");
    let board = Board::serve(dir, &policies);
    let admin = board.admin.clone().expect("the first start prints a token");
    assert!(admin.starts_with("mgt_"), "{admin}");
    assert_eq!(admin.len(), "mgt_".len() + 64);

    let (status, tasks) = board.http("GET", "/tasks", Some(&admin), None);
    assert_eq!(status, 200);
    assert_eq!(tasks, json!([]));
    let (status, body) = board.http("GET", "/tasks", Some("dev-human-gautier"), None);
    assert_eq!(status, 401, "{body}");

    // The token is nowhere in the database: only its hash.
    let (dir, db) = board.stop();
    let bytes = std::fs::read(&db).unwrap();
    let needle = admin.as_bytes();
    assert!(!bytes.windows(needle.len()).any(|w| w == needle));

    let again = Board::serve(dir, &policies);
    assert_eq!(again.admin, None, "a second start prints no token");
    let (status, _) = again.http("GET", "/tasks", Some(&admin), None);
    assert_eq!(status, 200);
}

/// Week 4 T4.2: with `--admin-token-file`, the first start writes the
/// admin token to that file, readable by its owner only, and prints no
/// token; the token works. A second start leaves the file as it was.
#[test]
fn the_admin_token_goes_to_the_file_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("admin.token");
    let policies = repo("policies");
    let extra = [OsStr::new("--admin-token-file"), file.as_os_str()];
    let board = Board::serve_with(dir, &policies, &extra);
    assert_eq!(board.admin, None, "the token is not printed");
    let admin = std::fs::read_to_string(&file).unwrap();
    assert!(admin.starts_with("mgt_"), "{admin}");
    assert_eq!(admin.len(), "mgt_".len() + 64);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let (status, _) = board.http("GET", "/tasks", Some(&admin), None);
    assert_eq!(status, 200);

    let (dir, _) = board.stop();
    let again = Board::serve_with(dir, &policies, &extra);
    assert_eq!(again.admin, None);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), admin);
    assert!(!file.with_file_name("admin.token.tmp").exists());
    let (status, _) = again.http("GET", "/tasks", Some(&admin), None);
    assert_eq!(status, 200);
}

/// Week 4 T4.3: `GET /health` answers with no token, and `board health`
/// exits 0 against a running board and 1 against a closed port.
#[test]
fn health_needs_no_token() {
    let board = Board::start(None);
    let (status, body) = board.http("GET", "/health", None, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!({"status": "ok"}));
    assert_cmd::Command::new(BOARD)
        .args(["health", "--url", &board.url])
        .timeout(PATIENCE)
        .assert()
        .success();
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    assert_cmd::Command::new(BOARD)
        .args(["health", "--url", &url])
        .timeout(PATIENCE)
        .assert()
        .failure();
}

/// Week 2 T1.3 through the binary: a connector token creates tasks but
/// may not claim them (403, recorded), and an unknown token is a 401.
#[test]
fn tokens_are_scoped_through_the_binary() {
    let board = Board::start(None);
    let id = create(&board, "v1.2..v1.3");
    let out = board
        .cli(&board.connector, &["claim", &id])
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

/// Week 2 T2.1 through the binary: `board worker register` prints a token
/// once, scoped to that worker. The token cannot register another worker or
/// widen its own capabilities; the admin's `board worker` commands list,
/// show, change, rotate and disable it.
#[test]
fn worker_register_prints_scoped_token() {
    let board = Board::start(None);
    let admin = board.admin.clone().unwrap();
    let out = board
        .cli(
            &admin,
            &[
                "worker", "register", "--kind", "agent", "--owner", "gautier", "--can", TYPE,
            ],
        )
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(
        stdout.starts_with("registered gautier-agent  active  agent"),
        "{stdout}"
    );
    let token = stdout
        .lines()
        .find_map(|l| l.strip_prefix("token (shown once, keep it safe): "))
        .expect("the token is printed")
        .to_owned();
    assert!(
        token.starts_with("mgt_") && token.len() == "mgt_".len() + 64,
        "{token}"
    );

    // The token acts as the new agent, and only within the worker scope.
    let tasks = board.json(&token, &["task", "list"]);
    assert_eq!(tasks, json!([]));
    for args in [
        &[
            "worker", "register", "--kind", "agent", "--owner", "x", "--id", "x-agent",
        ][..],
        &["worker", "can", "gautier-agent", TYPE, "anything"][..],
        &["worker", "rotate-token", "gautier-agent"][..],
    ] {
        let out = board.cli(&token, args).assert().failure();
        assert!(
            stderr(&out).contains("403 policy.scope"),
            "{}",
            stderr(&out)
        );
    }

    // The admin reads and changes it; the reads never print a token.
    let list = board.json(&admin, &["worker", "list"]);
    let ids: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["gautier", "gautier-agent", "github", "release-notes-agent"]
    );
    let out = board
        .cli(&admin, &["worker", "show", "gautier-agent"])
        .assert()
        .success();
    let shown = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(shown.contains("worker_registered"), "{shown}");
    assert!(
        shown.contains("command_rejected"),
        "the refusals are recorded"
    );
    assert!(!shown.contains(&token));
    let reply = board.json(&admin, &["worker", "can", "gautier-agent"]);
    assert_eq!(reply["worker"]["capabilities"], json!([]));

    let rotated = board.json(&admin, &["worker", "rotate-token", "gautier-agent"]);
    let fresh = rotated["token"].as_str().unwrap().to_owned();
    let out = board.cli(&token, &["task", "list"]).assert().failure();
    assert!(stderr(&out).contains("401"), "{}", stderr(&out));
    board.json(&fresh, &["task", "list"]);

    let reply = board.json(
        &admin,
        &[
            "worker",
            "disable",
            "gautier-agent",
            "--reason",
            "done testing",
        ],
    );
    assert_eq!(reply["worker"]["status"], "disabled");
    let out = board.cli(&fresh, &["task", "list"]).assert().failure();
    assert!(stderr(&out).contains("401"), "{}", stderr(&out));
    let reply = board.json(&admin, &["worker", "enable", "gautier-agent"]);
    assert_eq!(reply["worker"]["status"], "active");
    board.replay_check().success();
}

/// Week 2 T2.2 and T2.3 through the binary: a claim reports the worker's
/// version, and disabling the worker hands its task back to the queue.
#[test]
fn disabling_a_worker_releases_its_claim_through_the_binary() {
    let board = Board::start(None);
    let admin = board.admin.clone().unwrap();
    let id = create(&board, "v1.2..v1.3");
    let reply = board.json(&board.agent, &["claim", &id, "--worker-version", "0.2.0"]);
    assert_eq!(reply["events"][0]["kind"]["worker_version"], "0.2.0");
    let shown = board.json(&admin, &["worker", "show", "release-notes-agent"]);
    assert_eq!(shown["worker"]["version"], "0.2.0");

    let out = board
        .cli(&admin, &["worker", "disable", "release-notes-agent"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(stdout.contains(&format!("on task {id}")), "{stdout}");
    assert_eq!(board.task(&id)["state"], "queued");
    let events = board.events(&id);
    let last = events.last().unwrap();
    assert_eq!(last["kind"]["type"], "lease_released");
    assert_eq!(last["kind"]["reason"], "worker_disabled");
    board.replay_check().success();
}

/// Week 2, T4.3: the human inbox against a real server. The agent submits
/// at L2; the person finds the result in `board inbox`, rejects it with
/// feedback; the task is back in the queue and the next claimer sees the
/// feedback; the second result is approved and the task is done.
#[test]
fn human_rejects_with_feedback_then_approves_through_the_binary() {
    let board = Board::start(None);
    let id = create(&board, "v1.2..v1.3");
    let feedback = "Group the fixes by component";

    // The agent's inbox offers the task; it claims and submits.
    let inbox = board.json(&board.agent, &["inbox"]);
    assert_eq!(inbox["claim"][0]["id"], id.as_str());
    assert_eq!(inbox["review"], json!([]));
    let reply = board.json(&board.agent, &["claim", &id]);
    let lease = reply["lease"]["id"].as_str().unwrap().to_owned();
    board.json(
        &board.agent,
        &["submit", &lease, "--result", r##"{"markdown":"# 1.3"}"##],
    );

    // The person's inbox: nothing to claim (agents only here), one result
    // to review, with who submitted it.
    let out = board.cli(&board.human, &["inbox"]).assert().success();
    let text = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(text.contains("to claim (0)"), "{text}");
    assert!(text.contains("to review (1)"), "{text}");
    assert!(text.contains(&id), "{text}");
    assert!(
        text.contains("submitted by agent:release-notes-agent"),
        "{text}"
    );
    // The agent cannot review its own result, nor any other.
    let out = board
        .cli(&board.agent, &["approve", &id])
        .assert()
        .failure();
    assert!(stderr(&out).contains("403 policy."), "{}", stderr(&out));
    // A rejection needs feedback.
    board.cli(&board.human, &["reject", &id]).assert().failure();

    let reply = board.json(&board.human, &["reject", &id, "--feedback", feedback]);
    assert_eq!(reply["events"][0]["kind"]["type"], "result_rejected");
    assert_eq!(reply["task"]["state"], "queued");
    assert_eq!(reply["task"]["feedback"], feedback);
    assert_eq!(board.json(&board.human, &["inbox"])["review"], json!([]));

    // The next claimer sees the feedback on the task.
    let out = board
        .cli(&board.agent, &["task", "show", &id])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(
        text.contains(&format!("feedback         {feedback}")),
        "{text}"
    );
    let inbox = board.json(&board.agent, &["inbox"]);
    assert_eq!(inbox["claim"][0]["feedback"], feedback);

    // Second attempt, the result from a file this time, then approved.
    let reply = board.json(&board.agent, &["claim", "--type", TYPE]);
    assert_eq!(reply["task"]["id"], id.as_str());
    let lease = reply["lease"]["id"].as_str().unwrap().to_owned();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("result.json");
    std::fs::write(&file, r##"{"markdown":"# 1.3\n\n## Server\n- fixes"}"##).unwrap();
    let reply = board.json(
        &board.agent,
        &["submit", &lease, "--file", file.to_str().unwrap()],
    );
    assert_eq!(reply["task"]["state"], "awaiting_approval");

    let out = board
        .cli(&board.human, &["approve", &id])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(text.starts_with("approved "), "{text}");
    let task = board.task(&id);
    assert_eq!(task["state"], "done");
    assert_eq!(
        event_types(&board.events(&id))
            .into_iter()
            .filter(|t| t.starts_with("result_"))
            .collect::<Vec<_>>(),
        [
            "result_submitted",
            "result_rejected",
            "result_submitted",
            "result_approved"
        ]
    );
    board.replay_check().success();
}

/// Week 2, T6.1 to T6.3 through the binary: a person claims from a working
/// directory, which leaves the claim context there; Claude Code's
/// SessionEnd hook (here, `board transcript hook` fed the hook's JSON)
/// redacts and uploads one session, `board transcript attach` another;
/// `board submit` asks about each, and only the confirmed one writes
/// `transcript_attached`. The other is deleted from the board.
#[test]
fn submit_confirms_attached_sessions() {
    let board = Board::start_with(None, |policy| {
        policy
            .replacen("kinds: [agent] ", "kinds: [agent, human] ", 1)
            .replacen(
                "workers: [release-notes-agent]",
                "workers: [release-notes-agent, gautier-desk]",
                1,
            )
    });
    let desk = board.register(&["--id", "gautier-desk", "--kind", "human", "--can", TYPE]);
    let id = create(&board, "v1.2..v1.3");

    // The claim, from the person's working directory.
    let work = tempfile::tempdir().unwrap();
    let out = board
        .cli(&desk, &["claim", &id, "--json"])
        .current_dir(work.path())
        .assert()
        .success();
    let lease = stdout_json(&out)["lease"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        stderr(&out).contains("claim context in"),
        "{}",
        stderr(&out)
    );
    let context: Value = serde_json::from_str(
        &std::fs::read_to_string(work.path().join(".magent/claim.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(context["lease"], lease.as_str());
    assert_eq!(context["task"], id.as_str());
    assert!(
        context["upload_token"]
            .as_str()
            .unwrap()
            .starts_with("mgu_")
    );

    // Two sessions' transcripts; the first holds a planted secret, built
    // from pieces so no scanner flags this file.
    let secret = ["gh", "p_", "R4nd0mT0k3nF0rT3st1ngPurp0s3sOnly42"].concat();
    let sessions = tempfile::tempdir().unwrap();
    let first = sessions.path().join("one.jsonl");
    let line = json!({ "type": "user", "message": format!("token {secret}") });
    std::fs::write(&first, format!("{line}\n")).unwrap();
    let second = sessions.path().join("two.jsonl");
    let line = json!({ "type": "user", "message": "hello" });
    std::fs::write(&second, format!("{line}\n")).unwrap();

    // SessionEnd, from a directory below the claim: found by looking up.
    let below = work.path().join("src");
    std::fs::create_dir(&below).unwrap();
    let hook_input = json!({
        "session_id": "session-one",
        "transcript_path": first,
        "cwd": below,
        "hook_event_name": "SessionEnd",
        "reason": "exit",
    });
    let out = board
        .cli("", &["transcript", "hook"])
        .write_stdin(hook_input.to_string())
        .assert()
        .success();
    assert!(
        stderr(&out).contains("uploaded session session-one"),
        "{}",
        stderr(&out)
    );
    // A session elsewhere has no claim: nothing happens, and that is fine.
    let elsewhere = tempfile::tempdir().unwrap();
    let hook_input = json!({
        "session_id": "x",
        "transcript_path": second,
        "cwd": elsewhere.path(),
    });
    let out = board
        .cli("", &["transcript", "hook"])
        .write_stdin(hook_input.to_string())
        .assert()
        .success();
    assert!(stderr(&out).contains("no claim"), "{}", stderr(&out));
    // The manual fallback.
    board
        .cli("", &["transcript", "attach"])
        .arg(&second)
        .args(["--session", "session-two"])
        .current_dir(work.path())
        .assert()
        .success();

    // Submit: yes to the first, no to the second.
    let out = board
        .cli(
            &desk,
            &[
                "submit",
                &lease,
                "--result",
                r##"{"markdown":"# 1.3"}"##,
                "--json",
            ],
        )
        .current_dir(work.path())
        .write_stdin("y\nn\n")
        .assert()
        .success();
    let text = stderr(&out);
    assert!(text.contains("session session-one"), "{text}");
    assert!(text.contains("session session-two"), "{text}");
    assert!(text.contains("attaching 1 of 2"), "{text}");
    let reply = stdout_json(&out);
    assert_eq!(
        event_types(reply["events"].as_array().unwrap()),
        ["transcript_attached", "result_submitted"]
    );
    assert_eq!(reply["events"][0]["kind"]["session"], "session-one");
    assert_eq!(reply["events"][0]["kind"]["redactions"], 1);
    assert_eq!(reply["task"]["state"], "awaiting_approval");
    // The claim ended, so its context is gone.
    assert!(!work.path().join(".magent/claim.json").exists());

    // On the board: one transcript, redacted; the unconfirmed one deleted.
    let path = format!("/tasks/{id}/transcripts");
    let (status, listed) = board.http("GET", &path, Some(&board.human), None);
    assert_eq!(status, 200);
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    let mut files = Vec::new();
    let mut dirs = vec![board.db.with_extension("data")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            if entry.path().is_dir() {
                dirs.push(entry.path());
            } else {
                files.push(entry.path());
            }
        }
    }
    assert_eq!(files.len(), 1, "{files:?}");
    let stored = std::fs::read_to_string(&files[0]).unwrap();
    assert!(!stored.contains(&secret), "{stored}");
    assert!(stored.contains("[REDACTED:github]"), "{stored}");

    // The task's history shows it; the projection matches the log.
    let out = board
        .cli(&board.human, &["task", "events", &id])
        .assert()
        .success();
    let history = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(
        history.contains("transcript_attached  session session-one"),
        "{history}"
    );
    board.replay_check().success();
}

/// Week 3, T2.5: `board task tree` prints a run and its children, each
/// with its state, type and step, indented under the run; `--json` gives
/// the tasks of the tree. Served with every repo policy, so the run is the
/// real `release-notes.run`.
#[test]
fn task_tree_shows_a_run_and_its_children() {
    let dir = tempfile::tempdir().unwrap();
    let policies = dir.path().join("policies");
    std::fs::create_dir(&policies).unwrap();
    for entry in std::fs::read_dir(repo("policies")).unwrap() {
        let path = entry.unwrap().path();
        std::fs::copy(&path, policies.join(path.file_name().unwrap())).unwrap();
    }
    let mut board = Board::serve(dir, &policies);
    board.human = board.register(&["--id", "gautier", "--kind", "human"]);
    let planner = board.register(&[
        "--id",
        "planner",
        "--kind",
        "agent",
        "--can",
        "release-notes.run",
    ]);

    let reply = board.json(
        &board.human,
        &[
            "task",
            "create",
            "--type",
            "release-notes.run",
            "--input",
            "range=v1.2..v1.3",
        ],
    );
    let run = reply["task"]["id"].as_str().unwrap().to_owned();
    let reply = board.json(&planner, &["claim", &run]);
    let lease = reply["lease"]["id"].as_str().unwrap().to_owned();
    let plan = json!({ "children": [
        { "step": "pr-12", "type": "summarise-pr", "title": "Summarise PR 12",
          "inputs": { "pr": 12, "range": "v1.2..v1.3" } },
        { "step": "draft", "type": "release-notes.draft", "title": "Draft",
          "inputs": { "range": "v1.2..v1.3", "language": "fr" }, "deps": ["pr-12"] },
        { "step": "translate-en", "type": "translate", "title": "Translate to en",
          "inputs": { "language": "en" }, "deps": ["draft"] },
        { "step": "sign-off", "type": "sign-off", "title": "Sign off",
          "inputs": { "range": "v1.2..v1.3" }, "deps": ["translate-en"] },
    ]});
    let reply = board.json(&planner, &["submit", &lease, "--result", &plan.to_string()]);
    assert_eq!(reply["task"]["state"], "done");
    assert_eq!(reply["events"][1]["kind"]["type"], "result_applied");

    let out = board
        .cli(&board.human, &["task", "tree", &run])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 5, "{text}");
    assert!(lines[0].starts_with("done "), "{text}");
    assert!(lines[0].contains(&run), "{text}");
    for (line, (state, step)) in lines[1..].iter().zip([
        ("queued", "[pr-12]"),
        ("blocked", "[draft]"),
        ("blocked", "[translate-en]"),
        ("blocked", "[sign-off]"),
    ]) {
        assert!(line.starts_with(&format!("  {state} ")), "{text}");
        assert!(line.contains(step), "{text}");
    }
    let tree = board.json(&board.human, &["task", "tree", &run]);
    assert_eq!(tree.as_array().unwrap().len(), 5);
    assert_eq!(tree[0]["id"], run.as_str());
    board.replay_check().success();
}

/// Week 7, design decision 18, through the binary: `--label` on register,
/// `board worker labels` with a reason, the labels in `worker show` and
/// `worker list`, and a worker that cannot label itself.
#[test]
fn worker_labels_are_set_by_the_admin_with_a_reason() {
    let board = Board::start(None);
    let admin = board.admin.clone().unwrap();
    let out = board
        .cli(
            &admin,
            &[
                "worker", "register", "--kind", "agent", "--owner", "gautier", "--can", TYPE,
                "--label", "gpu=true", "--label", "os=linux",
            ],
        )
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(stdout.contains("labels gpu=true,os=linux"), "{stdout}");
    let token = stdout
        .lines()
        .find_map(|l| l.strip_prefix("token (shown once, keep it safe): "))
        .expect("the token is printed")
        .to_owned();

    // A bad or repeated label is refused before anything is sent.
    for args in [
        &["worker", "labels", "gautier-agent", "gpu", "--reason", "x"][..],
        &[
            "worker",
            "labels",
            "gautier-agent",
            "gpu=true",
            "gpu=false",
            "--reason",
            "x",
        ][..],
    ] {
        board.cli(&admin, args).assert().failure();
    }
    // A worker never sets its own labels.
    let out = board
        .cli(
            &token,
            &[
                "worker",
                "labels",
                "gautier-agent",
                "data=confidential",
                "--reason",
                "mine",
            ],
        )
        .assert()
        .failure();
    assert!(
        stderr(&out).contains("403 policy.scope"),
        "{}",
        stderr(&out)
    );

    let reply = board.json(
        &admin,
        &[
            "worker",
            "labels",
            "gautier-agent",
            "gpu=true",
            "net=internal",
            "--reason",
            "moved to the internal network",
        ],
    );
    assert_eq!(
        reply["worker"]["labels"],
        json!({"gpu": "true", "net": "internal"})
    );
    let out = board
        .cli(&admin, &["worker", "show", "gautier-agent"])
        .assert()
        .success();
    let shown = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(shown.contains("gpu=true,net=internal"), "{shown}");
    assert!(
        shown.contains("worker_labels_changed")
            && shown.contains("labels gpu=true,net=internal: moved to the internal network"),
        "{shown}"
    );
    let out = board.cli(&admin, &["worker", "list"]).assert().success();
    let listed = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(listed.contains("LABELS"), "{listed}");
    assert!(listed.contains("gpu=true,net=internal"), "{listed}");
    board.replay_check().success();
}

/// Week 7 day 2, design decision 18, through the binary: `--require` on
/// create, a claim refused 403 `claim.requirements` until the admin labels
/// the worker, `--type` asking for the next task it matches, and the
/// requirements in `task show`.
#[test]
fn a_task_requires_labels_the_worker_must_have() {
    let board = Board::start(None);
    let admin = board.admin.clone().unwrap();
    // A bad requirement is refused before anything is sent.
    board
        .cli(
            &board.human,
            &["task", "create", "--type", TYPE, "--require", "gpu=="],
        )
        .assert()
        .failure();
    let created = board.json(
        &board.human,
        &[
            "task",
            "create",
            "--type",
            TYPE,
            "--input",
            "range=v1.2..v1.3",
            "--require",
            "gpu=true",
            "--require",
            "region in (fr, eu)",
        ],
    );
    let id = created["task"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        created["task"]["requires"],
        json!(["gpu=true", "region in (eu, fr)"])
    );
    let out = board
        .cli(&board.human, &["task", "show", &id])
        .assert()
        .success();
    let shown = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(
        shown.contains("requires         gpu=true, region in (eu, fr)"),
        "{shown}"
    );

    // The agent has no labels: refused, naming what it misses, and the
    // next of the type is none it can take.
    let out = board.cli(&board.agent, &["claim", &id]).assert().failure();
    assert!(
        stderr(&out).contains("403 claim.requirements"),
        "{}",
        stderr(&out)
    );
    let out = board
        .cli(&board.agent, &["claim", "--type", TYPE])
        .assert()
        .success();
    assert!(
        stderr(&out).contains("nothing to claim"),
        "{}",
        stderr(&out)
    );

    board
        .cli(
            &admin,
            &[
                "worker",
                "labels",
                "release-notes-agent",
                "gpu=true",
                "region=fr",
                "--reason",
                "the GPU box in Paris",
            ],
        )
        .assert()
        .success();
    let lease = board.json(&board.agent, &["claim", "--type", TYPE]);
    assert_eq!(lease["lease"]["task"], id.as_str());
    board.replay_check().success();
}

/// Week 7 day 3, design decision 19: `pools/*.yaml` seeds the board's
/// pools; `board pool list` and `show` read them, `board pool change`
/// changes one as an admin person with a reason, an agent is refused, and
/// `board demand` shows the waiting work with the pools that could take it.
/// `board pool export` writes the board's pools back to files.
#[test]
fn pools_are_seeded_changed_by_admin_people_and_shown_in_demand() {
    let dir = tempfile::tempdir().unwrap();
    let pools = dir.path().join("pools");
    std::fs::create_dir(&pools).unwrap();
    std::fs::write(
        pools.join("classifiers.yaml"),
        "pool: classifiers\nprovider: process\nworker:\n  kind: agent\n  owner: gautier\n  \
         capabilities: [classify-task]\n  labels: { net: internal }\nscale:\n  max: 2\n",
    )
    .unwrap();
    let policies = repo("policies");
    let extra = [
        OsStr::new("--pools"),
        pools.as_os_str(),
        OsStr::new("--admin"),
        OsStr::new("gautier"),
    ];
    let board = Board::serve_with(dir, &policies, &extra);
    let gautier = board.register(&["--id", "gautier", "--kind", "human"]);
    let agent = board.register(&[
        "--id",
        "helper",
        "--kind",
        "agent",
        "--can",
        "classify-task",
    ]);

    let out = board.cli(&gautier, &["pool", "list"]).assert().success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(stdout.contains("classifiers"), "{stdout}");
    assert!(stdout.contains("min 0 max 2"), "{stdout}");
    assert!(stdout.contains("[net=internal]"), "{stdout}");

    // An agent, even one an admin person owns, never changes a pool.
    let out = board
        .cli(
            &agent,
            &[
                "pool",
                "change",
                "classifiers",
                "--max",
                "9",
                "--reason",
                "mine",
            ],
        )
        .assert()
        .failure();
    assert!(
        stderr(&out).contains("403 policy.admin_only"),
        "{}",
        stderr(&out)
    );
    // Nothing to change is refused before anything is sent.
    board
        .cli(
            &gautier,
            &["pool", "change", "classifiers", "--reason", "x"],
        )
        .assert()
        .failure();

    let reply = board.json(
        &gautier,
        &[
            "pool",
            "change",
            "classifiers",
            "--min",
            "1",
            "--max",
            "4",
            "--set",
            "worker.labels.model=haiku",
            "--reason",
            "keep one warm for release week",
            "--expected-revision",
            "1",
        ],
    );
    assert_eq!(reply["pool"]["revision"], 2);
    assert_eq!(reply["pool"]["pool"]["scale"]["min"], 1);
    assert_eq!(reply["pool"]["pool"]["worker"]["labels"]["model"], "haiku");
    let event = &reply["events"][0];
    assert_eq!(event["kind"]["type"], "pool_changed");
    assert_eq!(event["kind"]["channel"], "cli");
    assert_eq!(event["actor"]["id"], "gautier");

    let out = board
        .cli(&gautier, &["pool", "show", "classifiers"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(stdout.contains("pool_created"), "{stdout}");
    assert!(
        stdout.contains("pool_changed") && stdout.contains("keep one warm for release week"),
        "{stdout}"
    );

    // A classify-task needing net=internal: no worker has it, the pool does.
    let created = board.json(
        &gautier,
        &[
            "task",
            "create",
            "--type",
            "classify-task",
            "--title",
            "Which type?",
            "--input",
            "title=Draft notes",
            "--input-json",
            r#"candidates=[{"type":"chore"}]"#,
            "--require",
            "net=internal",
        ],
    );
    assert!(created["task"]["unmatched"].is_null(), "{created}");
    let out = board.cli(&gautier, &["demand"]).assert().success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(
        stdout.contains("classify-task [net=internal]: 1 queued, 0 claimed"),
        "{stdout}"
    );
    assert!(stdout.contains("pools classifiers"), "{stdout}");
    assert!(
        stdout.contains("pool classifiers: 1 queued, 1 wanted, 0 running (min 1, max 4)"),
        "{stdout}"
    );

    board.replay_check().success();
    let (dir, db) = board.stop();
    let out_dir = dir.path().join("exported");
    let out = assert_cmd::Command::new(BOARD)
        .args(["pool", "export", "--db"])
        .arg(&db)
        .arg("--dir")
        .arg(&out_dir)
        .timeout(PATIENCE)
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    assert!(stdout.contains("created"), "{stdout}");
    let yaml = std::fs::read_to_string(out_dir.join("classifiers.yaml")).unwrap();
    assert!(yaml.starts_with("# Exported from the board's event log by `board pool export`"));
    assert!(yaml.contains("model: haiku"), "{yaml}");
    assert!(yaml.contains("min: 1"), "{yaml}");
}
