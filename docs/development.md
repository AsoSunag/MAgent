# Developing MAgent

How to build and test the code, run the board by hand, and the reference for the HTTP API, the CLI, pipelines, metrics, the demo scripts, session transcripts, the reference worker and the GitHub intake. The [README](../README.md) is the overview; [concepts.md](concepts.md) and [design-decisions.md](design-decisions.md) explain the model and why it is built this way, and [publishing.md](publishing.md) holds the publish gate: the history scans and the steps that make the repository and its images public.

## Build and test

The core is a Rust workspace (`crates/`), MIT licensed. With stable Rust installed:

```sh
cargo build --workspace
cargo test --workspace
```

`scripts/ci.sh` (or `scripts/ci.ps1` on Windows) runs the same checks as `.github/workflows/ci.yml`: `cargo fmt --check`, `cargo clippy -D warnings` and `cargo test`, then `tsc --noEmit`, `eslint` and `vitest` (Node 22 or later) for each TypeScript package: the worker in `workers/release-notes-agent` and the GitHub intake in `connectors/github-intake`. The web UI in `web/` has its own job in CI, which also runs its browser tests on Ubuntu: see [The web UI](#the-web-ui). Event JSON is frozen in insta snapshots under `crates/magent-core/tests/snapshots`; after an intended format change, rerun the tests with `INSTA_UPDATE=always` and review the snapshot diff.

Task types are defined by policy files in `policies/`, one YAML file per type, named after it (`policies/release-notes.draft.yaml` holds `type: release-notes.draft`). Each says who may create and claim the type, its lease length, its autonomy level and the JSON Schemas for its inputs and results. They are checked at startup: an unknown key, a bad value or a schema that does not compile stops the server with the file name and the reason. Since week 6 the files seed the board rather than being read on every start: each type the event log does not know yet is written to it as `policy_created` (actor `system`, naming its file), on the type's own policy stream, and from then on the board runs on the policies its log holds. A file that differs from the log's policy of its type changes nothing, and `board serve` says which files are behind (`board: policies/chore.yaml differs from the board's policy of chore (L0 in the file, L1 on the board); the board keeps its own`). A rung change is an `autonomy_changed` event (from, to, the reason, the channel and the type's counts at that moment); `board replay` rebuilds the `policies` table from both, and `board policy export --db board.sqlite [--dir policies] [--type T]` writes the board's policies back to `<type>.yaml` files, or to stdout with `--dir -`, opening the database read-only like `board metrics`. An exported file loads back to the same policy. Leaving L3 drops the type's `review` block, since only L3 samples results. Since week 6 day 2 a running board takes new types and rung changes from people, through events. Only an admin person may: the admin token, or a person named with `board serve --admin PERSON` (repeatable, or comma-separated in `BOARD_ADMINS`), by the id their human and copilot workers act as. `POST /policies` (`{"type", "autonomy", "reason", "description"?, "input_schema"?, "output_schema"?, "channel"?}`; 201) creates a type from the chore template: people create it, a person or their copilot claims it, another person approves it, and a claim lasts ten minutes; the name takes lowercase letters, digits, `-`, `_` and `.`. `POST /policies/{type}/rung` (`{"to", "reason", "expected_revision"?, "channel"?}`) moves it, recording the type's counts at that moment as `evidence`. Both need a `reason`, refuse a rung above L2 without an output schema (400 `policy.invalid_policy`), and refuse anyone else 403 (`policy.admin_only`, or `policy.scope` for a connector token), writing `command_rejected` on the type's policy stream. A stale `expected_revision` is 409. The board checks the whole set as it would be, appends one event and swaps the set in, so the change applies at once, without a restart. The channel is `ui` for a signed-in session and `cli` (or the body's `mcp`) for a bearer token. A worker still needs the new type in its `capabilities` to claim it (`board worker can`). From the CLI: `board policy create TYPE --rung L0 --reason "..." [--description ...] [--input-schema FILE] [--output-schema FILE]` and `board policy rung TYPE L1 --reason "..." [--expected-revision N]`. Workers are registered in the event log: each worker has its own stream (`worker_registered`, `worker_capabilities_changed`, `worker_labels_changed`, `worker_disabled`, `worker_enabled`, `worker_version_changed`, `worker_token_rotated`) and the `workers` table is its projection, rebuilt by `board replay` with the tasks. A worker is an `agent`, a `human`, a `copilot` (a person working with an assistant) or a `connector`. A type's `claim.kinds` may name agents and humans: a person claims through a worker record of kind `human` (or `copilot`), held to the same check as an agent, so a claim needs the worker listed in the type's `claim.workers` and the type listed in the worker's `capabilities`. A task is updated or cancelled only by the actor that created it (the same person through any of their worker records, or the same agent at any version) or by the admin; the type's `create` rule decides only who may create. Cancelling a claimed or in-progress task ends its claim: `task_cancelled` names the lease and the lease is deleted in the same transaction. A type's `approve` block (`kinds: [human]`, optionally `workers: [...]`; left out, any person) says who reviews a result that awaits approval. Only humans approve: `agent`, `pipeline` or `connector` in `approve.kinds` stops startup, and a person acting through a `copilot` worker is refused. Whoever submitted a result can never approve or reject it, a person included, whichever of their worker records they use. Workers are registered with the admin token, through the registry routes or `board worker`; no file is read at startup.

The HTTP API (`magent_server::router`) serves the task commands and reads: `POST /tasks` (create; 201, or 200 with the existing task when the `idempotency_key` was used before; an optional `requires`, a list such as `["gpu=true", "region in (eu, fr)"]`, adds to the type's `claim.requires`, and the task's `requires` are both, the policy's first), `GET /tasks` (filter with `?state=` and `?type=`), `GET /tasks/{id}` (both add `"unmatched": true` to a blocked or queued task whose `requires` no active worker could meet), `PATCH /tasks/{id}` (update, with `expected_version`), `POST /tasks/{id}/cancel` (also on a claimed task: the claim ends with it; an optional `expected_version` refuses the cancel with 409 if the task changed since it was read, as an update does, and without one the cancel applies to the task as it is), `POST /tasks/{id}/comments`, `GET /tasks/{id}/events`, `GET /policies` (each task type's `autonomy`, `description`, `intake` block, `input_schema`, `output_schema`, the policy stream's `revision`, and `can_create`, whether the caller may create one, computed like the inbox; for any valid token; who may create, claim or approve is not shown otherwise), `GET /policies/{type}` (week 6: the policy document as the log holds it, and its policy events, refusals included), `POST /policies` and `POST /policies/{type}/rung` (week 6, admin people only: see below), `GET /metrics/ladder` (week 6: the ladder's counts and rates, the same JSON as `board metrics --json` from the same function; `?type=` keeps one type), `GET /inbox` (what the token's holder may do next: the queued tasks its worker may claim, as `claim`, and the results it may review, as `review`, newest first, by the same checks the commands would meet), and the approval gate: `POST /tasks/{id}/approve` (no body; `result_approved`, the task is `done`) and `POST /tasks/{id}/reject` (with `{"feedback": "..."}`, which must not be blank; `result_rejected`, the task goes back to `queued` with the feedback on it). Both record the version of the worker whose result it was. A task awaiting approval shows its `submission` (who submitted, through which worker, at which version), and a rejected one its latest `feedback`. Every request needs `Authorization: Bearer <token>`, or a web UI session (see below). The board stores only a SHA-256 hash of each token, bound either to a worker or to the admin role, and the worker record decides who the token acts as: an agent as itself, a human or copilot as its owner (with the worker attached), a connector under its id. A token's scope is checked first: admin may do anything, a worker token any task command as its actor, a connector token only create, update, cancel and comment (never approve or reject), and only the admin may use the registry. The registry routes are `POST /workers` (register; 201 with the worker's `token`, shown once), `GET /workers`, `GET /workers/{id}` (the worker and its events), and `POST /workers/{id}/disable` (revokes its tokens and, in the same transaction, releases every lease it holds: each task gets `lease_released` by the system with reason `worker_disabled` and goes back to the queue), `/enable` (no token comes back: rotate one), `/capabilities` (task types the board knows) and `/rotate-token` (a new token, revoking the old). Since week 6 day 3 the registry also has `POST /workers/{id}/invite`, `POST /join`, `GET /workers/{id}/tasks` and `GET /tls/root.pem`, for workers on other machines: see [Remote workers](#remote-workers). Errors are `{"error": {"rule", "reason", "event"}}` with 400 (malformed request or invalid inputs), 401 (no token, or one the board never issued or has revoked), 403 (the token's scope, rule `policy.scope`; someone other than the creator or the admin changing a task, `policy.not_creator`; a submitter reviewing its own result, `policy.self_approval`; a claim whose worker's labels miss one of the task's requirements, `claim.requirements`, naming them; or the policy refuses the actor), 404 (unknown task or worker), 409 (stale `expected_version` on an update or a cancel, or a state such as claimed that forbids the command) or 410 (a heartbeat, release or submit on a lease whose task was cancelled, rule `lease_cancelled`); `event` names the `command_rejected` event a refused command wrote.

Since week 7, day 3, pools are board state too (design decision 19). One YAML file per pool in `pools/` (`board serve --pools DIR`, `pools` by default; a missing directory is no pools), named after it, describes a kind of agent worker a scaler may start: `pool`, `provider` (`process`, `docker`, `fake` or an external one), a free-form `start` block for the provider (kept in the log and readable by any valid token, so never a secret: name an environment variable or file the provider reads instead), `worker` (`kind: agent`, `owner`, `capabilities`, `labels`), optional `resources`, and `scale` (`max`, and `min` 0, `tasks_per_worker` 1, `idle_seconds` 300 and `cooldown_seconds` 30 by default, and an optional `max_worker_hours_per_day`). The files seed the board as `pool_created` on each pool's own stream, like policies; `GET /pools` and `GET /pools/{name}` (with its events) read them for any valid token, and `PATCH /pools/{name}` (`{"changes": <JSON merge patch>, "reason", "expected_revision"?, "channel"?}`) changes one, admin people only, as one `pool_changed` holding the whole pool after the change. `GET /demand` groups the queued and claimed tasks by type and requirements (`queued`, `claimed`, `oldest_queued_at`, `oldest_wait_seconds`, the active `workers` and the `pools` that could claim them, first choice first, and `unmatched`), and gives each pool the queued work it is first choice for and the size that wants (`wanted`, between `min` and `max`). `board replay` rebuilds and checks the `pools` table with the others.

Since week 7, day 4, a scaler starts and stops workers from the pools (design decision 19). `board up` is `board serve` with a scaler beside it, in one process: it registers the worker `scaler` (kind `scaler`, for every pool), keeps its token in memory, keeps the instances' state next to the database (`board.sqlite.scale/`), and on Ctrl-C stops every instance and disables every slot before the board stops. `board scale` runs the same loop against any board, with a scaler's token: register one with `board worker register --id scaler --kind scaler --owner admin --can drafters` (its capabilities are the pools it may scale). Each look reads `/demand`, then for each pool lists the provider's instances and the pool's slots (`GET /pools/{name}/slots`), stops slots whose instance is gone, starts slots from the lowest free one up to the wanted size (`POST /pools/{name}/slots/{n}/start` answers the slot's worker and a one-time join code, which the instance trades for its own token), stops idle instances from the top slot down (`POST /pools/{name}/slots/{n}/stop`), and records each change of size (`POST /pools/{name}/scaled`, a `pool_scaled` event on the pool's stream). A provider is a program that reads one JSON request on stdin (`call`: `describe`, `start`, `stop` or `list`, with the provider's `config` and a `state_dir`) and answers JSON on stdout; `process` and `fake` are built in, and any other `NAME` is `providers.NAME.command` in `scale.yaml` or `magent-provider-NAME` on the path. `scale.yaml` on the scaler's machine (`--scale-config`, `scale.yaml` by default; a missing file is no limits) lowers what the provider detects:

```yaml
providers:
  process:
    cpus: 6            # all cores but one by default
    memory: 8G         # half the free memory by default
    max_instances: 4
    resources: { gpu: 1 }   # named resources a pool's `resources` can ask for
```

`--cpus`, `--memory` and `--max-instances` lower it further, never raise it. The `process` provider runs a pool's `start.command` (with `start.env` and `start.cwd`) as a child process in `<state>/process/<pool>-<slot>/`, with `BOARD_URL`, `BOARD_TOKEN_FILE` (the slot's token, mode 0600), `MAGENT_POOL`, `MAGENT_SLOT` and `MAGENT_WORKER` set, and its output in `log` there.

The lease routes let an agent (or a person, through a `human` worker record) take a task: `POST /tasks/claim` (the next queued task of a `task_type`, or since week 7 of any of `task_types` the worker may claim, highest priority first, that the worker's labels match; 201, or 204 when none is queued) and `POST /tasks/{id}/claim` answer with the `lease`; then `POST /leases/{id}/heartbeat` (the first one starts the task), `/release` (back to the queue) and `/submit` (with the `result`, checked against the type's `output_schema`; L0 to L2 then wait in `awaiting_approval`; L4 is applied at once (`result_applied`, then `done`), and so is L3 except a deterministic sample, the type's first result and then one in every `review.sample_every` (default 5), which waits for a person like L2). A claim and a heartbeat may carry the worker's `version`: one that differs from the registry's writes `worker_version_changed` first, and `task_claimed` and `result_submitted` record the version the worker runs. A lease that gets no heartbeat for `lease_seconds` expires: the server's sweeper writes `lease_expired` and puts the task back in the queue.

### Web UI sessions

Week 6 adds sign-in for the web UI (design decision 13). `POST /session` with `{"token": "<a human worker's token>"}` and `Content-Type: application/json` answers 201 with the worker, a `csrf_token` and `expires_at`, and sets the `magent_session` cookie: `HttpOnly`, `SameSite=Strict`, `Path=/`, 12 hours, and `Secure` when a TLS proxy in front sends `X-Forwarded-Proto: https`. Only a live token of an active `human` worker signs in: an agent's, a copilot's or a connector's token, and the admin token, get 403 `session.people_only`, an unknown or revoked one 401, and any other content type 415. The board keeps only a SHA-256 hash of the session's secret, in the `sessions` table; a session is not a command and writes no event. A request with no `Authorization` header and the cookie acts as that person through their worker, like their token; every such request other than `GET` or `HEAD` must send the session's CSRF token in `X-CSRF-Token`, or it is refused 403 `csrf` before anything runs. `GET /session` answers who is signed in and the CSRF token again, for a page that reloads, and `trace_ui`, the trace viewer named by `board serve --trace-ui URL` (`BOARD_TRACE_UI`; an `http` or `https` URL, else the board does not start) or `null`; `DELETE /session` (with the CSRF token) signs out and clears the cookie. Rotating the worker's token or disabling the worker ends its sessions. Behind a TLS proxy, the proxy must overwrite `X-Forwarded-Proto` with the scheme the client used, never pass on the client's own value: otherwise a client on plain HTTP could send `X-Forwarded-Proto: https` and get a `Secure` cookie, or the reverse. Caddy's `reverse_proxy` in `docker/Caddyfile` sets it; [remote-workers.md](remote-workers.md#any-other-proxy) has the same for other proxies.

### The web UI

Week 6 day 4 (design decision 13). `board serve` serves a web UI at `/ui` from the same port: sign in with your human worker's token, then the inbox, the task list (filter by state and type, search the titles), a task's inputs, result and history, and New task, a form built from the type's input schema for the types you may create. It is a client of the API above, signed in with a session, and adds no rule of its own.

Day 5 adds the rest:

- **Review.** A result awaiting approval has Approve and Reject on its task page; Reject needs feedback. They call `POST /tasks/{id}/approve` and `/reject`, so the board's rules hold: a result you submitted, yourself or through your copilot, shows no buttons, and the board refuses it anyway. A resubmitted result opens on *Changes since submission N*: a line diff against the submission before it, rebuilt from the task's `result_submitted` events. A result's text fields are shown with their newlines, as plain text.
- **Runs.** Every task with children, as a tree built from each task's `parent`, with each child's state and how many are done.
- **Ladder.** Each task type's rung beside its approval and rework rates from `GET /metrics/ladder`. An admin person (`board serve --admin`) picks a rung to move a type, with a reason, through `POST /policies/{type}/rung` with the `expected_revision` the page read, and creates a type from the chore template with *New type* (`POST /policies`; L0 to L2 from the form, since a type above L2 needs an output schema). *Recent changes* lists the policy events of every type, without the seeds from `policies/`.
- **Workers.** Every worker with its kind, where it runs, its status and when it was last seen; a worker's detail adds its capabilities and its claims, current and past, from `GET /workers/{id}/tasks`. An admin person invites a worker (registering it if new), rotates its token and disables or enables it. *Last seen* and *where* come from the `seen` field of `GET /workers`: the time, address and TLS of the worker's last request since the board started, kept in memory only; a loopback address shows as *this machine*.

The registry routes take an admin person's web UI session as well as the admin token: `POST /workers/{id}/disable`, `/enable`, `/rotate-token` and `/invite`. Not their bearer token: a copilot's token acts as its owner, and a task body steering Claude must not reach the registry. The event records the person. From a session, `rotate-token` answers with a join code like an invite, never the token: the old token stops working at once and the worker's machine runs `board worker join` again. From a session, `rotate-token` and `invite` refuse a `human` or `copilot` worker that acts as another person (403 `registry.another_person`), new or registered: its join code would hand over that person's token, and their approvals. The admin token still may. `GET /session` says whether the signed-in person is an `admin`, so the page offers these changes only then.

The UI is a TypeScript package in `web/`, built by Vite into `web/dist`, with no framework and no runtime dependencies. `crates/magent-server/build.rs` embeds `web/dist` in the binary (or the directory `MAGENT_WEB_DIST` names), so build the UI before the board:

```sh
cd web && npm ci && npm run build && cd ..
cargo build -p magent-cli
```

Under Docker Compose the board's port is published on the machine's loopback, so the UI is at `http://127.0.0.1:7700/ui` (`MAGENT_BOARD_PORT` moves it), and `MAGENT_ADMINS` in `.env` names the admin people. [web-ui.md](web-ui.md) is the walkthrough for people. A board built without it answers `/ui` with a page that says so; the API is unaffected. Every `/ui` answer carries a strict Content Security Policy (`magent_server::UI_CSP`): no inline script or style, and nothing from another origin, so the page uses the system's fonts. Light or dark follows the system setting.

For work on the page, `npm run dev` in `web/` serves it with hot reload at `http://localhost:5173/ui/` and passes the API routes to a board at `BOARD_URL` (default `http://127.0.0.1:7700`). `npm test` runs the unit tests (vitest), and `npm run e2e` the browser tests (Playwright, Chromium) against a real `board serve` started from `target/debug/board` or `BOARD_BIN`: run `npx playwright install chromium` once, or set `PLAYWRIGHT_CHANNEL=chrome` to use an installed Chrome.

### Remote workers

Week 6 day 3 (design decision 17; the walkthrough is [remote-workers.md](remote-workers.md)). `POST /workers/{id}/invite` (admin token only; 201, `Cache-Control: no-store`) answers with a one-time join `code` (`mgj_…`), its `expires_at` 15 minutes on, the `worker`, and `ca_fingerprint` when `board serve --tls-root` names the TLS proxy's certificate authority; never a token. An empty body invites a registered, active worker (403 `scope` for any other token, 404 if unknown, 409 `invalid_state` if disabled); a body `{"kind", "owner", "capabilities"?, "version"?}` registers it first, through the ordinary register command (409 `already_exists` if it exists). A newer invite replaces a code still waiting. `POST /join` with `{"code"}` needs no token and answers 201 with the `worker` and its new `token`, issued by the ordinary rotate (`worker_token_rotated`, actor: the worker), which revokes any earlier token; an unknown, used, replaced or expired code is 401 `join.invalid_code`, and a worker disabled since the invite 409. The board keeps only each code's SHA-256 hash, in the `join_codes` table (operational state, like tokens; migration `0007`). `GET /tls/root.pem` serves that authority as PEM, with no token, or 404 `tls.no_root`. `GET /workers/{id}/tasks` (any valid token; `?limit=`, default 50, at most 500) answers `{"worker", "current", "past"}`: each claim's `task`, `task_type`, `title`, `lease`, `worker_version`, `claimed_at`, `ended_at`, `decided_at`, `outcome` (`claimed`, `in_progress`, `awaiting_approval`, `approved`, `rejected`, `applied`, `released`, `expired` or `cancelled`) and `reason` (the feedback, or the release or cancel reason), folded from the events of the tasks the worker claimed; `past` is newest first.

Rate limits, per client address and kept in memory: `POST /join` takes 5 tries a minute; an address that sends 5 tokens the board does not know in a minute, on any route or to `POST /session`, gets 429 `rate_limited` with `Retry-After` on every request that carries a token until the minute is up. Loopback is not counted. The address is the TCP peer's, or the last address in `X-Forwarded-For` when the peer is a proxy named with `board serve --trusted-proxy ADDRESS|NETWORK` (repeatable, or comma-separated in `BOARD_TRUSTED_PROXIES`).

`board serve --tls-root PATH` (`BOARD_TLS_ROOT`) names the proxy's certificate authority, read when asked, so the proxy may create it after the board starts. Every CLI command refuses an `http://` board URL that is not `localhost` or a loopback address unless `--insecure` (`BOARD_INSECURE=1`), takes its token from `--token`, `BOARD_TOKEN`, `--token-file` or `BOARD_TOKEN_FILE`, and trusts the system's roots plus `--ca-cert` (`BOARD_CA_CERT`). The CLI's commands:

```sh
board worker invite laptop-agent --kind agent --owner gautier --can release-notes.draft \
  --join-url https://board.example.com       # with the admin token; prints the join command
board worker join --url https://board.example.com --code mgj_... [--fingerprint SHA256] \
  [--token-file PATH]                        # on the worker's machine; no token needed
board worker tasks laptop-agent [--limit 20] # what it holds, and what came of its claims
```

The release-notes worker, the GitHub intake and the MCP server take the same `BOARD_INSECURE` (or `--insecure`) and `BOARD_TOKEN_FILE`, and trust a pinned authority through `NODE_EXTRA_CA_CERTS`.

## Running the board

The `board` binary (crate `magent-cli`) runs the server and is a client of its HTTP API. Build it with `cargo build -p magent-cli` (it lands in `target/debug/board`) or install it with `cargo install --path crates/magent-cli`. From the repo root:

```sh
cargo run -p magent-cli -- serve        # http://127.0.0.1:7700, database board.sqlite
```

`board serve` reads `policies/` by default (see `board serve --help` to change it, the address or the sweep interval) and stops with the file name and the reason if a policy is broken. The first start on a database prints an admin token (`board: admin token (shown once, keep it safe): mgt_...`) on stderr; it is never shown again, and later starts print none. With `--admin-token-file PATH` it writes the token to that file instead, readable by its owner only, and prints none (Docker Compose uses this); a later start leaves the file as it is. `GET /health` is the one route that needs no token, and `board health --url URL` exits 0 if a board answers there. In another shell, the client commands take the URL and token from `--url`/`--token` or from `BOARD_URL`/`BOARD_TOKEN`. Register the workers with the admin token first; each `register` prints the worker's token once:

```sh
export BOARD_TOKEN=<admin token>
board worker register --id release-notes-agent --kind agent --owner gautier --can release-notes.draft
board worker register --id gautier --kind human --owner gautier    # a person at the CLI
board worker list
board worker show release-notes-agent
board worker can release-notes-agent release-notes.draft            # replace its capabilities
board worker labels release-notes-agent net=internal model=opus --reason "drafts read internal repos"  # replace its labels
board worker rotate-token release-notes-agent                        # new token, old one revoked
board worker disable release-notes-agent --reason "retired"         # also releases its claims
board pool list                                                     # week 7: the pools a scaler may start workers from
board pool change drafters --min 1 --max 4 --reason "release week"  # admin people only; --set worker.labels.gpu=true for any field
board pool export --db board.sqlite --dir pools                     # the board's pools back to pools/*.yaml
board demand                                                        # the waiting work, and the workers and pools that could take it
board up --db board.sqlite --pools pools                            # week 7, day 4: the board and a scaler in one process
BOARD_TOKEN=<scaler's token> board scale --scale-config scale.yaml  # or a scaler on its own, against any board

export BOARD_TOKEN=<gautier's token>
board task create --type release-notes.draft --input range=v1.2..v1.3
board task create --type chore --input what=rebuild --require gpu=true --require "region in (eu, fr)"  # week 7: only a worker with these labels
board task list --state queued
board task update <task> --priority 5            # --expected-version defaults to the version just read
board task comment <task> "ship it"
board task events <task>
board task tree <run>                            # a pipeline run and every task below it, with states

export BOARD_TOKEN=<release-notes-agent's token>
board claim --type release-notes.draft           # prints the lease; add --hold to heartbeat until Ctrl-C
board claim --type chore --type classify-task    # week 7: the next task of either type that this worker's labels match
board heartbeat <lease> --worker-version 0.2.0   # reports the version the worker runs
board submit <lease> --result '{"markdown": "# v1.3"}'   # or --file result.json

export BOARD_TOKEN=<gautier's token>
board inbox                                       # tasks to claim, results to review
board task show <task>                            # who submitted, and the latest feedback
board reject <task> --feedback "Group the fixes by component"   # back to the queue
board approve <task>                              # done
```

A person whose worker record may claim the type works a task the same way an agent does: `board claim <task> --hold`, then `board submit <lease> --file result.json`. Nobody can approve or reject a result they submitted, except with the admin token: an admin may approve their own work, so one person can run the board and sign off.

`--input key=value` sets a string input and `--input-json key=<json>` any other; on update they are merged into the task's current inputs. Every client command takes `--json` to print the API's answer as one JSON line instead of a summary. A refused command exits with code 1 and prints the status, the rule and the `command_rejected` event that recorded it. `board replay --check --db board.sqlite` compares the tasks and workers tables with the fold of the event log and exits 1 if they differ; `board replay --rebuild` folds them again. Both are safe while the server runs.

The end-to-end tests (`crates/magent-cli/tests/e2e.rs`) start a real `board serve` on a temp database and drive it with the CLI and raw HTTP, including a worker killed mid-task whose lease expires and whose task returns to the queue.

## Tracing

`board serve` exports one span per task command over OTLP when `OTEL_EXPORTER_OTLP_ENDPOINT` is set, and none otherwise (design decision 14). Compose's `--profile otel` runs Jaeger beside the board and points the board at it. A claim answers with `trace` (the run's `trace_id` and the claim's `traceparent`) when tracing is on, and `GET /tasks/{id}/trace` names a task's run and its trace id. The release-notes workers, the MCP server and the GitHub intake export their spans into the same trace when the same variable is set for them. See [Tracing](tracing.md).

## Pipelines

A task type with a `spawn` block is a pipeline (week 3, D9): its result is a plan, a list of children with a `step` name, a `type`, a `title`, `inputs` and the steps it waits on (`deps`). Where the run's result takes effect (approved at L0 to L2, applied on submit at L3 and L4), the board checks the plan against `spawn` (the types it may name, `max_children`, `max_depth`, deps that name known steps, no cycles) and writes every child in one transaction, each keyed `<run id>:<step>`, or none and refuses the result with the reason. A retried run finds its children by those keys and creates nothing twice. A child whose deps are not all done waits `blocked`; when its last dep is done, the same transaction writes `task_unblocked` and the child joins the queue. A cancelled dep leaves its dependants blocked, and cancelling a run cancels its open children; a cancel is final. A claim of a child carries `dep_results`, each dep's step name and result, so a worker reads what came before it without new routes. `board task tree <run>` shows a run and everything below it.

`release-notes.run` is the demo pipeline: the planner (L4) asks for one `summarise-pr` per merged PR (L4), a `release-notes.draft` in French that waits on every summary (L2), one `translate` per language that waits on the draft (L3: the type's first result and then one in every five wait for a person, the rest apply on submit), and a `sign-off` by a person (L0).

## Ladder metrics

`board metrics --db board.sqlite` reads the event log and prints, per task type and per worker version within it, the results submitted, applied without review (`result_applied`, L3 and L4), approved and rejected by a person, and reworked (submitted again after a rejection), with two rates:

- **approval rate**: approved over approved plus rejected, so only the results a person reviewed count; `-` until one is.
- **rework rate**: reworked over submitted.

For example, after a draft was rejected once and a new drafter version shipped:

```text
TYPE / VERSION                        SUBMITTED  APPLIED  APPROVED  REJECTED  REWORKED  APPROVAL  REWORK
release-notes.draft                           3        0         2         1         1       67%     33%
  0.2.0+claude-opus-5-5.c85f79d0              2        0         1         1         1       50%     50%
  0.3.0+claude-opus-5-5.0f3a91b2              1        0         1         0         0      100%      0%
summarise-pr                                  7        7         0         0         0         -      0%
  0.2.0+claude-haiku-5-5.5e1c07aa             7        7         0         0         0         -      0%
```

A result counts under the version of the worker that produced it, which `result_submitted`, `result_applied`, `result_approved` and `result_rejected` each record; week 1 events have none and count as `unknown`. `--type` keeps one task type and `--json` prints `{"by_type": [...], "by_version": [...]}`. `GET /metrics/ladder` serves the same JSON to any valid token, from the same function (`Store::ladder_metrics`). Like `board replay`, it opens the database read-only and refuses a file whose schema is behind, naming `board serve` as the way to migrate it; it writes nothing, so it runs beside the server, and since it reads only the log a rebuilt projection gives the same numbers (`metrics_per_type_and_version` in `crates/magent-cli/tests/metrics.rs` checks both).

## The demo

`scripts/demo.sh` (or `scripts\demo.ps1` in Windows PowerShell) runs one release-notes run end to end on a board you started. It registers a worker for each role (or rotates its token if it exists), starts the four worker roles and, with `--intake-env FILE` (`-IntakeEnv`), the GitHub intake with the settings in that file, then waits for a run: from a labelled issue, or created at once with `--range v0.2..v0.3` (`-Range`). It prints the run's tree as it moves, shows each result that waits for a person and asks to approve or reject it, asks for the sign-off (ship or hold) and does it with the person's token, and ends with `board metrics`. The env file holds one `KEY=value` per line, no `export`, with any value that has spaces, `$` or `\` in single quotes, so both scripts read it alike (`demo.sh` sources it, `demo.ps1` parses it); the intake itself reads only its environment. The admin token comes from `BOARD_ADMIN_TOKEN` or a hidden prompt; the workers' tokens and logs go to `.magent/demo/`, which git ignores. Each start appends to the logs after a dated `--- start ---` or `--- restart ---` line, so a restarted script keeps the first attempt's log. Every result and tree the scripts print goes through `board redact` first, which reads stdin and writes it back with the transcript redaction's rules applied (`--summary` adds the counts on stderr). Ctrl-C stops the workers.

```sh
cargo build --release -p magent-cli
(cd workers/release-notes-agent && npm ci && npm run build)
(cd connectors/github-intake && npm ci && npm run build)
target/release/board serve                 # in its own terminal; note the admin token
git tag v0.2 <commit> && git tag v0.3 <commit>   # the range the notes cover
scripts/demo.sh --range v0.2..v0.3         # or --intake-env ~/.magent/github-intake.env and label an issue
```

In Windows PowerShell 5.1, where the execution policy blocks `npm.ps1`, call `npm.cmd`, and run the script with the policy bypassed for that one process:

```powershell
cargo build --release -p magent-cli
cd workers\release-notes-agent; npm.cmd ci; npm.cmd run build; cd ..\..
cd connectors\github-intake; npm.cmd ci; npm.cmd run build; cd ..\..
target\release\board.exe serve            # in its own window; note the admin token
git tag v0.2 <commit>; git tag v0.3 <commit>
powershell.exe -ExecutionPolicy Bypass -File scripts\demo.ps1 -Range v0.2..v0.3
```

The workers use real models (the summaries with `claude-haiku-5-5`, the draft and the translation with `claude-opus-5-5`), so they need `ANTHROPIC_API_KEY` or a signed-in Claude Code, and a run costs money. With `MAGENT_FAKE_MODELS=1` every role answers with the fakes of `demo_run_reaches_done_with_fakes` instead: no key, no cost, and each result is versioned `<version>+fake`, so `board metrics` keeps fake runs apart from real ones. Only then do the scripts take `--yes` (`-Yes`), which approves every review and ships without asking; with real models a person always decides.

CI runs the whole demo that way on every push: `demo-ps51` runs `scripts\demo-ci.ps1` under `powershell.exe` 5.1 on `windows-latest`, and `demo-sh` runs `scripts/demo-ci.sh` on Ubuntu. Each serves a fresh board, tags the checkout's last two merged PRs as `v0.0.1..v0.0.2`, runs the demo with `--yes`, and fails unless the run reaches done and `board metrics` shows every rung (L4, L3, L2, L0) with only `+fake` versions. Both run locally too, after the builds above.

## Session transcripts

A person who works a task with Claude Code can attach the session's transcript to the result, so the reviewer sees how the result was made. Nothing leaves the machine unredacted and nothing is attached without the person saying so.

1. **Claim.** A person's claim (`board claim <task>` with a `human` or `copilot` worker's token) also returns an upload token scoped to that one claim. The CLI writes it, with the board's URL and the task and lease ids, to `.magent/claim.json` in the directory you claimed from, next to a `.gitignore` that keeps it out of git. Agents' claims get no upload token.
2. **Upload.** Add the SessionEnd hook to Claude Code's settings (`~/.claude/settings.json`, or the project's `.claude/settings.json`):

   ```json
   {
     "hooks": {
       "SessionEnd": [
         { "hooks": [ { "type": "command", "command": "board transcript hook" } ] }
       ]
     }
   }
   ```

   When a session ends, `board transcript hook` reads the hook's JSON on stdin, looks for `.magent/claim.json` from the session's directory upward, redacts the transcript and uploads it with the claim's token. A session with no claim above it is left alone. `board transcript attach <file> [--session NAME]` uploads a file by hand, and `board transcript redact <file>` prints what would be uploaded without sending anything.
3. **Confirm.** `board submit <lease> ...` lists the sessions uploaded on the claim and asks, one by one, whether to attach each (`--yes` attaches all, `--no-transcripts` none; no answer is a no). Each confirmed session writes `transcript_attached` (session, size, SHA-256, number of redactions) just before `result_submitted`; the board deletes the rest. A claim that ends any other way (release, expiry, cancel, a disabled worker) deletes all of its waiting uploads. The claim context is removed when the claim ends from the CLI.

Redaction runs in the CLI, before upload, and fails closed (a transcript that is not UTF-8 text is not sent). It replaces with `[REDACTED:<kind>]`, keeping the JSON lines valid: the values of this shell's environment variables whose names look secret (`*_TOKEN`, `*_API_KEY`, `*PASSWORD*`, `*SECRET*`...); Anthropic, GitHub, AWS access key, Slack and the board's own `mgt_`/`mgu_` tokens; bearer headers, private key blocks and passwords in URLs; assignments to secret-looking names (`DB_PASSWORD=...`, `"client_secret": "..."`); and strings of 32 characters or more with high entropy. Plain hex (commit ids, hashes) is kept.

The board keeps the redacted files under its data dir (`board serve --data-dir`, by default the database's name with `.data`, such as `board.data/transcripts/<task>/<lease>/<id>.jsonl`). Routes: `POST /leases/{id}/transcripts?session=...&redactions=N` (the body is the transcript; only that claim's upload token, while the claim is live: 401 for no or an unknown token, 403 `upload_scope` for a board token or another claim's, 409 once the claim ended, 410 if its task was cancelled), `GET /leases/{id}/transcripts` (the claim's uploads, for its holder), `GET /tasks/{id}/transcripts` (those attached) and `GET /transcripts/{id}` (one attached file). An upload is not a command: it writes no event, and only the submit's confirmation is logged. Upload tokens expire after 12 hours.

Attached transcripts are kept for the type's `transcripts.retain_days` (90 by default), counted from the submit that attached them. After that the sweeper deletes the file and writes `transcript_expired` (actor `system`) on the task, so the task's history shows the removal. The two read routes, `GET /tasks/{id}/transcripts` and `GET /transcripts/{id}`, answer only admins, the task's creator, whoever submitted a result with a transcript, and the people the type's `transcripts.read` block allows (`kinds` and `workers`, like `approve`; left out, whoever may approve). Agents, connectors and copilot workers get 403 `policy.transcript_read`. A read writes no event.

## The release notes worker

`workers/release-notes-agent` is the reference worker, in TypeScript: it claims `release-notes.draft` tasks over HTTP, drafts the notes for the task's git range with the Claude Agent SDK (read-only tools; model `claude-opus-5-5` unless `RELEASE_NOTES_MODEL` says otherwise) and submits them for a person to review. Its only required configuration is `BOARD_URL` and `BOARD_TOKEN`. If the task is cancelled while it drafts, the next heartbeat's 410 stops the model run. With `--role planner`, `summariser` or `translator` the same package works the other steps of a `release-notes.run`, each as its own registered worker with its own token and version: the planner (code, L4) lists the merged PRs and returns the plan, the summariser (`claude-haiku-5-5`, L4) summarises one PR, the drafter builds the French notes from the summaries in its claim's `dep_results` (L2), and the translator (L3) translates them; a person signs off (L0). With `--role classifier` it works `classify-task` (L2, week 6): the type a plan step should be, out of the task's `candidates`, from a model (`claude-haiku-5-5` unless `CLASSIFY_MODEL` says otherwise), or `chore` when the model's confidence is below `MAGENT_CLASSIFY_THRESHOLD` (0.7) or it names no candidate. `npm run eval:classify` scores it against 20 hand-labelled steps from the week 1 to 6 plans (`MAGENT_FAKE_MODELS=1` for the keyword fakes). With `--role plan` it works `plan` (L4, week 6, design decision 15): it returns a plan the user confirmed through the MCP server's `create_plan` as `plan.step` children. See [its README](../workers/release-notes-agent/README.md) to run and test it.

## The GitHub intake

`connectors/github-intake` turns labelled GitHub issues into tasks (D10). It is a client of the task API with a connector token, so it can create, update, cancel and comment, and never claim, submit or approve. A task type takes issues through an `intake` block in its policy: `release-notes.run` has `intake: { github: { label: "task:release-notes" } }`, and startup stops if two types list the same label. The connector reads the mapping from `GET /policies`.

Issues arrive two ways, which share one mapping: a poller that lists the repository's issues updated since its cursor every few minutes, and a webhook, `POST /github/webhook`, which checks `X-Hub-Signature-256` over the raw body before parsing it (401 without a valid one), keeps each delivery id for 7 days so a redelivery does nothing, and reads the issue again from GitHub rather than trusting a possibly stale payload. The connector signs in as a GitHub App, the way for any board other people use, so its writes appear as the App's bot; a fine-grained token stays supported for a board one person runs, where the writes appear as that person. `github-intake --check` tests the sign-in and the App's permissions without writing anything. An open issue with the label becomes one task, keyed `github:<owner>/<repo>#<number>`, so a repeated poll, a redelivery or a restart creates nothing new. The title is the issue's title; the inputs are the issue form fields or the keys of a fenced YAML block that the type's `input_schema` declares, plus the whole body as `inputs.description`, which is untrusted: a body cannot set the type, the autonomy or any key the schema does not list. An edit updates the task while it is blocked or queued, and adds one comment once it is claimed. Removing the label or closing the issue cancels the task while nobody works it (a finished run with open children too, which cancels them) and otherwise adds one comment. The write-back keeps one status comment on the issue, edited in place, with the task's id (linked only when `BOARD_PUBLIC_URL` is an address others can open, never a loopback one) and its children's states, plus a `magent:<state>` label, and closes the issue when the sign-off is approved with `decision: ship`. Events from the App's bot account, the status comment and the `magent:` labels are the connector's own and are skipped. See [its README](../connectors/github-intake/README.md) to set it up.
