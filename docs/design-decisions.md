# Design decisions

The twelve decisions that shape MAgent. For each: what was decided, what it rules out, where the code enforces it, and the tests that prove it. Paths are from the repository root; Rust tests run with `cargo test --workspace`, TypeScript tests with `npx vitest run` in each package. [concepts.md](concepts.md) defines the terms.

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

**Where the code enforces it.** The rung is the policy's `autonomy` key. The state machine (`crates/magent-core/src/machine.rs`) sends L0 to L2 results to `awaiting_approval`, applies L4 results on submit, and at L3 applies all but a deterministic sample (`ReviewRule::samples` in `crates/magent-policy/src/policy.rs`): the type's first result, then one in every `review.sample_every`. Every result event records the worker version, and `crates/magent-core/src/metrics.rs` counts per type and per version. The board does not promote anything itself: a person edits the policy and restarts the board.

**Tests.** `submit_waits_for_approval_up_to_l2_and_is_done_from_l3` (`crates/magent-core/tests/state_machine.rs`); `l4_results_apply_on_submit` and `l3_samples_wait_for_review` (`crates/magent-server/tests/approval.rs`); `metrics_per_type_and_version` (`crates/magent-cli/tests/metrics.rs`); `claims_and_results_record_the_worker_version` (`crates/magent-core/tests/registry.rs`).

**Known gap.** A policy change is tracked in git, not in the event log, so the log does not yet say when a type moved rung.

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

**Where the code enforces it.** `Identity.check` in `connectors/mcp/src/server.ts` reads `GET /inbox` on the first tool call and refuses every tool unless the token's worker is a `copilot`. Every tool goes through `BoardClient` (`connectors/mcp/src/board.ts`) with that token, and a board refusal comes back as a tool error carrying the board's `rule`, `reason` and the `command_rejected` event, with a hint on what to do. The approval gate for copilots is `authorize.rs` in `crates/magent-policy` (decision 4). The lease (point 3) is held by `Leases` in `connectors/mcp/src/leases.ts`: a claim's first heartbeat starts the task, then one every third of the lease until a submit or release succeeds or the board answers that the lease is gone; a submit the board refuses for its content keeps the claim. Its timers never keep the process alive, and a closed connection stops them, so the lease expires. Untrusted text (point 4) is fenced by `markTask` and `markEvent` in `connectors/mcp/src/untrusted.ts`: anything in a task or its events that someone other than the copilot's owner wrote (`inputs.description`, comments, submitted results, rejection feedback, cancel reasons), and every dep's result in a claim's `dep_results` (`markDepResult`), comes back inside `<untrusted source="..." id="X">` and `</untrusted id="X">`, with a random id per fence, and the server's instructions say to read it as data. The claim context (point 5) is written by `connectors/mcp/src/claim.ts` in the server's working directory, in the CLI's format; `submit_result` lists the claim's waiting uploads and asks the person, through an MCP elicitation form, which to attach, so Claude never decides it, and a client without elicitation attaches none. Over HTTP (point 6), `connectors/mcp/src/http.ts` serves the same tools: it refuses a request without a bearer token (401) or from a browser origin not named by `--allow-origin` (403), and the server refuses `BOARD_TOKEN` in its environment with `--http`, so reaching the port never lends anyone a copilot. The SDK builds a fresh server per HTTP request, so a `Session` per token (`connectors/mcp/src/server.ts`) carries the copilot check and the claims from one request to the next; a token that sends nothing for `--idle-minutes` (60 by default) has its heartbeats stopped, so its leases expire as when a stdio session ends. An HTTP server may run far from the session's directory, so it writes no claim context and transcripts are not uploaded over HTTP.

**Tests.** "offers the read and write tools, the read ones read-only, and no approve or reject", "inbox lists what the copilot may claim, and never a result to review" and "refuses every tool with a human worker's, an agent's or the admin token" (`connectors/mcp/test/tools.test.ts`); "keeps the claim alive past its 2-second lease with heartbeats", "keeps the claim when the board refuses a result, so Claude can fix it and submit again", "stops heartbeating when the task is cancelled, and says why on the next submit" and "lets the lease lapse when the session ends, and the sweeper puts the task back" (`connectors/mcp/test/write.test.ts`); "the copilot token gets 403 on approve and on reject, whoever submitted the result", "annotates every tool: reads are read-only, and only what changes or ends something is destructive", "fences an injected GitHub issue body in get_task and its events, and keeps the text as it was", "fences another person's task and comments in claim_task and get_task, and not the user's own", "fences another person's result in its result_submitted event and in a dependent's dep_results", "writes claim.json on a claim, and attaches the transcript the user ticks on submit" and "attaches nothing when the user declines, or when the client cannot ask them" (`connectors/mcp/test/safety.test.ts`); "lists the inbox and explains a task to an MCP client", "claims and submits a task end to end, and a person approves it with the board CLI", "serves the tools over Streamable HTTP until SIGTERM, then exits 0" and "exits 2 when BOARD_TOKEN is set: over HTTP each client sends its own" (`connectors/mcp/test/stdio.test.ts`); "refuses a request without a bearer token, and says how to send one", "refuses a browser origin it was not told to allow, and serves one it was", "refuses a token that is not a copilot's, as over stdio", "keeps a claim, and its heartbeat, between requests and connections, through to a person's approval", "keeps each token's claims to itself" and "has its heartbeats stopped, so the lease expires and the task goes back to the queue" (`connectors/mcp/test/http.test.ts`); "asks for the copilot token as a secret, and defaults to the Compose MCP service", "names in its skill only tools the server offers, and every step of working a task" and "works a chore through the server entry it declares, up to a person's approval" (`connectors/mcp/test/plugin.test.ts`).
