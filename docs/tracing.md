# Tracing

A run on the board can be followed as one OpenTelemetry trace (week 6, design decision 14). Since day 6 the board records its side: one span for each command on a task, all in the trace of the task's run. Day 7 adds the release-notes workers' and the MCP server's spans to the same trace.

Tracing is **off by default**. The board exports spans only when `OTEL_EXPORTER_OTLP_ENDPOINT` is set, over OTLP with HTTP and protobuf (port 4318 on a collector or on Jaeger). Unset, the board records nothing and answers exactly as before.

## With Docker Compose

```sh
docker compose --profile otel up -d     # the board, and Jaeger beside it
```

```powershell
docker compose --profile otel up -d
```

The profile starts Jaeger (in memory: traces go when it stops) and the board exports to it. Open the Jaeger UI at <http://127.0.0.1:16686> and pick the `magent-board` service. Jaeger's UI and its OTLP port (`127.0.0.1:4318`) are published on this machine's loopback only.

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
- **Claims.** A claim's span is kept with its lease, and the claim answers with `trace`: the run's `trace_id` and the claim's `traceparent`. That lease's heartbeat, release, submit and expiry are children of the claim's span, and a worker that sends the `traceparent` on in its own spans joins the same trace (day 7). A heartbeat that only extends the lease gets no span.
- **Callers' traces.** A create or a submit may send a W3C `traceparent` header. A create that starts a run then continues the caller's trace, as the GitHub intake will. A header from another trace than the run's is ignored.
- **Task detail.** `GET /tasks/{id}/trace` answers the task's run and its `trace_id`, or `null` while tracing is off. Search for that id in Jaeger.

Span names are the commands' names, as `board` logs them: `task.create`, `claim`, `heartbeat`, `submit`, `task.approve`, `task.reject`, `task.comment`, `release`, `lease.expire` and the rest. A refused command is a span with an error status and its rule.

## What a span never holds

Spans carry ids, types, states, rules, counts and durations, under `magent.*` attribute names: the task's id, type, state and version, the run's id, the actor's kind, the worker and lease ids, the outcome, the refusal's rule, and how many events and children the command wrote. Titles, inputs, results, comments, feedback, a refusal's reason (which can quote inputs) and tokens stay out. `spans_carry_no_content` (`crates/magent-server/tests/tracing.rs`) runs a whole run with marked text in each of those places and scans every exported span for it.

## The event log still decides

Spans describe timing; the event log is still the source of truth. The trace contexts of runs and claims are kept in their own table, which no command reads to decide anything and `board replay` ignores, and a failure to record a span is logged and changes nothing. Every test but the tracing ones runs with tracing off, replay's included.
