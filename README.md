# MAgent

A task board where AI agents, people working with an agent and people on their own are interchangeable workers.
Rules enforced in code decide who may take which task and whose result needs a person's approval.
Each task type earns its autonomy step by step, on measured approval and rework rates, and a person signs off each step.

![A release-notes run: agents summarise and draft, a person approves the draft and signs off, and the GitHub issue's status comment turns to done](docs/demo.gif)

## Why

Agents that do real work in an organisation need people: to hand them work, to check what they produce, and to stay accountable for it. Trust has to be earned per kind of task, with evidence, not granted to "the agent" all at once. And when something goes wrong, someone has to be able to see who did what, with which version of which model, and who approved it.

MAgent is the coordination layer for that: tasks, claims, policies, approvals and an audit trail. It is not an agent framework (no prompt chaining, no agents talking to each other) and not a workflow engine; it can sit under either. Bring your own worker: an agent on the Claude Agent SDK, any other runtime, a script or a person at the command line.

## Concepts

- **Task**: a unit of work with a type, inputs, deps on other tasks and a result, created and changed only through the board's API.
- **Worker**: anything that claims tasks, registered by an admin: an agent, a person, a person with an assistant, or a connector.
- **Lease**: a claim that expires unless the worker keeps sending heartbeats, so a crashed agent never blocks work.
- **Autonomy ladder**: each task type sits on a rung from L0 (a person does it) to L4 (applied without review).
- **Approval gate**: the code that applies results. Only people approve, and never their own work.

[docs/concepts.md](docs/concepts.md) has the full definitions, the task lifecycle and the ladder.

## Quickstart

With Docker and git, and no API key (the workers use fake models unless `.env` holds an `ANTHROPIC_API_KEY`), one release-notes run from a clean clone, with you approving each result. The commands are the same in Windows PowerShell 5.1 and in sh:

```sh
git clone https://github.com/AsoSunag/MAgent.git
cd MAgent
docker compose up -d --wait        # the board, with its database in a volume
docker compose run --rm demo       # one release-notes run; you approve each review
```

CI runs these steps from a clean checkout on every push and fails past 5 minutes. [docs/quickstart.md](docs/quickstart.md) covers real models, other ranges, the admin token and cleaning up.

The board also serves a web UI at <http://127.0.0.1:7700/ui>: the inbox, approvals with a diff of what changed, the runs, the autonomy ladder and the workers. Sign in with a person's worker token; [docs/web-ui.md](docs/web-ui.md) shows how to get one.

![The web UI: a person rejects a release-notes draft with feedback, approves the resubmission from its diff, follows the run to done and opens its trace in Jaeger](docs/web-ui.gif)

Without Docker, `board up` runs the board and its autoscaler in one process: [Run it on a laptop](docs/laptop.md) builds the `board` binary and the reference worker, then shows a pool of workers grow from zero to two as tasks arrive and stop again when the queue is empty. Under Compose, `--profile scale` does the same with one container per worker ([docs/scaling.md](docs/scaling.md)).

To have Claude Code work the board as your copilot, install the `magent` plugin from this repository and follow [Use MAgent from Claude](docs/claude-quickstart.md): from a clean clone to a chore Claude did and a person approves.

## Demo walkthrough

The demo is a release-notes pipeline over a range of this repository's history. One run climbs every rung of the ladder:

| Step | Task type | Rung | Who | What happens to the result |
|---|---|---|---|---|
| Plan the run | `release-notes.run` | L4 | the planner (code) | Applied on submit: the board creates the whole tree of children |
| Summarise each merged PR | `summarise-pr` | L4 | an agent (`claude-haiku-5-5`) | Applied on submit |
| Draft the notes in French | `release-notes.draft` | L2 | an agent (`claude-opus-5-5`, read-only tools) | Waits for a person to approve or reject |
| Translate them | `translate` | L3 | an agent (`claude-opus-5-5`) | Applied on submit, except a sample: the first result, then one in five, waits for a person |
| Sign off | `sign-off` | L0 | a person | Ship or hold; the GitHub issue closes on ship |

A run starts from a labelled GitHub issue (`task:release-notes`) or from the command line. The planner lists the PRs merged in the range and returns a plan; the approval gate checks it against the run's policy and creates every child in one transaction, each blocked until its deps are done:

```text
done               release-notes.run    Release notes for v0.0.1..v0.0.2
done               summarise-pr         Summarise #30: Leave Claude review findings to the reviewer agent
done               summarise-pr         Summarise #31: Reviewer agent: one run per review round, no cancelled runs
awaiting_approval  release-notes.draft  Draft the release notes for v0.0.1..v0.0.2 in French
blocked            translate            Translate the v0.0.1..v0.0.2 notes into English
blocked            sign-off             Sign off the v0.0.1..v0.0.2 release notes
```

The summaries are applied as they arrive (L4). The drafter's claim carries them as `dep_results`, and its draft stops in `awaiting_approval` (L2). The demo shows it and asks: approve, or reject with feedback, which sends the task back to the queue with the feedback on it for the next attempt. Once the draft is approved, the translation unblocks; it is the type's first result, so it is sampled for review (L3). Then the sign-off is queued for a person (L0), who claims it, submits `ship` or `hold`, and the admin token approves it. When the intake started the run, the issue's status comment follows each step and the issue closes on ship.

At the end the demo prints `board metrics`, counted from the event log per task type and per worker version. From live runs with real models, each started by a labelled issue through the GitHub App, on this repository's `v0.3..v0.4` range (seven merged PRs): four ran to the sign-off, and a fifth was cancelled by closing its issue after its plan was applied.

<!-- metrics:begin -->
```text
TYPE / VERSION                     SUBMITTED  APPLIED  APPROVED  REJECTED  REWORKED  APPROVAL  REWORK
release-notes.draft                        4        0         4         0         0      100%      0%
  0.2.0+claude-opus-5-5.c85f79d0           4        0         4         0         0      100%      0%
release-notes.run                          5        5         0         0         0         -      0%
  0.2.0                                    5        5         0         0         0         -      0%
sign-off                                   4        0         4         0         0      100%      0%
  0.1.0                                    4        0         4         0         0      100%      0%
summarise-pr                              29       29         0         0         0         -      0%
  0.2.0+claude-haiku-5-5.e0f78a61         29       29         0         0         0         -      0%
translate                                  4        3         1         0         0      100%      0%
  0.2.0+claude-opus-5-5.831ccf58           4        3         1         0         0      100%      0%
```
<!-- metrics:end -->

The translation shows L3 at work: the type's first result waited for a person, and the next three were applied on submit. The approval rate counts only results a person reviewed; the rework rate is the share of results submitted again after a rejection. A version is the worker's package version, its model and a hash of its prompt, so a new prompt starts with no record of its own. These numbers come from very few runs: they show what is measured, not that any type has earned a promotion.

## Architecture

```mermaid
flowchart LR
    subgraph Sources
        CLI["board CLI<br/>(people)"]
        UI["Web UI<br/>(people)"]
        GH["GitHub intake<br/>(connector)"]
    end
    subgraph Workers
        A["Agents<br/>(Claude Agent SDK)"]
        H["People<br/>(CLI or web inbox)"]
        C["Claude<br/>(MCP, as a copilot)"]
    end
    subgraph Board["board serve (Rust)"]
        API["HTTP API"] --> POL["Policy layer<br/>(events, seeded from YAML)"]
        POL --> SM["State machine<br/>and approval gate"]
        SM --> LOG[("Event log<br/>(append-only, SQLite)")]
        LOG --> PROJ[("Tasks and workers<br/>(projections)")]
        SW["Lease sweeper"] --> SM
    end
    CLI -->|create, approve, reject| API
    UI -->|create, approve, reject, rungs| API
    GH -->|create, update, cancel, comment| API
    A -->|claim, heartbeat, submit| API
    H -->|claim, submit, approve| API
    C -->|claim, submit, plan| API
    S["Scaler<br/>(board scale)"] -->|demand, slots| API
    S -->|start, stop| P["Providers<br/>(process, docker, yours)"]
    P -.->|runs| A
    Board -.->|spans, OTLP| J["Jaeger<br/>(optional)"]
    GH -.->|status comment, label| Issues["GitHub issues"]
```

Workers never write to the board directly: every command goes through the HTTP API and the policy layer, and the approval gate is the only thing that applies a result. Every change, refusals included, is an event in an append-only log; the tasks and workers tables are projections that `board replay` rebuilds exactly. The core is a Rust workspace (`crates/`): pure types and the state machine in `magent-core`, policies in `magent-policy`, the SQLite event store in `magent-store`, the HTTP server in `magent-server` and the `board` binary in `magent-cli`. The web UI (`web/`, TypeScript with no framework) is built into the `board` binary and served at `/ui`. The scaler (`board scale`, or `board up` beside the board) is a client of the API with its own narrow token: it reads demand and starts and stops agent workers for the pools people set, through providers ([docs/providers.md](docs/providers.md)), and never hands out a task. The reference worker (`workers/release-notes-agent`), the GitHub intake (`connectors/github-intake`) and the MCP server for Claude (`connectors/mcp`, with its Claude Code plugin in `plugins/magent`) are TypeScript, and reach the board only over HTTP.

## Design decisions

1. A shared task board, not agents talking to each other.
2. Policy in code, not in prompts: a model cannot give itself autonomy or approve its own work.
3. Leases, not locks: a crashed or stuck worker loses its claim on its own.
4. One API for humans and agents, so work moves between them without a rewrite.
5. Autonomy is earned per task type, on measured rates, and a person signs off each promotion.
6. The event log is the source of truth: audit, replay and metrics come from it.
7. Least privilege per claim: scoped tokens, and only the tools a task needs.
8. Workers are runtime-agnostic: plain HTTP and JSON.
9. A Rust core for the invariants, a TypeScript worker where the Agent SDK is.
10. Personal agent sessions are part of the task record, with consent, redaction and retention.
11. One write path for tasks: a GitHub label can do nothing a person at the CLI could not.
12. Claude works the board as a person's copilot, and never approves.
13. The web UI is a person's window on the board, not a new authority.
14. A run is one trace, across the board, the workers and the MCP server.
15. A plan made with Claude becomes a run on the board.
16. Task types and rungs change through events, and only people change them.
17. A worker on another machine joins with a one-time code, over TLS.
18. Workers carry labels, tasks require them, and only admins set labels.
19. An autoscaler starts workers from pools that people set, within limits where the lowest wins.
20. A person can claim a worker as copilot and chat with it, and only the person submits.

[docs/design-decisions.md](docs/design-decisions.md) gives each one with what it rules out, where the code enforces it and the tests that prove it, including the GDPR and works-council points for transcripts.

## Writing a worker

A worker is anything that speaks the board's HTTP API with its own token. An admin registers it and gets the token once, or a scaler starts it from a pool, with a token of its own ([docs/laptop.md](docs/laptop.md)):

```sh
board worker register --id my-agent --kind agent --owner alice --can summarise-pr
```

An agent loops: claim the next task of its type, heartbeat while it works, submit the result. In TypeScript, with nothing but `fetch`:

```ts
const board = process.env.BOARD_URL!; // such as http://127.0.0.1:7700
const headers = { Authorization: `Bearer ${process.env.BOARD_TOKEN}`, "Content-Type": "application/json" };
const post = (path: string, body: unknown = {}) =>
  fetch(`${board}${path}`, { method: "POST", headers, body: JSON.stringify(body) });

for (;;) {
  const claim = await post("/tasks/claim", { task_type: "summarise-pr", version: "0.1.0" });
  if (claim.status === 204) { await new Promise((r) => setTimeout(r, 5000)); continue; } // nothing queued
  const { task, lease } = await claim.json(); // plus dep_results when the task has deps
  await post(`/leases/${lease.id}/heartbeat`); // starts the task; repeat well within the lease
  const summary = `PR #${task.inputs.pr}: ${task.inputs.title ?? "no title"}`; // the real work goes here
  await post(`/leases/${lease.id}/submit`, { result: { summary } }); // checked against the type's output_schema
}
```

A 410 on a heartbeat means the task was cancelled: stop the work. If the worker dies, its lease expires and the task returns to the queue. [workers/release-notes-agent](workers/release-notes-agent) is the full reference worker on the Claude Agent SDK.

A person is a worker too, with a `human` record, and works from the CLI:

```sh
board worker register --id alice --kind human --owner alice --can sign-off   # with the admin token
export BOARD_TOKEN=<alice's token>
board inbox                                  # tasks alice may claim, results she may review
board claim <task> --hold                    # heartbeats until Ctrl-C
board submit <lease> --result '{"decision": "ship"}'
board approve <task>                         # or: board reject <task> --feedback "..."
```

## Defining a task type

One YAML file per type in `policies/`, named after it. The board checks every file at startup and refuses to start on an unknown key, a bad value or a schema that does not compile. The files seed a new board: each type the board's event log does not know yet is written to it as a `policy_created` event, and from then on the log is the policy. `board policy export` writes the board's policies back to the files for git. `policies/release-notes.draft.yaml`, trimmed:

```yaml
type: release-notes.draft
autonomy: L2                  # L0 to L2 wait for a person; L3 applies all but a sample; L4 applies on submit
create:
  kinds: [human, pipeline, connector]
claim:
  kinds: [agent]
  workers: [release-notes-agent]   # and the worker must list the type in its capabilities
approve:
  kinds: [human]              # only people approve: an agent, pipeline or connector here stops startup
lease_seconds: 300
transcripts:
  retain_days: 90
input_schema:                 # JSON Schema, checked on every create and update
  type: object
  required: [range]
  properties:
    range: { type: string, pattern: '^v[0-9.]+\.\.v[0-9.]+$' }
    language: { type: string, pattern: '^[a-z]{2}$' }
output_schema:                # checked on submit
  type: object
  required: [markdown]
```

Moving the type up the ladder is a person's decision, made when `board metrics` justifies it, and recorded as an `autonomy_changed` event with the reason and the type's rates at that moment. An admin person changes a rung in the web UI's Ladder, with `board policy rung`, or through Claude after confirming it in the session; an agent never can. New types start from the chore template, in the UI's *New type* or with `board policy create`. An `intake` block (`intake: { github: { label: "task:release-notes" } }`) lets labelled issues create the type, and a `spawn` block makes it a pipeline whose result is a plan of child tasks.

## Security model

- **Least privilege.** The board stores only SHA-256 hashes of tokens, each bound to one worker or to the admin role. A worker token acts only as its worker; a connector token may create, update, cancel and comment, never claim or approve; only the admin registers workers. Agents cannot register themselves or widen their capabilities. The reference drafter has read-only tools only, and in Docker Compose it sees the clone's git history read-only, with neither `.env` nor `.git/config` in reach.
- **Approval gate.** Results are applied by deterministic code, never by a model. Only people approve, never their own result (except with the admin token, so one person can run a board), and a refused command changes nothing.
- **Audit log.** Every claim, result, approval, rejection, token rotation and refused command is an event in a log the database refuses to update or delete, with the worker version that produced each result.
- **Untrusted input.** An issue's text reaches a worker as data in its inputs; it can never set a task's type, autonomy or policy. Webhooks are verified before they are parsed.
- **Web UI.** Only people sign in, with their own worker's token, which the board swaps for an HttpOnly, SameSite=Strict session cookie; every write needs a CSRF token, and other people's text renders as text under a strict Content Security Policy.
- **Remote workers.** A worker on another machine joins over HTTPS with a one-time code the admin hands out, so its token never crosses a chat or a terminal; clients refuse plain HTTP beyond loopback, and the board slows down guessed codes and tokens ([remote-workers.md](docs/remote-workers.md)).
- **Scaled workers and labels.** Only admins set a worker's labels, and a task's requirements can only narrow who claims it. The scaler's token reads demand and starts and stops its own pools' slots, nothing else; each instance trades a one-time code for its own token, so the scaler never holds one, and a stopped slot's token is revoked. Under Compose the scaler reaches Docker only through a socket proxy that allows four calls ([docs/scaling.md](docs/scaling.md)).
- **Transcripts.** Redacted on the person's machine before upload, attached only when the person confirms, kept for a set number of days and readable only by the people the policy names.

## Status and roadmap

MAgent v1 is a working, tested single-node system, not a hosted product. Be aware of what it does not do yet:

- **One board, on SQLite.** No Postgres, no replication, no distributed scheduling.
- **Sign-in by token.** People sign in to the web UI with their worker's token; no SSO, OAuth or fine-grained roles beyond admin, admin people, worker, connector and scaler yet.
- **One tracker.** GitHub Issues only; GitLab and then Jira follow the same adapter interface.
- **Little live data.** The metrics above come from five live runs with real models. They show the mechanism; no task type has the record to earn a promotion yet. `classify-task` scored 20 of 20 hand-labelled plan steps with a real model, a small set.
- **Tools per claim.** Tool limits live in the reference worker; policies do not declare them yet.
- **Limits per pool and type, not per person.** Pools, budgets in worker-hours and type concurrency are capped; per-owner quotas wait for accounts, and model spend is not counted yet.

Since v1: the MCP server and Claude Code plugin (v1.1.0); the web UI, task types and rungs as events, `classify-task` and `create_plan`, OpenTelemetry traces, and remote workers (v1.2.0); worker labels and task requirements, pools and an autoscaler with layered limits, the `process` and `docker` providers, and copilot mode (v1.3.0). Next: OAuth sign-in for people, an admin section and per-owner quotas, and the claude.ai connector on top of it, then the GitLab adapter.

## Related

[ReviewerAgent](https://github.com/AsoSunag/ReviewerAgent) applies the same principles to pull request reviews, and reviews this repository's pull requests: the model proposes a fix, and a person applies it with `/agent apply`.

## Development

[docs/development.md](docs/development.md) covers building and testing the Rust workspace and the TypeScript packages, running the board by hand, the full HTTP API and CLI, pipelines, metrics, the demo scripts on PowerShell 5.1 and sh, session transcripts, the reference worker and the GitHub intake.

## License

MIT. See [LICENSE](LICENSE).
