# Tracing

A run on the board can be followed as one OpenTelemetry trace (week 6, design decision 14). Since day 6 the board records its side: one span for each command on a task, all in the trace of the task's run. Since day 7 the release-notes workers, the MCP server and the GitHub intake add their spans to the same trace.

Tracing is **off by default**, in every process. Each exports spans only when `OTEL_EXPORTER_OTLP_ENDPOINT` is set, over OTLP with HTTP and protobuf (port 4318 on a collector or on Jaeger). Unset, it records nothing and sends exactly what it sent before.

## With Docker Compose

```sh
docker compose --profile otel up -d     # the board, and Jaeger beside it
```

```powershell
docker compose --profile otel up -d
```

The profile starts Jaeger (in memory: traces go when it stops) and the board exports to it, and so do the demo's workers (`docker compose run demo`). Open the Jaeger UI at <http://127.0.0.1:16686> and pick the `magent-board` service. Jaeger's UI and its OTLP port (`127.0.0.1:4318`) are published on this machine's loopback only.

Start the board with the profile from the beginning. If the board is already running without it, `docker compose --profile otel up -d --force-recreate board` restarts it with tracing on. Without the profile, `docker compose up -d` runs the board with tracing off, as before.

## Without Compose

Run any OTLP collector, or Jaeger itself, and point the board at it:

```sh
OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318 board serve
```

```powershell
$env:OTEL_EXPORTER_OTLP_ENDPOINT = "http://127.0.0.1:4318"; board serve
```

The board says `exporting traces over OTLP` at start. It appends `/v1/traces` to the endpoint. The other standard variables work too: `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_EXPORTER_OTLP_TIMEOUT`, and `OTEL_SERVICE_NAME` (the default is `magent-board`). Spans leave in batches from a thread of their own, so a slow or missing collector never holds up a request.

## What a trace shows

- **One trace per run.** A run's root task (a task with no parent) starts the trace, usually with its `task.create` span. Every later command on the run's tasks, its children included, is a span below that one. Another root task is another trace.
- **Claims.** A claim's span is kept with its lease, and the claim answers with `trace`: the run's `trace_id` and the claim's `traceparent`. That lease's heartbeat, release, submit and expiry are children of the claim's span, and a worker that sends the `traceparent` on in its own spans joins the same trace. A heartbeat that only extends the lease gets no span.
- **Callers' traces.** A create or a submit may send a W3C `traceparent` header. A create that starts a run then continues the caller's trace, as the GitHub intake and the MCP server do. A submit in the run's trace is a child of the caller's span. A header from another trace than the run's is ignored.
- **Task detail.** `GET /tasks/{id}/trace` answers the task's run and its `trace_id`, or `null` while tracing is off. The web UI's task page links to it as *Trace ↗* when the board knows where traces are viewed: `board serve --trace-ui http://127.0.0.1:16686` (or `BOARD_TRACE_UI`), which Compose sets. The link opens `<trace UI>/trace/<trace id>`, Jaeger's page for one trace. Without it, search for the id in Jaeger.

A trace of a release-notes run, with the workers running, looks like this:

```text
task.create                                  magent-board
└─ claim                                     magent-board (release-notes.run)
   ├─ heartbeat                              magent-board
   └─ invoke_agent release-notes-agent/planner   magent-release-notes-agent
      └─ submit                              magent-board (4 children)
└─ claim                                     magent-board (summarise-pr)
   └─ invoke_agent release-notes-agent/summariser
      └─ submit
…
└─ task.approve                              magent-board (sign-off, by a person)
```

The board's span names are the commands' names, as `board` logs them: `task.create`, `claim`, `heartbeat`, `submit`, `task.approve`, `task.reject`, `task.comment`, `release`, `lease.expire` and the rest. A refused command is a span with an error status and its rule.

## The workers, the MCP server and the intake

Each process exports under its own service name (`OTEL_SERVICE_NAME` changes it). Their span and attribute names live in one module, `src/otel.ts`, the same file in all three packages, because the GenAI conventions they follow are still in Development.

- **The release-notes workers** (`magent-release-notes-agent`). Each claim's work is an `invoke_agent release-notes-agent/<role>` span, the child of the board's `claim` span, from the claim until the submit returns. It carries `gen_ai.operation.name` (`invoke_agent`), `gen_ai.agent.name`, the model the role asks (`gen_ai.request.model`, none for the planners), the task's id and type, the lease and the worker's version, and how the work ended: `submitted`, `lost`, `failed` or `stopped`. The submit sends this span's `traceparent`, so the board's `submit` span is its child.
- **The MCP server** (`magent-mcp`). The tools that act on a run are `execute_tool <tool>` spans with `gen_ai.tool.name`. `create_task` for a task with no parent, and `create_plan`, start the run's trace: the board's `task.create` continues it. `claim_task`, `submit_result` and `release_task` are children of the claim's span, and `submit_result` sends its own on. The read tools, and a create of a child task, get no span.
- **The GitHub intake** (`magent-github-intake`). A create of a run from an issue is an `intake.issue` span, the trace's root, with the issue's number. So a run from an issue is one trace from the intake to the last approval.

Set `OTEL_EXPORTER_OTLP_ENDPOINT` for each process you want in the trace: `release-notes-agent`, `magent-mcp` (in Claude Code's MCP config, or the `mcp` service's environment in Compose) and `github-intake`.

## What a span never holds

Spans carry ids, types, states, rules, counts and durations, under `magent.*` attribute names: the task's id, type, state and version, the run's id, the actor's kind, the worker and lease ids, the outcome, the refusal's rule, and how many events and children the command wrote. Titles, inputs, results, comments, feedback, a refusal's reason (which can quote inputs) and tokens stay out. `spans_carry_no_content` (`crates/magent-server/tests/tracing.rs`) runs a whole run with marked text in each of those places and scans every exported span for it. The workers', the MCP server's and the intake's spans follow the same rule: no prompt, title, issue text, input or result, and a refusal's rule but never its reason; their tests (`test/otel.test.ts` in the worker and the MCP server, `an_intake_create_roots_its_runs_trace` in the intake) put marked text in the task and scan their spans for it.

## The event log still decides

Spans describe timing; the event log is still the source of truth. The trace contexts of runs and claims are kept in their own table, which no command reads to decide anything and `board replay` ignores, and a failure to record a span is logged and changes nothing. Every test but the tracing ones runs with tracing off, replay's included.
