# Design decisions

The decisions that shape MAgent. For each: what was decided, what it rules out, where the code enforces it, and the tests that prove it. Paths are from the repository root; Rust tests run with `cargo test --workspace`, TypeScript tests with `npx vitest run` in each package. [concepts.md](concepts.md) defines the terms.

1. [A shared task board, not agents talking to each other](#1-a-shared-task-board-not-agents-talking-to-each-other)
2. [Policy in code, not in prompts](#2-policy-in-code-not-in-prompts)
3. [Leases, not locks](#3-leases-not-locks)
4. [One API for humans and agents](#4-one-api-for-humans-and-agents)
5. [Autonomy is earned per task type](#5-autonomy-is-earned-per-task-type)
6. [The event log is the source of truth](#6-the-event-log-is-the-source-of-truth)
7. [Least privilege per claim](#7-least-privilege-per-claim)
8. [Workers are runtime-agnostic](#8-workers-are-runtime-agnostic)
9. [A Rust core and a TypeScript worker](#9-a-rust-core-and-a-typescript-worker)
10. [Personal agent sessions are part of the task record](#10-personal-agent-sessions-are-part-of-the-task-record)
11. [One write path for tasks](#11-one-write-path-for-tasks)
12. [Claude works the board as a person's copilot](#12-claude-works-the-board-as-a-persons-copilot)
13. [The web UI is a person's window on the board, not a new authority](#13-the-web-ui-is-a-persons-window-on-the-board-not-a-new-authority)
14. [A run is one trace](#14-a-run-is-one-trace)
15. [A plan made with Claude becomes a run on the board](#15-a-plan-made-with-claude-becomes-a-run-on-the-board)
16. [Task types and rungs change through events, and only people change them](#16-task-types-and-rungs-change-through-events-and-only-people-change-them)
17. [A worker on another machine joins with a one-time code, over TLS](#17-a-worker-on-another-machine-joins-with-a-one-time-code-over-tls)

## 1. A shared task board, not agents talking to each other

**Decision.** Workers coordinate through the board (the blackboard pattern). A worker claims a task, does it and submits a result; the next task's worker reads that result from its own claim. No worker calls another, and no agent sends another agent a message.

**What it rules out.** Agent-to-agent chat, prompt chaining between agents, and a supervisor model that routes work by talking. Each of those hides state in a conversation that nobody can inspect or replay. On the board, every task can be read on its own, any worker can be swapped for another (a person included), and a failure stays in the task where it happened: the task goes back to the queue and the rest of the run waits for it.

**Where the code enforces it.** A pipeline's children are created up front from the run's plan (`crates/magent-core/src/spawn.rs`), and a child with deps waits `blocked` until each is done. The claim hands the worker its deps' results as `dep_results` (`crates/magent-server/src/app.rs`), so the drafter reads the summaries and the translator reads the draft without knowing who wrote them. Workers hold only an HTTP client (`workers/release-notes-agent/src/client.ts`).

**Tests.** `a_claim_carries_its_deps_results` and `dep_done_unblocks_children` (`crates/magent-server/tests/pipelines.rs`); `demo_run_reaches_done_with_fakes` (`workers/release-notes-agent/test/demo.test.ts`) runs the four agent roles and a person's sign-off as separate workers that only share the board.

## 2. Policy in code, not in prompts

**Decision.** Who may create, claim and approve each task type, and how much autonomy it has, is in a YAML policy that the board checks before it writes any event. A model's prompt never carries a permission. A model cannot give itself more autonomy, approve its own work, or approve anyone's.

**What it rules out.** "You may only…" instructions in a system prompt as a control, an agent that decides its own rung, and any approve path open to a model. It is the same principle as `/agent apply` in [ReviewerAgent](https://github.com/AsoSunag/ReviewerAgent): the model proposes, a person applies.

**Where the code enforces it.** `crates/magent-policy/src/policy.rs` loads the policies at startup and stops the board on any unknown key, bad value or schema that does not compile, and on an `approve` rule that names `agent`, `pipeline` or `connector`. `crates/magent-policy/src/authorize.rs` checks every command: the token's scope first, then the type's rule for the actor. A refusal writes `command_rejected` and nothing else (`crates/magent-core/src/machine.rs`). The submitter of a result can never review it, through any of their worker records, except with the admin token.

**Tests.** `the_loader_keeps_approval_to_people`, `models_and_intakes_never_review` and `the_scope_comes_before_the_policy` (`crates/magent-policy/tests/authorize.rs`); `broken_policies_fail_with_file_and_reason` (`crates/magent-policy/tests/loader.rs`); `approval_gate_refuses_models_and_self_approval` (`crates/magent-server/tests/approval.rs`); `refused_command_writes_only_command_rejected` (`crates/magent-server/tests/handler.rs`).

## 3. Leases, not locks

**Decision.** A claim is a lease with an expiry, renewed by heartbeats. If the heartbeats stop, the lease expires and the task returns to the queue.

**What it rules out.** Locks that a crashed or hung worker holds forever, and a person having to notice a stuck task and free it by hand. A worker never has to be trusted to clean up after itself.

**Where the code enforces it.** The state machine (`crates/magent-core/src/machine.rs`) accepts a heartbeat, release or submit only from the live lease's holder, and lets only the system expire a lease, only after its expiry. The sweeper (`crates/magent-server/src/sweeper.rs`) writes `lease_expired` and requeues the task. The store refuses a second claim from the same read with a version guard (`crates/magent-store/src/store.rs`). Cancelling a claimed task ends its lease in the same transaction, and the holder's next call gets 410 `lease_cancelled`, so it stops.

**Tests.** `killed_worker_releases_task` (`crates/magent-cli/tests/e2e.rs`) kills a real worker process mid-task; `only_one_worker_holds_a_claim`, `expired_lease_returns_task_to_queue` and `cancelling_claimed_task_ends_lease` (`crates/magent-server/tests/leases.rs`); `concurrent_appends_on_one_version_let_exactly_one_through` (`crates/magent-store/tests/event_store.rs`); `ts_worker_stops_when_cancelled` (`workers/release-notes-agent/test/e2e.test.ts`).

## 4. One API for humans and agents

**Decision.** A person and an agent take work the same way: through a registered worker record, a token, a claim, a submit. A person has a `human` (or `copilot`) worker record and is held to the same two-sided claim check as an agent.

**What it rules out.** A separate "human task" queue, a UI-only path for people, and a rewrite when a task type moves from a person to an agent or back. Handing work over gradually is a policy change, not a code change.

**Where the code enforces it.** `crates/magent-core/src/worker.rs` defines the worker kinds; `authorize.rs` resolves a token to its actor (an agent as itself, a person as its owner with the worker attached) and applies the type's `claim.kinds` and `claim.workers` to both. The CLI (`board claim`, `board submit`, `board inbox`, `board approve`, `board reject`) is the human inbox, on the same routes an agent uses.

**Tests.** `human_with_worker_record_can_claim` and `a_human_without_the_capability_cannot_claim` (`crates/magent-server/tests/leases.rs`); `the_same_principal_survives_versions_and_worker_records` (`crates/magent-core/tests/registry.rs`); `human_rejects_with_feedback_then_approves_through_the_binary` (`crates/magent-cli/tests/e2e.rs`).

## 5. Autonomy is earned per task type

**Decision.** Each task type has its own rung, L0 to L4. A type moves up when its measured approval and rework rates justify it, and a person makes the change. Metrics are kept per worker version, so a new model or prompt starts with no record of its own.

**What it rules out.** One autonomy setting for a whole agent, promotion by feel, and an automatic promotion with no person accountable for it. It also rules out a version change quietly inheriting the old version's track record.

**Where the code enforces it.** The rung is the policy's `autonomy` key. The state machine (`crates/magent-core/src/machine.rs`) sends L0 to L2 results to `awaiting_approval`, applies L4 results on submit, and at L3 applies all but a deterministic sample (`ReviewRule::samples` in `crates/magent-policy/src/policy.rs`): the type's first result, then one in every `review.sample_every`. Every result event records the worker version, and `crates/magent-core/src/metrics.rs` counts per type and per version. The board does not promote anything itself: a person moves a type to another rung, and since week 6 that is an `autonomy_changed` event on the type's policy stream, with the reason and the counts at that moment (decision 16).

**Tests.** `submit_waits_for_approval_up_to_l2_and_is_done_from_l3` (`crates/magent-core/tests/state_machine.rs`); `l4_results_apply_on_submit` and `l3_samples_wait_for_review` (`crates/magent-server/tests/approval.rs`); `metrics_per_type_and_version` (`crates/magent-cli/tests/metrics.rs`); `claims_and_results_record_the_worker_version` (`crates/magent-core/tests/registry.rs`).

**Closed in week 6.** Until v1.1.0 a policy change was tracked in git, not in the event log, so the log could not say when a type moved rung. Decision 16 makes policies board state.

## 6. The event log is the source of truth

**Decision.** Every change, refusals included, is an event in an append-only log. The tasks and workers tables are projections, written in the same transaction as the events and rebuilt exactly by replaying them.

**What it rules out.** Updating rows in place with no history, an audit trail kept beside the data that can drift from it, and metrics computed from a table that has lost the steps (a rejection followed by an approval looks like one approval in a row).

**Where the code enforces it.** The `events` table has triggers that abort any update or delete (`crates/magent-store/migrations/`). `crates/magent-store/src/store.rs` appends events and updates the projection in one transaction, guarded by the task's version. `crates/magent-core/src/machine.rs` folds events into a task (`apply`), and `crates/magent-store/src/replay.rs` folds the whole log. `board metrics` and `board replay` open the database read-only and stream the log through one cursor.

**Tests.** `the_event_log_is_append_only` (`crates/magent-store/tests/schema.rs`); `replay_rebuilds_tasks_exactly`, `random_sessions_replay_exactly` and `a_damaged_log_fails_replay_instead_of_folding_wrong` (`crates/magent-store/tests/replay.rs`); `replay_check_catches_a_drifted_table` (`crates/magent-cli/tests/e2e.rs`); `read_only_commands_leave_the_file_unchanged` (`crates/magent-cli/tests/replay.rs`); `a_100k_event_log_streams` (`crates/magent-cli/tests/metrics.rs`); `event_json_is_frozen` (`crates/magent-core/tests/serde_types.rs`).

## 7. Least privilege per claim

**Decision.** Each token can do only what its holder needs, and each worker gets only the tools its task needs.

**What it rules out.** One shared API key for every worker, agents that can register workers or widen their own capabilities, and an agent with write tools when its task only reads.

**Where the code enforces it.**
- Tokens (`crates/magent-server/src/tokens.rs`): the board stores only a SHA-256 hash of each, bound to one worker or to the admin role. A worker token may send task commands as its worker; a connector token only create, update, cancel and comment; only the admin token may use the registry. Disabling a worker revokes its tokens and releases its leases in one transaction.
- Transcript uploads use a separate token scoped to one claim, which stops working when the claim ends and after 12 hours (`crates/magent-server/src/transcripts.rs`).
- The reference drafter runs the Claude Agent SDK with read-only tools: Read, Grep and Glob inside the repository, and Bash only for single read-only git commands whose arguments stay inside the repository (no `diff --no-index`, `blame --contents`, absolute or `..` paths), checked by `readOnly` in `workers/release-notes-agent/src/claude-drafter.ts`. The summariser and translator models get no tools at all.
- In Docker Compose, the demo container sees only the clone's `.git`, read-only, mounted outside the drafter's working directory, so neither `.env` nor `.git/config` is in its reach: Read, Grep and Glob stay in the working directory, and the Bash gate above refuses paths outside it (`compose.yaml`).

**Tests.** `agent_token_cannot_register_or_widen` (`crates/magent-server/tests/workers.rs`); `tokens_are_scoped_through_the_binary` (`crates/magent-cli/tests/e2e.rs`); `the_board_keeps_only_hashes` (`crates/magent-server/tests/tokens.rs`); `disabling_worker_revokes_token_and_releases_claims` (`crates/magent-server/tests/workers.rs`); `transcript_upload_needs_claim_scoped_token` (`crates/magent-server/tests/transcripts.rs`); "lets read-only git through and refuses every other tool" and the gate's "refuses git diff --no-index /clone/.git/config /dev/null" case (`workers/release-notes-agent/test/unit.test.ts`).

**Known gap.** The plan has the board hand each claim its tools and secrets for the length of the lease. In v1 the tool limits live in the worker, and the policy does not declare them yet.

## 8. Workers are runtime-agnostic

**Decision.** The worker protocol is plain HTTP and JSON with a bearer token: claim, heartbeat, submit. The repository ships one reference worker, in TypeScript on the Claude Agent SDK, but any runtime, script or person can be a worker.

**What it rules out.** A worker SDK the board depends on, a plugin interface compiled into the board, and workers reading or writing the database.

**Where the code enforces it.** The routes in `crates/magent-server/src/http.rs` are the whole interface, and their errors share one shape (`{"error": {"rule", "reason", "event"}}`). The reference worker reaches the board only through `fetch` (`workers/release-notes-agent/src/client.ts`), and the `board` CLI is itself just another client of the same routes.

**Tests.** `ts_worker_drafts_and_submits` (`workers/release-notes-agent/test/e2e.test.ts`) drives a real `board serve` from TypeScript; `cli_lease_lifecycle` (`crates/magent-cli/tests/e2e.rs`) does the same from the CLI; `error_body_shape` (`crates/magent-server/tests/http_api.rs`).

## 9. A Rust core and a TypeScript worker

**Decision.** The core (the board, leases, the policy engine, the event log, the HTTP API and the CLI) is Rust. The reference worker is TypeScript, because the Claude Agent SDK has no Rust version.

**What it rules out.** A core in a dynamic language where an invariant is a convention, and a worker in Rust that would have to reimplement the Agent SDK. The language split also proves decision 8: if a TypeScript program can do everything over HTTP, so can anything else.

**Where the code enforces it.** The invariants live in types and pure functions: `crates/magent-core` holds the commands, events and state machine and does no I/O, which a test enforces by scanning its sources and dependencies. The store, server and CLI are separate crates around it. The core ships as one static binary, `board`, and as a small container image (`Dockerfile`).

**Tests.** `core_sources_do_no_io` and `core_depends_on_no_io_crates` (`crates/magent-core/tests/no_io.rs`); `every_command_in_every_state` (`crates/magent-core/tests/state_machine.rs`); CI runs `cargo clippy -D warnings` and the whole workspace's tests on every push, and the demo on Windows PowerShell 5.1 and Ubuntu (`.github/workflows/ci.yml`).

## 10. Personal agent sessions are part of the task record

**Decision.** When a person works a task with a coding agent (Claude Code), they can attach the session's transcript to their result. The reviewer then sees how the result was made, and the transcripts become the evidence for moving a type up the ladder and test cases for the agent that may take it over.

**What it rules out.** Promotion decisions made without knowing what the person actually did, and, on the other side, silent recording of people's work.

**Where the code enforces it.** A Claude Code SessionEnd hook runs `board transcript hook` (`crates/magent-cli/src/transcript.rs`). It looks for a claim context in the directory tree and leaves any session without one alone. The CLI redacts the transcript before it leaves the machine (`crates/magent-cli/src/redact.rs`): secret-looking environment values, known token shapes, bearer headers, private keys, passwords in URLs and high-entropy strings. It refuses anything that is not UTF-8 text. The board holds the upload pending, and on `board submit` the person is asked about each session; only the ones they confirm are attached (`transcript_attached`, with size, hash and redaction count), and the rest are deleted. A claim that ends any other way deletes all of its uploads. Attached transcripts are deleted after the type's `transcripts.retain_days` (90 by default), and the deletion is logged as `transcript_expired`. Only admins, the task's creator, the submitter and the people the type's `transcripts.read` rule names may read them; agents and connectors never may.

**Tests.** `planted_secrets_are_redacted` and `a_transcript_that_is_not_text_is_refused` (`crates/magent-cli/tests/redact.rs`); `submit_confirms_attached_sessions` (`crates/magent-cli/tests/e2e.rs`); `submit_attaches_confirmed_transcripts_and_drops_the_rest`, `expired_transcripts_are_deleted_and_logged` and `transcript_read_follows_policy` (`crates/magent-server/tests/transcripts.rs`).

### In a workplace: GDPR and works councils

Recording what employees do in their work sessions is workplace monitoring, whatever the intent. This is not legal advice, but a team that deploys this feature inside a company in the EU, and in France in particular, should expect the following, and the design is built to make them possible rather than to work around them:

- **Tell people first.** Under the GDPR (Articles 12 to 14) people must be told clearly what is recorded, why, how long it is kept and who can read it. French labour law adds that no information about an employee may be collected by a means they were not told about beforehand (Code du travail, L1222-4).
- **Consult the works council.** In France the CSE must be informed and consulted before a means of monitoring employees' activity is put in place (Code du travail, L2312-38). Elsewhere in the EU, similar works-council rights often apply. A data protection impact assessment (GDPR Article 35) is likely to be needed for systematic monitoring of employees.
- **A stated purpose, and nothing beyond it.** The purpose here is reviewing results and deciding a task type's autonomy, not evaluating people. Using transcripts to rate individual employees would be a different purpose and would need its own basis and consultation.
- **Minimisation and retention.** Only sessions a person confirms are kept, redacted, for a set number of days per task type, and then deleted with a trace in the log.
- **Access.** Reading is limited by policy to the people who need it, and agents never read transcripts.

The controls the board gives (opt-in per session at submit, redaction on the person's machine, per-type retention, per-type read rules, logged deletion) are the levers those discussions need. Whether to turn the feature on, for which task types, and with what retention, is the organisation's decision, made with its staff representatives and its data protection officer.

## 11. One write path for tasks

**Decision.** Every task is created and changed through the same commands, the same policy check and the same event log, whether the command comes from a person at the CLI, a pipeline's plan or a GitHub issue.

**What it rules out.** An intake that writes to the database, a webhook that sets a task's type or autonomy, and any path where a GitHub label can do something a person at the CLI could not. Issue text is data, never configuration.

**Where the code enforces it.** The GitHub intake (`connectors/github-intake`) is a client of the task API with a connector token, which may create, update, cancel and comment, and never claim, submit or approve. The type comes only from a label that a policy's `intake` block lists, and the inputs only from keys the type's `input_schema` declares (`connectors/github-intake/src/mapping.ts`); the issue body travels as `inputs.description`, marked untrusted, and the planner ignores it. Webhooks are verified with `X-Hub-Signature-256` before the body is parsed. Each issue's create is keyed `github:<owner>/<repo>#<number>`, so a redelivery or a repeated poll creates nothing new. A cancel carries the version the intake read, so a claim that lands in between is kept.

**Tests.** "ignores type, autonomy and any key the input schema does not declare", "keeps type and autonomy whatever a delivered body's YAML says" and "keeps a claim that lands between the intake's read and its cancel, and comments" (`connectors/github-intake/test/intake.test.ts`); "refuses a missing, wrong or stale signature with 401 and creates nothing" (`connectors/github-intake/test/webhook.test.ts`); `an_out_of_scope_call_is_403_and_recorded` and `repeated_idempotency_key_returns_existing` (`crates/magent-server/tests/http_api.rs`); `stale_cancel_is_refused` (`crates/magent-server/tests/task_commands.rs`); `an_intake_label_belongs_to_one_type` (`crates/magent-policy/tests/loader.rs`).

## 12. Claude works the board as a person's copilot

**Decision.** Claude Code and Claude Desktop reach the board through an MCP server (`connectors/mcp`) that holds the token of one `copilot` worker record per person, reused across sessions. Claude acts for that person, and the board already refuses a copilot's approve and anyone's approval of a result they submitted, so the rule that only people approve holds in the board, not in the MCP server. The server is a client of the HTTP API like any other (decision 8), and adds no permission of its own. Week 5 builds it day by day:

1. **Claude works as a `copilot` worker.** The server refuses any other token.
2. **No approve or reject tool.** Leaving them out keeps Claude from trying; the board's 403 for a copilot token stays the guarantee.
3. **The server holds the lease.** A claim starts a heartbeat in the server process that stops on submit, release or exit. A crashed session lets the lease expire, and the sweeper puts the task back, as for agents.
4. **Untrusted text is marked.** `inputs.description` from a GitHub issue, other people's comments and other workers' results come back fenced and labelled untrusted, so a task body cannot steer Claude.
5. **Transcripts use the existing flow.** A claim writes `.magent/claim.json` in the session's directory, so `board transcript hook` and the confirm step on submit work unchanged (decision 10).
6. **The same code for both transports.** stdio by default; `--http` serves Streamable HTTP, where each client sends its own copilot token in the `Authorization` header and the server holds none.
7. **A plugin, not a setup guide.** The repository is a Claude Code plugin marketplace: the `magent` plugin (`plugins/magent`) points Claude Code at the HTTP server with the copilot token as a secret user option, and its `work-a-task` skill says how to work a task. The `chore` type (`policies/chore.yaml`) is a small job a person, or their copilot, may create and claim, at L0.

**What it rules out.** An approve tool, a server-side rule that could drift from the board's, Claude acting with an admin, agent or human token, and a session that keeps a claim after it is gone.

**Where the code enforces it.** `Identity.check` in `connectors/mcp/src/server.ts` reads `GET /inbox` on the first tool call and refuses every tool unless the token's worker is a `copilot`. Every tool goes through `BoardClient` (`connectors/mcp/src/board.ts`) with that token, and a board refusal comes back as a tool error carrying the board's `rule`, `reason` and the `command_rejected` event, with a hint on what to do. The approval gate for copilots is `authorize.rs` in `crates/magent-policy` (decision 4). The lease (point 3) is held by `Leases` in `connectors/mcp/src/leases.ts`: a claim's first heartbeat starts the task, then one every third of the lease until a submit or release succeeds or the board answers that the lease is gone; a submit the board refuses for its content keeps the claim. Its timers never keep the process alive, and a closed connection stops them, so the lease expires. Since week 6 a stdio session that calls no tool for `--idle-minutes` (60 by default) lets its claims go the same way (`Session.watchIdle`), and a later submit says why. Untrusted text (point 4) is fenced by `markTask` and `markEvent` in `connectors/mcp/src/untrusted.ts`: anything in a task or its events that someone other than the copilot's owner wrote (`inputs.description`, comments, submitted results, rejection feedback, cancel reasons), and every dep's result in a claim's `dep_results` (`markDepResult`), comes back inside `<untrusted source="..." id="X">` and `</untrusted id="X">`, with a random id per fence, and the server's instructions say to read it as data. The claim context (point 5) is written by `connectors/mcp/src/claim.ts` in the server's working directory, in the CLI's format; `submit_result` lists the claim's waiting uploads and asks the person, through an MCP elicitation form, which to attach, so Claude never decides it, and a client without elicitation attaches none. Over HTTP (point 6), `connectors/mcp/src/http.ts` serves the same tools: it refuses a request without a bearer token (401) or from a browser origin not named by `--allow-origin` (403), and the server refuses `BOARD_TOKEN` in its environment with `--http`, so reaching the port never lends anyone a copilot. The SDK builds a fresh server per HTTP request, so a `Session` per token (`connectors/mcp/src/server.ts`) carries the copilot check and the claims from one request to the next; a token that sends nothing for `--idle-minutes` (60 by default) has its heartbeats stopped, so its leases expire as when a stdio session ends. An HTTP server may run far from the session's directory, so it writes no claim context and transcripts are not uploaded over HTTP.

**Tests.** "offers the read and write tools, the read ones read-only, and no approve or reject", "inbox lists what the copilot may claim, and never a result to review" and "refuses every tool with a human worker's, an agent's or the admin token" (`connectors/mcp/test/tools.test.ts`); "keeps the claim alive past its 2-second lease with heartbeats", "keeps the claim when the board refuses a result, so Claude can fix it and submit again", "stops heartbeating when the task is cancelled, and says why on the next submit" and "lets the lease lapse when the session ends, and the sweeper puts the task back", "lets the claims go once the session calls no tool for the idle cap, and says why on submit" and "keeps a claim alive past the idle cap while the session keeps calling tools" (`connectors/mcp/test/write.test.ts`); "the copilot token gets 403 on approve and on reject, whoever submitted the result", "annotates every tool: reads are read-only, and only what changes or ends something is destructive", "fences an injected GitHub issue body in get_task and its events, and keeps the text as it was", "fences another person's task and comments in claim_task and get_task, and not the user's own", "fences another person's result in its result_submitted event and in a dependent's dep_results", "writes claim.json on a claim, and attaches the transcript the user ticks on submit" and "attaches nothing when the user declines, or when the client cannot ask them" (`connectors/mcp/test/safety.test.ts`); "lists the inbox and explains a task to an MCP client", "claims and submits a task end to end, and a person approves it with the board CLI", "serves the tools over Streamable HTTP until SIGTERM, then exits 0" and "exits 2 when BOARD_TOKEN is set: over HTTP each client sends its own" (`connectors/mcp/test/stdio.test.ts`); "refuses a request without a bearer token, and says how to send one", "refuses a browser origin it was not told to allow, and serves one it was", "refuses a token that is not a copilot's, as over stdio", "keeps a claim, and its heartbeat, between requests and connections, through to a person's approval", "keeps each token's claims to itself" and "has its heartbeats stopped, so the lease expires and the task goes back to the queue" (`connectors/mcp/test/http.test.ts`); "asks for the copilot token as a secret, and defaults to the Compose MCP service", "names in its skill only tools the server offers, and every step of working a task" and "works a chore through the server entry it declares, up to a person's approval" (`connectors/mcp/test/plugin.test.ts`).

## 13. The web UI is a person's window on the board, not a new authority

**Decision.** Week 6 adds a web UI (`web/`, served by `board serve` at `/ui`). It is one more client of the HTTP API, like the CLI, the GitHub intake and the MCP server, so the approval gate and the policy checks stay in the board:

1. **Same API, same gate.** The UI calls the routes the CLI calls. Approve and reject go through `POST /tasks/{id}/approve` and `/reject`, so self-approval and a copilot's approve stay refused by the board.
2. **Only people sign in.** The sign-in takes a token bound to a `human` worker and refuses agent, copilot, connector and admin tokens.
3. **The token never reaches page script.** Sign-in swaps the token for a server-side session in an `HttpOnly`, `SameSite=Strict` cookie that expires after 12 hours. Every write the session makes also carries a CSRF token.
4. **Untrusted text stays inert.** Issue bodies, comments and results render as text, never as HTML, under a strict Content Security Policy with no inline script.
5. **One ladder computation.** `GET /metrics/ladder` serves what `board metrics` prints, from the same function, so the UI and the CLI never disagree.
6. **No build step at run time.** The UI is static files built in CI and embedded in the `board` binary, so the board image stays one process.

A resubmitted result shows a line diff against the earlier submission, rebuilt from its `result_submitted` events, and the New task form posts to `POST /tasks` with an idempotency key, listing only the types `GET /policies` says the person may create.

**What it rules out.** A UI-only path that skips a rule, a token kept in `localStorage` where any injected script could read it, an agent or the admin driving the board through a browser session, and a second implementation of the ladder's rates that could drift from the CLI's.

**Where the code enforces it.** Points 2, 3 and 5 are in place from day 1. `App::sign_in` (`crates/magent-server/src/sessions.rs`) accepts only a live token of an active `human` worker, and keeps only the SHA-256 hash of the session's secret in the `sessions` table (migration `0006`), with the token it was opened with, so rotating that token or disabling the worker ends the session. The CSRF token is a hash of the session's secret under its own label, so it needs no storage. The `Caller` extractor in `crates/magent-server/src/http.rs` accepts a session cookie where there is no bearer token, and refuses a cookie-borne write without `X-CSRF-Token` (403 `csrf`) before any command runs; `POST /session` takes only `application/json`, which a cross-site form cannot send. `Store::ladder_metrics` (`crates/magent-store/src/replay.rs`) is the one fold behind both `board metrics` and `GET /metrics/ladder`. Since day 4, `crates/magent-server/build.rs` embeds the Vite build of `web/` in the binary and `crates/magent-server/src/ui.rs` serves it at `/ui`, every answer under `UI_CSP`: `default-src 'none'`, scripts, styles and calls to the board only, no `unsafe-inline` or `unsafe-eval`, no frames (point 6, and the policy of point 4). The page builds every element through `h()` in `web/src/dom.ts`, which sets strings as text nodes, refuses `on*` attributes and `javascript:` links, and offers no way to set HTML; the lint config refuses `innerHTML` and its relatives anywhere in `web/` (point 4). The page calls only the API's routes (`web/src/api.ts`): New task posts to `POST /tasks` with an idempotency key made when the form opens, and lists the types whose `can_create` is true (point 1). Approve and reject in the browser land on day 5.

**Tests.** `only_a_persons_own_token_signs_in`, `sign_in_needs_a_json_body`, `a_session_acts_as_its_person_and_writes_need_the_csrf_token`, `rotating_or_disabling_the_token_ends_its_sessions`, `a_session_ends_after_12_hours_or_on_sign_out` and `the_board_keeps_only_a_hash_of_each_session` (`crates/magent-server/tests/sessions.rs`); `the_ladder_route_serves_what_board_metrics_prints` (`crates/magent-cli/tests/metrics.rs`). Since day 4: `the_policy_allows_nothing_inline_and_nothing_from_elsewhere`, `every_ui_answer_carries_the_policy_and_needs_no_token` and `the_index_is_served_with_its_assets_and_no_inline_code` (`crates/magent-server/tests/ui.rs`); `sets strings as text, never as markup` and `refuses inline handlers and script links` (`web/test/dom.test.ts`); and the browser tests in `web/e2e/ui.spec.ts`, where an agent's and a copilot's token are refused at sign-in, the session cookie is out of page script's reach, and a person signs in, creates a chore whose inputs hold `<script>` and `<img onerror>`, finds it in the inbox and sees the markup as text, with no CSP violation and nothing run. Day 5 adds the self-approval test through the UI.

## 14. A run is one trace

**Decision.** A pipeline run can be followed as one OpenTelemetry trace across the board, the workers and the MCP server.

1. **Traces follow the task, not the process.** A run's root task starts a trace. Its id and the `traceparent` of each claim are stored on the task, and `claim` returns them, so a worker in another process continues the same trace.
2. **Events stay the source of truth.** Spans describe timing; the event log still decides state. Turning tracing off changes no behaviour, and the replay test runs with it off.
3. **GenAI conventions where they fit.** Worker and MCP spans use `invoke_agent` and `execute_tool` with `gen_ai.*` attributes. These conventions are still in Development, so their names live in one module per language.
4. **No content in spans.** Spans carry ids, types, states, rules and durations. Prompts, results, issue bodies and tokens stay out, and a test scans exported spans for them.
5. **Off by default.** Export starts only when `OTEL_EXPORTER_OTLP_ENDPOINT` is set. Compose's `--profile otel` adds Jaeger and sets it.

**What it rules out.** Telemetry as a second source of truth, a span that leaks a prompt or a token to a collector, and tracing that is on whether or not anyone asked for it.

**Where the code enforces it.** Nothing yet: the board's tracing lands on day 6, and the workers' and the MCP server's on day 7.

**Tests.** Planned: one trace in Jaeger for a run (day 6), one trace across intake, board, workers and a Claude claim, and the no-content span scan (day 7).

## 15. A plan made with Claude becomes a run on the board

**Decision.** A plan made with Claude (in a Claude doc, an artifact or an issue) can become a run of tasks on the board.

1. **A new pipeline type, `plan`.** It reuses the `spawn` mechanism from week 3. Its inputs hold the goal, a link to the source and the steps, each with a title, a type and `deps`. Its planner is code that returns those steps as the plan, so it runs at L4 like `release-notes.run`, and the board checks the plan against `spawn` and writes every child in one transaction, keyed `<run id>:<step>`.
2. **Children are work for people.** `spawn` allows only `chore` at first. Every chore is L0, so each result still waits for a person.
3. **The MCP server gets a `create_plan` tool.** Claude turns a plan into steps and shows them; an MCP elicitation asks the person to confirm the list before anything is created. One idempotency key per plan means a retry creates nothing twice.
4. **Where it works.** From Claude Code and Claude Desktop this week. From claude.ai it needs the remote connector with OAuth (week 7).

**What it rules out.** Claude creating tasks the person never saw, a plan that gives its steps more autonomy than `chore`, and a retried plan that creates its tasks twice.

**Where the code enforces it.** Nothing yet: the `plan` type, its planner and `create_plan` land on day 7, on the existing `spawn` checks (`crates/magent-core/src/spawn.rs`, decision 1).

**Tests.** Planned for day 7: this week's plan, sent from Claude Code, shows up as a run with a suggested type per step, and a declined confirm creates nothing.

## 16. Task types and rungs change through events, and only people change them

**Decision.** Task types' policies are board state, kept in the event log like tasks and workers, and only people change them.

1. **Policies become board state.** `policy_created` and `autonomy_changed` are events, each on the type's own policy stream, so `board replay` rebuilds the current policies. The YAML files seed a new board, and `board policy export` writes the current set back to YAML for git.
2. **A new type starts from the chore template.** People create it, a person or their copilot claims it, and its results wait for another person. A type above L2 needs an output schema, because its results apply without a person.
3. **A rung change is a person's decision, made in one step.** An admin person changes a rung or creates a type in the UI, the CLI or through Claude. No second person has to confirm it. The event records who made it, the channel, the reason and the type's counts at that moment, so the ladder's history shows the evidence for each step.
4. **Through MCP, the person confirms in the session.** The MCP tools `create_task_type` and `set_rung` act as the copilot's owner, work only when that owner is an admin person, and show the change in an MCP elicitation for the person to confirm before it is sent. No agent ever changes a rung: agent and connector tokens get 403 on the policy routes, and a declined or unanswered confirm sends nothing. Results keep their rule: another person approves a copilot's result.
5. **`classify-task` grades plan steps.** It is a task type at L2. Its result is a suggested type and a confidence, and a step below the threshold stays a `chore`. Its approval rate on the ladder is the evidence for trusting it more.

**What it rules out.** A rung changed by editing a file nobody reviews, a change with no record of who made it and why, an agent or a task body raising a rung, and an automatic promotion however good the numbers are.

**Where the code enforces it.** Point 1 is in place from day 1. `policy_created` holds the whole policy, in the shape of a policy file with every default filled in, and `autonomy_changed` holds `from`, `to`, the reason, the channel and the type's counts as `evidence` (`crates/magent-core/src/event.rs`). `apply_policy` (`crates/magent-core/src/policy.rs`) folds them, checking that a type is created once, that its policy names its stream's type, and that a change starts from the rung on record; leaving L3 drops the `review` sample, so the policy stays one a file could hold. `Store::append_policy` (`crates/magent-store/src/policies.rs`) writes events and the `policies` row in one transaction, guarded by the stream's version, and replay folds the policy streams with tasks and workers (`crates/magent-store/src/replay.rs`). At startup `App::open` (`crates/magent-server/src/app.rs`) checks the files, seeds each type the log does not know as `policy_created` by the system, then runs on the log's policies, checked with the same rules as the files (`PolicySet::from_docs` in `crates/magent-policy/src/policy.rs`); a file that differs changes nothing and is named at startup. `board policy export` (`crates/magent-cli/src/policy.rs`) reads the database read-only. Points 2 to 4 are in place from day 2. An admin person is the admin token, or a person `board serve --admin` (or `BOARD_ADMINS`) names, by the id their human and copilot workers act as; `authorize_policy` (`crates/magent-policy/src/authorize.rs`) refuses everyone else 403 `policy.admin_only`, an agent even when an admin owns it, and a connector token is refused by its scope first (`policy.scope`). `POST /policies` and `POST /policies/{type}/rung` (`crates/magent-server/src/http.rs`) run the new `create_task_type` and `set_rung` commands through `App::handle_policy` (`crates/magent-server/src/policies.rs`): a reason is required; a new type is built by `Policy::from_template` from the chore template (people create, claim and approve it, ten-minute claims) and `check_type_name`; `check_rung` refuses a rung above L2 without an output schema, on create and on a move, but not when a seed file loads, so no existing policy stops loading; the whole set is checked as at startup before the one append, and then swapped in, so the running board works with the new type or rung at once. The channel is `ui` for a signed-in session, which also needs its CSRF token, and otherwise what the client says (`cli` or `mcp`). A rung change records the type's counts from `Store::ladder_metrics` as its evidence, and `expected_revision` refuses a change based on a stale read (409). A refusal is a `command_rejected` on the type's policy stream, and `GET /policies/{type}` shows that history. `board policy create` and `board policy rung` are the CLI's way in. The MCP tools `create_task_type` and `set_rung` (`connectors/mcp/src/server.ts`) show the change, and for a rung the type's approval and rework rates, in an elicitation form, and send nothing unless the person ticks the box: a decline, a cancel, an unticked box, or a client that cannot show a form, all send nothing. `set_rung` carries the rung and revision the form showed into the confirm round in a signed `requestState`, and sends nothing if the type moved in between. Point 5 lands on day 6.

**Tests.** `a_policy_is_a_stream_and_a_row`, `a_second_creation_or_a_stale_change_writes_nothing`, `leaving_l3_drops_the_review_sample_and_keeps_the_rest` and `replay_rebuilds_the_policies_exactly` (`crates/magent-store/tests/policies.rs`); `the_files_seed_a_new_board_once`, `the_log_wins_over_a_changed_file_and_says_so` and `a_new_file_joins_a_running_board_on_its_next_start` (`crates/magent-server/tests/policies.rs`); `export_writes_what_the_log_holds_and_loads_back_the_same` (`crates/magent-cli/tests/policy_export.rs`); `policy_events_round_trip_and_are_frozen` (`crates/magent-core/tests/serde_types.rs`). Day 2: `only_admin_people_change_policies`, `an_agent_an_admin_owns_still_never_changes_a_rung`, `an_admin_persons_copilot_creates_a_type_the_running_board_uses_at_once`, `a_type_above_l2_needs_an_output_schema`, `a_rung_change_records_the_reason_the_channel_and_the_evidence` and `a_signed_in_admin_changes_a_rung_from_the_ui_with_the_csrf_token` (`crates/magent-server/tests/policy_routes.rs`); `a_person_created_type_and_the_policy_commands_are_frozen` (`crates/magent-core/tests/serde_types.rs`); and in `connectors/mcp/test/policy.test.ts`, that a declined, cancelled, unticked or unanswerable confirm sends nothing, that a confirmed change goes through with the evidence shown first, and that a copilot whose owner is not an admin gets 403 even when they confirm.

## 17. A worker on another machine joins with a one-time code, over TLS

**Decision.** A worker can run on another machine. The aim is basic, good-enough network security for a small team.

1. **Registration stays with the admin.** `board worker invite` registers the worker and returns a join code instead of a token. The code is single-use, expires after 15 minutes, and the board stores only its hash.
2. **The token goes straight to the worker's machine.** On that machine, `board worker join --url https://… --code …` trades the code for the token and writes it to a file only its owner can read. The token is never shown in a terminal, a chat or a log.
3. **TLS at the edge.** The board keeps listening on loopback. Compose `--profile remote` puts Caddy in front, with automatic HTTPS for a public name, or Caddy's own certificate authority on a LAN. The join command pins that certificate on first use. A private network such as Tailscale also works, with no profile needed.
4. **Clients refuse plain HTTP.** The CLI, the workers and the MCP server refuse an `http://` board URL that isn't loopback, unless `--insecure` is set.
5. **Rate limits and revocation.** The join route allows 5 tries a minute per address, and repeated failed tokens are slowed down the same way. `board worker disable` revokes a lost machine's token and releases its claims, as it does today.

**What it rules out.** A token copied through a chat or a terminal, a board exposed on plain HTTP beyond the machine, and unlimited guessing of join codes or tokens.

**Where the code enforces it.** Since day 3. Point 1: `POST /workers/{id}/invite` (`crates/magent-server/src/http.rs`) runs `App::invite` (`crates/magent-server/src/join.rs`), which only the admin token may call; with a body it registers the worker through the ordinary `register_worker` command and drops the token that issues, unseen. The code is `mgj_` and 32 random bytes; `Store::open_join_code` (`crates/magent-store/src/join_codes.rs`, migration `0007`) keeps its SHA-256 hash with a 15-minute expiry, one per worker, so a newer invite replaces an older code. Point 2: `POST /join` needs no token; `Store::take_join_code` deletes the code and reads its worker in one `DELETE … RETURNING`, so of two joins one wins, and an unknown, used, replaced or expired code gets the same 401 `join.invalid_code`. The token comes from the ordinary `rotate_token` command, recorded as the worker's own, so the join revokes any earlier token; a worker disabled since the invite is refused. `board worker join` (`crates/magent-cli/src/remote.rs`) writes the token through `SecretFile` (`crates/magent-cli/src/secret_file.rs`, the same writer as `--admin-token-file`: mode 0600 on Unix, renamed into place whole) and never prints it. Point 3: Compose `--profile remote` runs Caddy (`docker/Caddyfile`) in front of the board, which is never published; Caddy overwrites `X-Forwarded-For` and `X-Forwarded-Proto`. A copy of Caddy's public root goes to a volume the board reads (`board serve --tls-root`), and the board serves it at `GET /tls/root.pem` and shows its SHA-256 with each invite. `board worker join --fingerprint` fetches that root, refuses it if the fingerprint differs, then joins over a client that trusts that root only, and saves it beside the token; without a fingerprint it trusts the system's roots, and when those fail it shows the board's fingerprint and stops before sending the code. Point 4: `net::check_url` (`crates/magent-cli/src/net.rs`) for every CLI command, and `boardUrlProblem` (`src/board-url.ts`, the same in the release-notes worker, the GitHub intake and the MCP server) refuse `http://` to a host other than `localhost` or a loopback address unless `--insecure` or `BOARD_INSECURE`; Compose sets it for its own network. The clients verify TLS with rustls against the system's roots plus `--ca-cert` (`BOARD_CA_CERT`); the Node packages use `NODE_EXTRA_CA_CERTS`. Point 5: `crates/magent-server/src/limits.rs` keeps two sliding one-minute windows per address in memory: 5 tries of `POST /join`, whatever their outcome, and 5 unknown tokens (on any route through the `Caller` extractor, and on `POST /session`), after which every request from that address that sends a token gets 429 `rate_limited` with `Retry-After`. Loopback is not counted. The address is the TCP peer's, or the last one in `X-Forwarded-For` when the peer is a proxy named by `--trusted-proxy`. Revocation is in place since week 2 (decision 7): disabling a worker revokes its tokens and releases its leases, and since week 6 it also ends its web UI sessions and makes a waiting join code useless. `GET /workers/{id}/tasks` folds a worker's claims and their outcomes from the events of the tasks it claimed (`worker_history` in `crates/magent-core/src/history.rs`), for the Workers tab on day 5.

**Tests.** `an_invite_gives_a_code_and_the_join_trades_it_for_a_token_once`, `an_existing_worker_is_invited_without_a_body_and_its_old_token_ends_on_join`, `an_expired_or_replaced_code_is_refused_like_an_unknown_one`, `only_the_admin_invites_and_only_an_active_worker`, `a_worker_disabled_after_its_invite_cannot_join`, `the_board_keeps_only_a_hash_of_each_join_code`, `join_allows_five_tries_a_minute_per_address`, `failed_tokens_slow_an_address_down`, `failed_sign_ins_count_against_the_address`, `a_trusted_proxy_names_the_client_and_nobody_else_does`, `the_tls_root_is_served_and_fingerprinted_in_invites` and `worker_tasks_lists_its_claims_now_and_before_with_their_outcome` (`crates/magent-server/tests/remote_workers.rs`); `a_worker_on_another_machine_joins_over_https_then_claims_and_submits` (`crates/magent-cli/tests/remote.rs`: a real `board serve` behind a TLS proxy with its own certificate authority, a join refused without and with a wrong fingerprint, then pinned, then a claim and a submit over HTTPS); `plain_http_is_refused_beyond_loopback` (`crates/magent-cli/src/net.rs`) and `test/board-url.test.ts` in each TypeScript package; `disabling_worker_revokes_token_and_releases_claims` (`crates/magent-server/tests/workers.rs`) and `rotating_or_disabling_the_token_ends_its_sessions` (`crates/magent-server/tests/sessions.rs`).
