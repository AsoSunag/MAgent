// The worker's spans (week 6, design decision 14): its work on a claim is an
// `invoke_agent` span below the board's claim span, its submit carries that
// span's `traceparent`, and no span holds the task's content.

import { readFileSync } from "node:fs";

import { InMemorySpanExporter, SimpleSpanProcessor } from "@opentelemetry/sdk-trace";
import { describe, expect, it } from "vitest";

import { BoardClient } from "../src/client.js";
import { parseTraceparent, Tracing } from "../src/otel.js";
import type { Role } from "../src/roles.js";
import { workOne } from "../src/worker.js";

const TRACE = "4bf92f3577b34da6a3ce929d0e0e4736";
const CLAIM_SPAN = "00f067aa0ba902b7";
const SECRET = "MARKED-CONTENT-7f3a";
const AT = "2026-12-11T10:00:00Z";
const LATER = "2026-12-11T10:05:00Z";

const task = {
  id: "01TASK",
  task_type: "chore",
  title: `Title ${SECRET}`,
  inputs: { description: `Inputs ${SECRET}` },
  deps: [],
  parent: null,
  state: "claimed",
  priority: 0,
  source: { system: "cli" },
  idempotency_key: null,
  created_by: { kind: "human", id: "gautier" },
  holder: "w",
  version: 2,
};
const lease = { id: "01LEASE", task: "01TASK", worker: "w", expires_at: LATER, last_heartbeat: null };
const event = (type: string) => ({
  seq: 1,
  id: "01E",
  task_id: "01TASK",
  version: 2,
  at: AT,
  actor: { kind: "agent", worker: "w", version: "1" },
  schema: 1,
  kind: { type },
});

/** A board that answers one claim (with a trace when `traced`), heartbeats and a submit. */
function fakeBoard(traced: boolean) {
  const headers: Record<string, Headers> = {};
  const fetch = (url: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const path = new URL(url instanceof Request ? url.url : url).pathname;
    headers[path.split("/").pop() ?? path] = new Headers(init?.headers);
    const body = path.endsWith("/claim")
      ? {
          task,
          events: [event("task_claimed")],
          lease,
          ...(traced ? { trace: { trace_id: TRACE, traceparent: `00-${TRACE}-${CLAIM_SPAN}-01` } } : {}),
        }
      : path.endsWith("/heartbeat")
        ? { task, events: [], lease }
        : { task: { ...task, state: "awaiting_approval" }, events: [event("result_submitted")] };
    return Promise.resolve(new Response(JSON.stringify(body), { status: 200 }));
  };
  return { fetch, headers };
}

const role: Role = {
  taskType: "chore",
  version: "1.0.0",
  perform: () => Promise.resolve({ summary: `Result ${SECRET}` }),
};

describe("the worker's spans", () => {
  it("work a claim in an invoke_agent span below the claim, and send it on submit", async () => {
    const exporter = new InMemorySpanExporter();
    const tracing = Tracing.with(new SimpleSpanProcessor({ exporter }), "test-worker");
    const board = fakeBoard(true);
    const client = new BoardClient({ url: "http://board", token: "t", version: "1", fetch: board.fetch });

    const outcome = await workOne({ client, role, tracing, agent: "release-notes-agent/test", model: "m-1" });
    expect(outcome.kind).toBe("submitted");

    const spans = exporter.getFinishedSpans();
    expect(spans).toHaveLength(1);
    const [span] = spans;
    expect(span?.name).toBe("invoke_agent release-notes-agent/test");
    expect(span?.spanContext().traceId).toBe(TRACE);
    expect(span?.parentSpanContext?.spanId).toBe(CLAIM_SPAN);
    expect(span?.attributes).toMatchObject({
      "gen_ai.operation.name": "invoke_agent",
      "gen_ai.agent.name": "release-notes-agent/test",
      "gen_ai.request.model": "m-1",
      "magent.task.id": "01TASK",
      "magent.task.type": "chore",
      "magent.lease.id": "01LEASE",
      "magent.outcome": "submitted",
    });
    // The submit carries the worker's span; the claim and heartbeat carry none.
    const sent = parseTraceparent(board.headers.submit?.get("traceparent") ?? undefined);
    expect(sent).toMatchObject({ traceId: TRACE, spanId: span?.spanContext().spanId });
    expect(board.headers.claim?.has("traceparent")).toBe(false);
    expect(JSON.stringify(spans.map((s) => [s.name, s.attributes, s.status, s.events]))).not.toContain(SECRET);
    await tracing.shutdown();
  });

  it("send no traceparent and record nothing with tracing off", async () => {
    const board = fakeBoard(true);
    const client = new BoardClient({ url: "http://board", token: "t", version: "1", fetch: board.fetch });
    expect((await workOne({ client, role })).kind).toBe("submitted");
    expect(board.headers.submit?.has("traceparent")).toBe(false);
  });

  it("start a trace of their own when the board answers no trace, and mark a failure", async () => {
    const exporter = new InMemorySpanExporter();
    const tracing = Tracing.with(new SimpleSpanProcessor({ exporter }), "test-worker");
    const board = fakeBoard(false);
    const client = new BoardClient({ url: "http://board", token: "t", version: "1", fetch: board.fetch });
    const failing: Role = { ...role, perform: () => Promise.reject(new Error(`boom ${SECRET}`)) };
    expect((await workOne({ client, role: failing, tracing })).kind).toBe("failed");
    const [span] = exporter.getFinishedSpans();
    expect(span?.parentSpanContext).toBeUndefined();
    expect(span?.status.code).toBe(2);
    expect(span?.attributes["magent.outcome"]).toBe("failed");
    expect(JSON.stringify([span?.attributes, span?.status])).not.toContain(SECRET);
  });
});

describe("traceparent", () => {
  it("reads a valid one and refuses bad ones", () => {
    expect(parseTraceparent(`00-${TRACE}-${CLAIM_SPAN}-01`)).toEqual({
      traceId: TRACE,
      spanId: CLAIM_SPAN,
      traceFlags: 1,
    });
    for (const bad of [
      undefined,
      "",
      `01-${TRACE}-${CLAIM_SPAN}-01`,
      `00-${"0".repeat(32)}-${CLAIM_SPAN}-01`,
      `00-${TRACE}-${"0".repeat(16)}-01`,
      `00-${TRACE.toUpperCase()}-${CLAIM_SPAN}-01`,
      `00-${TRACE}-${CLAIM_SPAN}-01-x`,
    ]) {
      expect(parseTraceparent(bad), String(bad)).toBeUndefined();
    }
  });

  it("is off unless an OTLP endpoint is set", () => {
    expect(Tracing.fromEnv({}, "x").on).toBe(false);
    expect(Tracing.fromEnv({ OTEL_EXPORTER_OTLP_ENDPOINT: " " }, "x").on).toBe(false);
  });
});

describe("otel.ts", () => {
  it("is the same file in the worker, the MCP server and the GitHub intake", () => {
    const read = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8");
    const mine = read("../src/otel.ts");
    expect(read("../../../connectors/mcp/src/otel.ts")).toBe(mine);
    expect(read("../../../connectors/github-intake/src/otel.ts")).toBe(mine);
  });
});
