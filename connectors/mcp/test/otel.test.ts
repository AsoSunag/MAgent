// Week 6, day 7 (design decision 14): the server's tool spans join the
// run's trace. A create that starts a run is the trace's root and sends its
// traceparent; claim_task, submit_result and release_task are children of
// the claim's span the board answered with, and a submit sends its own
// span on. No span holds a title, inputs or a result. The board here traces
// nothing itself, so the claim's trace is added to its answers in flight.

import { InMemorySpanExporter, SimpleSpanProcessor } from "@opentelemetry/sdk-trace";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { parseTraceparent, Tracing } from "../src/otel.js";
import { Board } from "./board.js";
import { call, connect } from "./mcp.js";

const TRACE = "4bf92f3577b34da6a3ce929d0e0e4736";
const CLAIM_SPAN = "00f067aa0ba902b7";
const SECRET = "MARKED-CONTENT-91c2";

let board: Board;

beforeAll(async () => {
  board = await Board.start();
});

afterAll(async () => {
  await board.stop();
});

/** The real board, with a trace on each claim's answer, and the traceparent each request sent. */
function tracedBoard(): { fetch: typeof fetch; sent: { path: string; traceparent: string | null }[] } {
  const sent: { path: string; traceparent: string | null }[] = [];
  const wrapped: typeof fetch = async (input, init) => {
    const url = new URL(input instanceof Request ? input.url : input);
    sent.push({ path: `${init?.method ?? "GET"} ${url.pathname}`, traceparent: new Headers(init?.headers).get("traceparent") });
    const response = await fetch(input, init);
    if (!/\/claim$/.test(url.pathname) || !response.ok) return response;
    const body = (await response.json()) as Record<string, unknown>;
    body.trace = { trace_id: TRACE, traceparent: `00-${TRACE}-${CLAIM_SPAN}-01` };
    return new Response(JSON.stringify(body), { status: 200, headers: response.headers });
  };
  return { fetch: wrapped, sent };
}

describe("the server's spans", () => {
  it("root a new run's trace on create, and follow the claim's span on claim and submit", async () => {
    const exporter = new InMemorySpanExporter();
    const tracing = Tracing.with(new SimpleSpanProcessor({ exporter }), "test-mcp");
    const traced = tracedBoard();
    const client = await connect(board.url, board.copilotToken, traced.fetch, { tracing });

    const created = await call(client, "create_task", {
      task_type: "chore",
      title: `Tidy ${SECRET}`,
      inputs: { description: `Inputs ${SECRET}` },
    });
    const id = (created.json.task as { id: string }).id;
    const claimed = await call(client, "claim_task", { id });
    expect(claimed.json.claimed).toBe(true);
    const submitted = await call(client, "submit_result", { id, result: { summary: `Done ${SECRET}` } });
    expect(submitted.isError).toBe(false);

    const spans = exporter.getFinishedSpans();
    const byName = (name: string) => spans.find((s) => s.name === name);
    const create = byName("execute_tool create_task");
    const claim = byName("execute_tool claim_task");
    const submit = byName("execute_tool submit_result");
    expect(create?.parentSpanContext).toBeUndefined();
    expect(create?.attributes).toMatchObject({
      "gen_ai.operation.name": "execute_tool",
      "gen_ai.tool.name": "create_task",
      "magent.task.id": id,
      "magent.task.type": "chore",
      "magent.outcome": "accepted",
    });
    for (const span of [claim, submit]) {
      expect(span?.spanContext().traceId).toBe(TRACE);
      expect(span?.parentSpanContext?.spanId).toBe(CLAIM_SPAN);
    }
    expect(claim?.attributes["magent.outcome"]).toBe("claimed");

    // What the board was sent: the create's span on the create, the submit's on the submit.
    const header = (path: RegExp) => parseTraceparent(traced.sent.find((s) => path.test(s.path))?.traceparent ?? undefined);
    expect(header(/^POST \/tasks$/)?.spanId).toBe(create?.spanContext().spanId);
    expect(header(/\/submit$/)).toMatchObject({ traceId: TRACE, spanId: submit?.spanContext().spanId });
    expect(traced.sent.filter((s) => /heartbeat|claim$/.test(s.path)).every((s) => s.traceparent === null)).toBe(true);

    expect(JSON.stringify(spans.map((s) => [s.name, s.attributes, s.status, s.events]))).not.toContain(SECRET);
    await client.close();
    await tracing.shutdown();
  });

  it("record nothing and send no traceparent with tracing off", async () => {
    const traced = tracedBoard();
    const client = await connect(board.url, board.copilotToken, traced.fetch);
    await call(client, "create_task", { task_type: "chore", title: "Untraced" });
    expect(traced.sent.every((s) => s.traceparent === null)).toBe(true);
    await client.close();
  });
});
