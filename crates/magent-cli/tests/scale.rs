//! Week 7 day 4, design decision 19: `board scale` and `board up`, end to
//! end. A real `board serve` (or `board up`) on a temp database and a free
//! port; the scaler runs as its own process with a scaler's token, and the
//! providers as the scaler runs them, `board provider <name>`.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

const BOARD: &str = env!("CARGO_BIN_EXE_board");
const CLASSIFY: &str = "classify-task";
const PATIENCE: Duration = Duration::from_secs(30);

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

/// A `board serve` or `board up` process, killed when dropped.
struct Board {
    child: Child,
    url: String,
    admin: String,
    /// The board's folder; owned (and removed) by the first board on it.
    root: PathBuf,
    _dir: Option<TempDir>,
}

impl Board {
    /// Run `board <command> …` on a database in a new temp folder whose
    /// `pools/` holds `pools`, and wait until it serves.
    fn start(command: &str, pools: &[(&str, &str)], extra: &[&str]) -> Board {
        let dir = tempfile::tempdir().unwrap();
        let pool_dir = dir.path().join("pools");
        std::fs::create_dir(&pool_dir).unwrap();
        for (name, text) in pools {
            std::fs::write(pool_dir.join(format!("{name}.yaml")), text).unwrap();
        }
        let mut child = Command::new(BOARD)
            .arg(command)
            .arg("--db")
            .arg(dir.path().join("board.sqlite"))
            .arg("--policies")
            .arg(repo("policies"))
            .arg("--pools")
            .arg(&pool_dir)
            .args(["--addr", "127.0.0.1:0", "--sweep-ms", "100"])
            .args(extra)
            .current_dir(dir.path())
            .env("RUST_LOG", "warn")
            .env_remove("BOARD_TOKEN")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("[board] {line}");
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
                    panic!("board {command} did not start; see its output above");
                }
            }
        };
        Board {
            child,
            url,
            admin: admin.expect("a new board prints its admin token"),
            root: dir.path().to_owned(),
            _dir: Some(dir),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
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

    fn register(&self, id: &str, kind: &str, can: &[&str]) -> String {
        let record = json!({
            "id": id, "kind": kind, "owner": "gautier", "capabilities": can,
            "version": "0.1.0",
        });
        let (status, body) = self.http("POST", "/workers", Some(&self.admin), Some(record));
        assert_eq!(status, 201, "{body}");
        body["token"].as_str().unwrap().to_owned()
    }

    fn classify(&self, token: &str) -> String {
        let task = json!({
            "task_type": CLASSIFY,
            "title": "Which type is this step?",
            "inputs": {"title": "Draft notes", "candidates": [{"type": "chore"}]},
            "source": {"system": "cli"},
            "requires": ["net=internal"],
        });
        let (status, body) = self.http("POST", "/tasks", Some(token), Some(task));
        assert_eq!(status, 201, "{body}");
        body["task"]["id"].as_str().unwrap().to_owned()
    }

    fn slots(&self, pool: &str) -> Vec<Value> {
        let (status, body) = self.http(
            "GET",
            &format!("/pools/{pool}/slots"),
            Some(&self.admin),
            None,
        );
        assert_eq!(status, 200, "{body}");
        body.as_array().unwrap().clone()
    }

    /// The scale steps on a pool's stream: `(from, to)`.
    fn steps(&self, pool: &str) -> Vec<(u64, u64)> {
        let (status, body) = self.http("GET", &format!("/pools/{pool}"), Some(&self.admin), None);
        assert_eq!(status, 200, "{body}");
        body["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"]["type"] == "pool_scaled")
            .map(|e| {
                assert_eq!(e["actor"]["kind"], "scaler");
                (
                    e["kind"]["from"].as_u64().unwrap(),
                    e["kind"]["to"].as_u64().unwrap(),
                )
            })
            .collect()
    }

    /// One `board scale --once` with `token`; its stderr.
    fn scale_once(&self, token: &str, state: &Path) -> String {
        let out = assert_cmd::Command::new(BOARD)
            .args(["scale", "--once", "--scale-config"])
            .arg(self.path("scale.yaml"))
            .arg("--state-dir")
            .arg(state)
            .env("BOARD_URL", &self.url)
            .env("BOARD_TOKEN", token)
            .timeout(PATIENCE)
            .assert()
            .success();
        let stderr = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
        eprintln!("[scale] {stderr}");
        stderr
    }

    fn replay_check(&self) {
        assert_cmd::Command::new(BOARD)
            .args(["replay", "--check", "--db"])
            .arg(self.path("board.sqlite"))
            .timeout(PATIENCE)
            .assert()
            .success();
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn status_of(slots: &[Value]) -> Vec<&str> {
    slots
        .iter()
        .map(|s| s["status"].as_str().unwrap_or("-"))
        .collect()
}

const DRAFTERS: &str = "\
pool: drafters
provider: fake
worker:
  kind: agent
  owner: gautier
  capabilities: [classify-task]
  labels: { net: internal }
scale:
  max: 3
  idle_seconds: 1
  cooldown_seconds: 0
";

/// The plan's day 4 test: an empty pool grows to two when tasks arrive
/// and shrinks to zero when idle. The fake provider runs nothing, but it
/// trades each slot's join code for the slot's token as an instance would,
/// so the test can work as the instance.
#[test]
fn an_empty_pool_grows_to_two_when_tasks_arrive_and_shrinks_to_zero_when_idle() {
    let board = Board::start("serve", &[("drafters", DRAFTERS)], &[]);
    std::fs::write(
        board.path("scale.yaml"),
        "providers:\n  fake:\n    join: true\n",
    )
    .unwrap();
    let state = board.path("state");
    let gautier = board.register("gautier", "human", &[]);
    let scaler = board.register("scaler", "scaler", &["drafters"]);

    // An empty queue starts nothing.
    board.scale_once(&scaler, &state);
    assert!(board.steps("drafters").is_empty());
    assert_eq!(status_of(&board.slots("drafters")), ["-", "-", "-"]);

    let first = board.classify(&gautier);
    let second = board.classify(&gautier);
    let said = board.scale_once(&scaler, &state);
    assert!(said.contains("drafters: 0 -> 2"), "{said}");
    assert_eq!(board.steps("drafters"), [(0, 2)]);
    assert_eq!(
        status_of(&board.slots("drafters")),
        ["active", "active", "-"]
    );
    // The same demand starts nothing more.
    board.scale_once(&scaler, &state);
    assert_eq!(board.steps("drafters"), [(0, 2)]);

    // The instance in slot 1 joined with the code: its token works, and
    // its labels match the task.
    let token = std::fs::read_to_string(state.join("fake").join("drafters-1.token")).unwrap();
    let (status, claimed) = board.http(
        "POST",
        &format!("/tasks/{first}/claim"),
        Some(&token),
        Some(json!({})),
    );
    assert_eq!(status, 201, "{claimed}");
    let lease = claimed["lease"]["id"].as_str().unwrap().to_owned();

    // The queue empties; slot 1 still holds a task, so it stays.
    let (status, _) = board.http(
        "POST",
        &format!("/tasks/{second}/cancel"),
        Some(&gautier),
        Some(json!({ "reason": "done by hand" })),
    );
    assert_eq!(status, 200);
    thread::sleep(Duration::from_millis(1200));
    let said = board.scale_once(&scaler, &state);
    assert!(said.contains("drafters: 2 -> 1"), "{said}");
    assert_eq!(
        status_of(&board.slots("drafters")),
        ["active", "disabled", "-"]
    );

    // Once its claim ends and it has been idle a second, it goes too.
    let (status, body) = board.http(
        "POST",
        &format!("/tasks/{first}/cancel"),
        Some(&gautier),
        Some(json!({ "reason": "not needed after all" })),
    );
    assert_eq!(status, 200, "{body}");
    let (status, _) = board.http(
        "POST",
        &format!("/leases/{lease}/heartbeat"),
        Some(&token),
        Some(json!({})),
    );
    assert_eq!(status, 410, "the claim ended with the task");
    board.scale_once(&scaler, &state);
    assert_eq!(
        board.steps("drafters"),
        [(0, 2), (2, 1)],
        "not idle long enough"
    );
    thread::sleep(Duration::from_millis(1200));
    let said = board.scale_once(&scaler, &state);
    assert!(said.contains("drafters: 1 -> 0"), "{said}");
    assert_eq!(board.steps("drafters"), [(0, 2), (2, 1), (1, 0)]);
    assert_eq!(
        status_of(&board.slots("drafters")),
        ["disabled", "disabled", "-"]
    );
    // Its token is revoked, and the fake holds no instance.
    let (status, _) = board.http("GET", "/inbox", Some(&token), None);
    assert_eq!(status, 401);
    let instances: Value = serde_json::from_str(
        &std::fs::read_to_string(state.join("fake").join("instances.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(instances["instances"], json!({}));

    board.replay_check();
}

/// The pool's events of one kind, as `(kind, limit)`.
fn caps(board: &Board, pool: &str) -> Vec<(String, String)> {
    let (status, body) = board.http("GET", &format!("/pools/{pool}"), Some(&board.admin), None);
    assert_eq!(status, 200, "{body}");
    body["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            matches!(
                e["kind"]["type"].as_str(),
                Some("pool_capped" | "pool_uncapped")
            )
        })
        .map(|e| {
            assert_eq!(e["actor"]["kind"], "scaler");
            (
                e["kind"]["type"].as_str().unwrap().to_owned(),
                e["kind"]["limit"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// Week 7, day 6: every limit applies and the lowest wins. The provider's
/// room holds the pool at one; once the machine allows more, the board's
/// `--max-scaled` holds it at two. Each change of the binding limit is
/// recorded once.
#[test]
fn the_lowest_limit_holds_a_pool_and_each_change_is_recorded_once() {
    let board = Board::start("serve", &[("drafters", DRAFTERS)], &["--max-scaled", "2"]);
    std::fs::write(
        board.path("scale.yaml"),
        "providers:\n  fake:\n    join: true\n    max_instances: 1\n",
    )
    .unwrap();
    let state = board.path("state");
    let gautier = board.register("gautier", "human", &[]);
    let scaler = board.register("scaler", "scaler", &["drafters"]);
    for _ in 0..3 {
        board.classify(&gautier);
    }

    let said = board.scale_once(&scaler, &state);
    assert!(said.contains("drafters: 0 -> 1"), "{said}");
    assert!(said.contains("capped by provider capacity at 1"), "{said}");
    assert_eq!(
        caps(&board, "drafters"),
        [("pool_capped".into(), "provider".into())]
    );
    // The same look records nothing more.
    board.scale_once(&scaler, &state);
    assert_eq!(board.steps("drafters"), [(0, 1)]);
    assert_eq!(caps(&board, "drafters").len(), 1);

    // The machine allows three now; the board allows two.
    std::fs::write(
        board.path("scale.yaml"),
        "providers:\n  fake:\n    join: true\n    max_instances: 3\n",
    )
    .unwrap();
    let said = board.scale_once(&scaler, &state);
    assert!(said.contains("drafters: 1 -> 2"), "{said}");
    assert!(
        said.contains("capped by the board's --max-scaled at 2"),
        "{said}"
    );
    assert_eq!(
        caps(&board, "drafters"),
        [
            ("pool_capped".into(), "provider".into()),
            ("pool_capped".into(), "board".into())
        ]
    );
    let (status, demand) = board.http("GET", "/demand", Some(&board.admin), None);
    assert_eq!(status, 200);
    let share = &demand["pools"][0];
    assert_eq!(share["asked"], 3);
    assert_eq!(share["running"], 2);
    assert_eq!(share["size"], 2);
    assert_eq!(share["limits"]["provider"], 3);
    assert_eq!(share["capped_by"], "board");

    // The board refuses a third slot itself, whoever asks.
    let (status, refused) =
        board.http("POST", "/pools/drafters/slots/3/start", Some(&scaler), None);
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["error"]["rule"], "pool.capped");
    board.replay_check();
}

/// A slot whose instance is gone is disabled on the next look, so its
/// token is useless; and a scaler token that may not scale a pool leaves
/// it alone.
#[test]
fn a_lost_instance_loses_its_token_and_other_pools_are_left_alone() {
    let other = DRAFTERS.replace("pool: drafters", "pool: others");
    let board = Board::start("serve", &[("drafters", DRAFTERS), ("others", &other)], &[]);
    std::fs::write(
        board.path("scale.yaml"),
        "providers:\n  fake:\n    join: true\n",
    )
    .unwrap();
    let state = board.path("state");
    let gautier = board.register("gautier", "human", &[]);
    let scaler = board.register("scaler", "scaler", &["drafters"]);
    board.classify(&gautier);
    let said = board.scale_once(&scaler, &state);
    assert!(said.contains("drafters: 0 -> 1"), "{said}");
    assert!(said.contains("leaving pool others alone"), "{said}");
    assert!(board.steps("others").is_empty());

    // The instance vanishes behind the scaler's back.
    std::fs::write(
        state.join("fake").join("instances.json"),
        r#"{"instances": {}}"#,
    )
    .unwrap();
    let token = std::fs::read_to_string(state.join("fake").join("drafters-1.token")).unwrap();
    // The next look disables the orphan slot, then starts a fresh one for
    // the task still queued.
    board.scale_once(&scaler, &state);
    let (status, _) = board.http("GET", "/inbox", Some(&token), None);
    assert_eq!(status, 401, "the lost instance's token is revoked");
    assert_eq!(status_of(&board.slots("drafters")), ["active", "-", "-"]);
    let fresh = std::fs::read_to_string(state.join("fake").join("drafters-1.token")).unwrap();
    assert_ne!(fresh, token);
    board.replay_check();
}

/// The process provider runs a real child process per slot, with the
/// slot's token in a file only it reads, and counts what the machine
/// allows: `--max-instances 1` holds the pool at one.
#[cfg(unix)]
#[test]
fn the_process_provider_runs_an_instance_per_slot_within_the_machines_limits() {
    let sleepers = "\
pool: sleepers
provider: process
start:
  command: [sleep, \"60\"]
  env: { SLEEPER: \"yes\" }
worker:
  kind: agent
  owner: gautier
  capabilities: [classify-task]
  labels: { net: internal }
resources: { cpus: 0.1, memory: 1M }
scale:
  max: 3
  idle_seconds: 1
  cooldown_seconds: 0
";
    let board = Board::start("serve", &[("sleepers", sleepers)], &[]);
    std::fs::write(
        board.path("scale.yaml"),
        "providers:\n  process:\n    max_instances: 1\n",
    )
    .unwrap();
    let state = board.path("state");
    let gautier = board.register("gautier", "human", &[]);
    let scaler = board.register("scaler", "scaler", &["sleepers"]);
    let first = board.classify(&gautier);
    let second = board.classify(&gautier);
    let said = board.scale_once(&scaler, &state);
    assert!(said.contains("sleepers: 0 -> 1"), "{said}");
    // The machine's room is the limit that binds (week 7, day 6), so the
    // scaler does not even try a second.
    assert!(said.contains("capped by provider capacity at 1"), "{said}");

    let dir = state.join("process").join("sleepers-1");
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("instance.json")).unwrap()).unwrap();
    let pid = record["pid"].as_u64().unwrap();
    assert!(alive(pid), "the instance runs");
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(dir.join("token"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "the token is the instance's alone");
    let token = std::fs::read_to_string(dir.join("token")).unwrap();
    let (status, _) = board.http("GET", "/inbox", Some(&token), None);
    assert_eq!(status, 200, "the instance's token works");
    // The child has the token's file, not the scaler's token.
    let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
    if !environ.is_empty() {
        let environ = String::from_utf8_lossy(&environ);
        assert!(environ.contains("BOARD_TOKEN_FILE="), "{environ}");
        assert!(environ.contains("SLEEPER=yes"));
        assert!(!environ.contains(&scaler));
    }

    // The provider answers the protocol on its own too.
    let described = provider(
        "process",
        &state,
        json!({
            "call": "describe", "config": { "max_instances": 1 },
            "pools": { "sleepers": { "cpus": 0.1, "memory": 1048576 } },
        }),
    );
    assert_eq!(described["fits"]["sleepers"], 0, "{described}");
    assert_eq!(described["free"]["instances"], 0);
    let listed = provider("process", &state, json!({ "call": "list", "config": {} }));
    assert_eq!(listed["instances"][0]["state"], "running", "{listed}");

    for task in [&first, &second] {
        let (status, _) = board.http(
            "POST",
            &format!("/tasks/{task}/cancel"),
            Some(&gautier),
            None,
        );
        assert_eq!(status, 200);
    }
    thread::sleep(Duration::from_millis(1200));
    let said = board.scale_once(&scaler, &state);
    assert!(said.contains("sleepers: 1 -> 0"), "{said}");
    let deadline = Instant::now() + PATIENCE;
    while alive(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    assert!(!alive(pid), "the instance stopped");
    assert!(!dir.exists(), "its folder, token included, is gone");
    let (status, _) = board.http("GET", "/inbox", Some(&token), None);
    assert_eq!(status, 401);
    board.replay_check();
}

/// The example in docs/providers.md, `examples/providers/magent-provider-local.py`,
/// is a provider the scaler drives like a built-in one: named by
/// `providers.local.command` in scale.yaml, it starts a slot's instance
/// with its own token, honours its `max_instances`, and stops it when idle.
/// Skipped where there is no python3.
#[cfg(unix)]
#[test]
fn the_example_provider_in_the_guide_scales_a_pool() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("no python3: skipped");
        return;
    }
    let locals = "\
pool: locals
provider: local
start:
  command: [sleep, \"60\"]
worker:
  kind: agent
  owner: gautier
  capabilities: [classify-task]
  labels: { net: internal }
scale:
  max: 3
  idle_seconds: 1
  cooldown_seconds: 0
";
    let board = Board::start("serve", &[("locals", locals)], &[]);
    let example = repo("examples/providers/magent-provider-local.py");
    std::fs::write(
        board.path("scale.yaml"),
        format!(
            "providers:\n  local:\n    command: [python3, {}]\n    max_instances: 1\n",
            serde_json::to_string(&example).unwrap()
        ),
    )
    .unwrap();
    let state = board.path("state");
    let gautier = board.register("gautier", "human", &[]);
    let scaler = board.register("scaler", "scaler", &["locals"]);
    // The example joins with `board worker join`, so `board` is on its path.
    let bin = Path::new(BOARD).parent().unwrap().to_owned();
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let scale_once = || {
        let out = assert_cmd::Command::new(BOARD)
            .args(["scale", "--once", "--scale-config"])
            .arg(board.path("scale.yaml"))
            .arg("--state-dir")
            .arg(&state)
            .env("BOARD_URL", &board.url)
            .env("BOARD_TOKEN", &scaler)
            .env("PATH", &path)
            .timeout(PATIENCE)
            .assert()
            .success();
        let said = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
        eprintln!("[scale] {said}");
        said
    };

    let first = board.classify(&gautier);
    let second = board.classify(&gautier);
    let said = scale_once();
    assert!(said.contains("locals: 0 -> 1"), "{said}");
    assert!(said.contains("capped by provider capacity at 1"), "{said}");
    let home = state.join("local");
    let pid: u64 = std::fs::read_to_string(home.join("locals-1.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(alive(pid), "the instance runs");
    let token = std::fs::read_to_string(home.join("locals-1.token")).unwrap();
    let (status, _) = board.http("GET", "/inbox", Some(&token), None);
    assert_eq!(status, 200, "the instance joined with its own token");
    assert_eq!(status_of(&board.slots("locals")), ["active", "-", "-"]);

    for task in [&first, &second] {
        let (status, _) = board.http(
            "POST",
            &format!("/tasks/{task}/cancel"),
            Some(&gautier),
            None,
        );
        assert_eq!(status, 200);
    }
    thread::sleep(Duration::from_millis(1200));
    let said = scale_once();
    assert!(said.contains("locals: 1 -> 0"), "{said}");
    let deadline = Instant::now() + PATIENCE;
    while alive(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    assert!(!alive(pid), "the instance stopped");
    assert!(!home.join("locals-1.token").exists());
    let (status, _) = board.http("GET", "/inbox", Some(&token), None);
    assert_eq!(status, 401, "its slot is disabled");
    board.replay_check();
}

/// A provider whose instance keeps the provider's stdout open, as every
/// child on Windows does (it inherits its parent's handles), still answers
/// at once: the scaler reads the answer when the provider exits, not when
/// the last holder of its stdout lets go.
#[cfg(unix)]
#[test]
fn an_instance_holding_the_providers_stdout_does_not_hold_up_the_scaler() {
    let holders = DRAFTERS
        .replace("pool: drafters", "pool: holders")
        .replace("provider: fake", "provider: holder");
    let board = Board::start("serve", &[("holders", &holders)], &[]);
    let script = board.path("holder.sh");
    std::fs::write(
        &script,
        r#"#!/bin/sh
request="$(cat)"
case "$request" in
  *'"call":"describe"'*) echo '{"name":"holder","capacity":{},"free":{},"fits":{"holders":1}}' ;;
  *'"call":"start"'*) sleep 30 2>/dev/null & echo '{"instance":"holders-1"}' ;;
  *'"call":"stop"'*) echo '{"stopped":true}' ;;
  *) echo '{"instances":[]}' ;;
esac
"#,
    )
    .unwrap();
    std::fs::write(
        board.path("scale.yaml"),
        format!(
            "providers:\n  holder:\n    command: [sh, {}]\n",
            serde_json::to_string(&script).unwrap()
        ),
    )
    .unwrap();
    let gautier = board.register("gautier", "human", &[]);
    let scaler = board.register("scaler", "scaler", &["holders"]);
    board.classify(&gautier);
    let began = Instant::now();
    let said = board.scale_once(&scaler, &board.path("state"));
    assert!(said.contains("holders: 0 -> 1"), "{said}");
    assert!(
        began.elapsed() < Duration::from_secs(20),
        "the scaler waited {:?} for the instance's end of the pipe",
        began.elapsed()
    );
    let answers: Vec<_> = std::fs::read_dir(board.path("state"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(".answer-"))
        .collect();
    assert!(answers.is_empty(), "the answer files are removed");
}

/// `board up`: the board and the scaler in one process. A pool with `min:
/// 1` runs one instance with nothing queued; Ctrl-C stops it and disables
/// its slot before the board stops.
#[cfg(unix)]
#[test]
fn board_up_runs_the_board_and_the_scaler_and_stops_both() {
    let warm = "\
pool: warm
provider: process
start:
  command: [sleep, \"60\"]
worker:
  kind: agent
  owner: gautier
  capabilities: [classify-task]
scale:
  min: 1
  max: 2
";
    let mut board = Board::start("up", &[("warm", warm)], &["--interval-ms", "200"]);
    let deadline = Instant::now() + PATIENCE;
    let mut slots = board.slots("warm");
    while slots[0]["status"] != "active" && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
        slots = board.slots("warm");
    }
    assert_eq!(slots[0]["status"], "active", "{slots:?}");
    let record = board.path("board.scale/process/warm-1/instance.json");
    let deadline = Instant::now() + PATIENCE;
    while !record.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    let record: Value = serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
    let pid = record["pid"].as_u64().unwrap();
    assert!(alive(pid));
    assert_eq!(board.steps("warm"), [(0, 1)]);
    let (status, workers) = board.http("GET", "/workers", Some(&board.admin), None);
    assert_eq!(status, 200);
    let scaler = workers
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == "scaler")
        .expect("board up registers its scaler");
    assert_eq!(scaler["kind"], "scaler");
    assert_eq!(scaler["capabilities"], json!(["warm"]));

    // Ctrl-C: the instance stops, its slot is disabled, then the board.
    let sent = Command::new("kill")
        .args(["-INT", &board.child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    let deadline = Instant::now() + PATIENCE;
    let exited = loop {
        if let Some(status) = board.child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "board up did not stop");
        thread::sleep(Duration::from_millis(100));
    };
    assert!(exited.success(), "{exited}");
    assert!(!alive(pid), "the instance stopped with the board");

    // Its slot was disabled and the step recorded, as the log shows.
    let again = Board::start_on(&board, "serve");
    assert_eq!(status_of(&again.slots("warm"))[0], "disabled");
    assert_eq!(again.steps("warm"), [(0, 1), (1, 0)]);
    again.replay_check();
}

#[cfg(unix)]
impl Board {
    /// `board <command>` again on `board`'s database, which must have
    /// stopped: the admin token is `board`'s.
    fn start_on(board: &Board, command: &str) -> Board {
        let mut child = Command::new(BOARD)
            .arg(command)
            .arg("--db")
            .arg(board.path("board.sqlite"))
            .arg("--policies")
            .arg(repo("policies"))
            .arg("--pools")
            .arg(board.path("pools"))
            .args(["--addr", "127.0.0.1:0"])
            .env("RUST_LOG", "warn")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("[again] {line}");
                if let Some(url) = line.strip_prefix("board: serving ") {
                    let _ = tx.send(url.to_owned());
                }
            }
        });
        let url = rx.recv_timeout(PATIENCE).expect("the board serves again");
        Board {
            child,
            url,
            admin: board.admin.clone(),
            root: board.root.clone(),
            _dir: None,
        }
    }
}

/// Whether process `pid` runs, and is not a zombie.
#[cfg(unix)]
fn alive(pid: u64) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => !stat
            .rsplit(')')
            .next()
            .is_some_and(|rest| rest.trim_start().starts_with('Z')),
        Err(_) => Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success()),
    }
}

/// Send one request to a built-in provider; its answer.
fn provider(name: &str, state: &Path, mut request: Value) -> Value {
    request["state_dir"] = json!(state);
    let out = assert_cmd::Command::new(BOARD)
        .args(["provider", name])
        .write_stdin(request.to_string())
        .timeout(PATIENCE)
        .assert()
        .success();
    serde_json::from_slice(&out.get_output().stdout).unwrap()
}
