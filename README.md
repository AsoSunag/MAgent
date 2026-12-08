# MAgent

A human-in-the-loop multi-agent backbone.

The current architecture and README plan live in this design doc: [Human-in-the-loop multi-agent backbone: architecture and README plan](https://claude.ai/artifact/FyTqF4MW9bt9i5gffurdjr).

## Development

The core is a Rust workspace (`crates/`), MIT licensed. With stable Rust installed:

```sh
cargo build --workspace
cargo test --workspace
```

`scripts/ci.sh` (or `scripts/ci.ps1` on Windows) runs the same checks as `.github/workflows/ci.yml`: `cargo fmt --check`, `cargo clippy -D warnings` and `cargo test`. Event JSON is frozen in insta snapshots under `crates/magent-core/tests/snapshots`; after an intended format change, rerun the tests with `INSTA_UPDATE=always` and review the snapshot diff.

Task types are defined by policy files in `policies/`, one YAML file per type, named after it (`policies/release-notes.draft.yaml` holds `type: release-notes.draft`). Each says who may create and claim the type, its lease length, its autonomy level and the JSON Schemas for its inputs and results. They are checked at startup: an unknown key, a bad value or a schema that does not compile stops the server with the file name and the reason. Workers are registered in the event log: each worker has its own stream (`worker_registered`, `worker_capabilities_changed`, `worker_disabled`, `worker_enabled`, `worker_version_changed`, `worker_token_rotated`) and the `workers` table is its projection, rebuilt by `board replay` with the tasks. A worker is an `agent`, a `human`, a `copilot` (a person working with an assistant) or a `connector`. A claim needs the worker listed in the type's `claim.workers` and the type listed in the worker's `capabilities`. Until the registry routes land (week 2, day 2), `fixtures/workers.dev.yaml` registers the dev workers at startup.

The HTTP API (`magent_server::router`) serves the task commands and reads: `POST /tasks` (create; 201, or 200 with the existing task when the `idempotency_key` was used before), `GET /tasks` (filter with `?state=` and `?type=`), `GET /tasks/{id}`, `PATCH /tasks/{id}` (update, with `expected_version`), `POST /tasks/{id}/cancel`, `POST /tasks/{id}/comments` and `GET /tasks/{id}/events`. Every request needs `Authorization: Bearer <token>`. The board stores only a SHA-256 hash of each token, bound either to a worker or to the admin role, and the worker record decides who the token acts as: an agent as itself, a human or copilot as its owner (with the worker attached), a connector under its id. A token's scope is checked first: admin may do anything, a worker token any task command as its actor, a connector token only create, update, cancel and comment. Until day 2, `fixtures/tokens.dev.yaml` issues fixed dev tokens to the dev workers. Errors are `{"error": {"rule", "reason", "event"}}` with 400 (malformed request or invalid inputs), 401 (no token, or one the board never issued or has revoked), 403 (the token's scope, rule `policy.scope`, or the policy refuses the actor), 404 (unknown task) or 409 (stale `expected_version`, or a state such as claimed that forbids the command); `event` names the `command_rejected` event a refused command wrote.

The lease routes let an agent take a task: `POST /tasks/claim` (the next queued task of a `task_type`, highest priority first; 201, or 204 when none is queued) and `POST /tasks/{id}/claim` answer with the `lease`; then `POST /leases/{id}/heartbeat` (the first one starts the task), `/release` (back to the queue) and `/submit` (with the `result`, checked against the type's `output_schema`; L0 to L2 then wait in `awaiting_approval`, L3 and L4 go to `done`). A lease that gets no heartbeat for `lease_seconds` expires: the server's sweeper writes `lease_expired` and puts the task back in the queue.

## Running the board

The `board` binary (crate `magent-cli`) runs the server and is a client of its HTTP API. Build it with `cargo build -p magent-cli` (it lands in `target/debug/board`) or install it with `cargo install --path crates/magent-cli`. From the repo root:

```sh
cargo run -p magent-cli -- serve        # http://127.0.0.1:7700, database board.sqlite
```

`board serve` reads `policies/`, `fixtures/workers.dev.yaml` and `fixtures/tokens.dev.yaml` by default (see `board serve --help` to change them, the address or the sweep interval; `--no-dev-fixtures` skips the two fixtures) and stops with the file name and the reason if any of them is broken. The first start on a database prints an admin token (`board: admin token (shown once, keep it safe): mgt_...`) on stderr; it is never shown again, and later starts print none. In another shell, the client commands take the URL and token from `--url`/`--token` or from `BOARD_URL`/`BOARD_TOKEN`:

```sh
export BOARD_TOKEN=dev-human-gautier
board task create --type release-notes.draft --input range=v1.2..v1.3
board task list --state queued
board task update <task> --priority 5            # --expected-version defaults to the version just read
board task comment <task> "ship it"
board task events <task>

export BOARD_TOKEN=dev-agent-release-notes
board claim --type release-notes.draft           # prints the lease; add --hold to heartbeat until Ctrl-C
board heartbeat <lease>
board submit <lease> --result '{"markdown": "# v1.3"}'
```

`--input key=value` sets a string input and `--input-json key=<json>` any other; on update they are merged into the task's current inputs. Every client command takes `--json` to print the API's answer as one JSON line instead of a summary. A refused command exits with code 1 and prints the status, the rule and the `command_rejected` event that recorded it. `board replay --check --db board.sqlite` compares the tasks and workers tables with the fold of the event log and exits 1 if they differ; `board replay --rebuild` folds them again. Both are safe while the server runs.

The end-to-end tests (`crates/magent-cli/tests/e2e.rs`) start a real `board serve` on a temp database and drive it with the CLI and raw HTTP, including a worker killed mid-task whose lease expires and whose task returns to the queue.
