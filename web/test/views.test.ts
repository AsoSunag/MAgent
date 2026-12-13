// The day 5 views' pure parts: the run tree, the ladder's helpers, the
// workers' labels and the routes.

import { describe, expect, it } from "vitest";

import type { BoardEvent, Task } from "../src/api";
import { percent, resultText } from "../src/format";
import { href, parseRoute } from "../src/router";
import { copilotWaitNote, latestProposal } from "../src/views/copilot";
import { changes, schemaFromFields, validTypeName } from "../src/views/ladder";
import { progress, runTrees } from "../src/views/runs";
import { isPerson, submissions, traceHref, unmatchedNote } from "../src/views/task";
import { holders, joinCommand, labelPairs, lastSeen, location, poolSize, workerState } from "../src/views/workers";

function task(id: string, parent: string | null, state: Task["state"] = "queued"): Task {
  return {
    id,
    task_type: parent ? "summarise-pr" : "release-notes.run",
    title: id,
    inputs: {},
    deps: [],
    parent,
    state,
    priority: 0,
    source: { system: "cli" },
    idempotency_key: null,
    created_by: { kind: "human", id: "gautier" },
    holder: null,
    version: 1,
  };
}

function event(type: string, extra: Record<string, unknown> = {}, at = "2026-12-11T10:00:00Z"): BoardEvent {
  return { seq: 1, id: `e-${type}-${at}`, task_id: null, version: 1, at, actor: { kind: "human", id: "gautier" }, kind: { type, ...extra } };
}

describe("runTrees", () => {
  it("builds each run with its children in plan order, newest run first", () => {
    const tasks = [task("01A", null), task("01C", "01A", "done"), task("01B", "01A"), task("01D", null), task("01E", "01D"), task("01F", null)];
    const trees = runTrees(tasks);
    expect(trees.map((t) => t.task.id)).toEqual(["01D", "01A"]);
    expect(trees[1]?.children.map((c) => c.task.id)).toEqual(["01B", "01C"]);
    expect(trees[1] && progress(trees[1])).toEqual({ done: 1, total: 2 });
  });

  it("does not loop on a parent cycle", () => {
    const a = task("01A", "01B");
    const b = task("01B", "01A");
    expect(runTrees([a, b])).toEqual([]);
  });
});

describe("ladder helpers", () => {
  it("lists rung changes and people's new types, not the seeds", () => {
    const seed = { ...event("policy_created", { policy: { autonomy: "L0" } }), actor: { kind: "system" as const } };
    const list = changes(
      [seed, event("autonomy_changed", { from: "L0", to: "L1", reason: "steady", channel: "ui" }), event("policy_created", { policy: { autonomy: "L2" }, reason: "new", channel: "mcp" })],
      "chore",
    );
    expect(list.map((c) => c.what)).toEqual(["chore moved from L0 to L1 · ui", "chore created at L2 · mcp"]);
    expect(list[0]?.why).toBe("steady");
  });

  it("checks type names as the board does", () => {
    expect(validTypeName("translate.de")).toBe(true);
    expect(validTypeName("Translate")).toBe(false);
    expect(validTypeName("a..b")).toBe(false);
    expect(validTypeName("-x")).toBe(false);
  });

  it("makes an input schema from field names", () => {
    expect(schemaFromFields("  \n")).toBeUndefined();
    expect(schemaFromFields("url\nnote")).toEqual({ type: "object", properties: { url: { type: "string" }, note: { type: "string" } } });
    expect(() => schemaFromFields("bad name")).toThrow(/not a field name/);
  });

  it("shows rates as percentages, a dash for none", () => {
    expect(percent(0.857)).toBe("86%");
    expect(percent(null)).toBe("–");
  });
});

describe("task review helpers", () => {
  it("finds every submission and the signed-in person", () => {
    const events = [event("task_created"), event("result_submitted", { result: { markdown: "a" } }), event("result_rejected"), event("result_submitted", { result: { markdown: "b" } })];
    expect(submissions(events).map((s) => s.result)).toEqual([{ markdown: "a" }, { markdown: "b" }]);
    expect(isPerson({ kind: "human", id: "gautier", worker: "gautier-copilot" }, "gautier")).toBe(true);
    expect(isPerson({ kind: "agent", worker: "gautier", version: "1" }, "gautier")).toBe(false);
  });

  it("shows a result's text fields with their newlines", () => {
    expect(resultText({ markdown: "# Notes\n- one" })).toBe("# Notes\n- one");
    expect(resultText({ decision: "ship", note: "ok" })).toBe("decision:\nship\n\nnote:\nok");
    expect(resultText({ n: 1 })).toBe('{\n  "n": 1\n}');
  });
});

describe("task requirements", () => {
  it("says why an unmatched task waits, and nothing otherwise", () => {
    expect(unmatchedNote({ requires: ["gpu=true"], unmatched: true })).toContain("No active worker");
    expect(unmatchedNote({ requires: ["gpu=true"] })).toBeNull();
    expect(unmatchedNote({ requires: [], unmatched: true })).toBeNull();
    expect(unmatchedNote({})).toBeNull();
  });
});

describe("workers helpers", () => {
  it("says where a worker runs", () => {
    expect(location(undefined)).toBe("not seen since the board started");
    expect(location({ at: "2026-12-11T10:00:00Z", local: true, tls: false })).toBe("this machine");
    expect(location({ at: "2026-12-11T10:00:00Z", address: "192.168.1.20", local: false, tls: true })).toBe("192.168.1.20 · over TLS");
    expect(lastSeen({ at: "2026-12-11T10:00:00Z", local: true, tls: false }, new Date("2026-12-11T10:05:00Z"))).toBe("seen 5 min ago");
  });

  it("says what a worker is doing", () => {
    expect(workerState({ status: "disabled" }, 2)).toBe("disabled");
    expect(workerState({ status: "active" }, 1)).toBe("working");
    expect(workerState({ status: "active" }, 0)).toBe("idle");
  });

  it("lists a worker's labels in key order", () => {
    expect(labelPairs({ os: "linux", gpu: "true", "app.unreal": "5.5" })).toEqual(["app.unreal=5.5", "gpu=true", "os=linux"]);
    expect(labelPairs({})).toEqual([]);
    expect(labelPairs(undefined)).toEqual([]);
  });

  it("says a pool's size and what the queue wants of it", () => {
    const pool = {
      name: "drafters",
      revision: 1,
      pool: {
        pool: "drafters",
        provider: "process",
        worker: { kind: "agent", owner: "gautier", capabilities: ["release-notes.draft"] },
        scale: { min: 0, max: 3, tasks_per_worker: 1, idle_seconds: 300, cooldown_seconds: 30 },
      },
    };
    expect(poolSize(pool, undefined)).toBe("0 to 3 instances");
    const demand = { groups: [], pools: [{ pool: "drafters", queued: 2, wanted: 2, min: 0, max: 3 }] };
    expect(poolSize(pool, demand)).toBe("0 to 3 instances · 2 queued for it, wants 2");
    const one = { ...pool, pool: { ...pool.pool, scale: { ...pool.pool.scale, min: 1, max: 1 } } };
    expect(poolSize(one, { groups: [], pools: [] })).toBe("1 instance");
  });

  it("names the limit that holds a pool back", () => {
    const pool = {
      name: "drafters",
      revision: 1,
      pool: {
        pool: "drafters",
        provider: "process",
        worker: { kind: "agent", owner: "gautier", capabilities: ["release-notes.draft"], labels: {} },
        scale: { min: 0, max: 3, tasks_per_worker: 1, idle_seconds: 300, cooldown_seconds: 30 },
      },
    };
    const share = { pool: "drafters", queued: 3, wanted: 3, min: 0, max: 3, running: 1, asked: 3, size: 1, limits: { max: 3, provider: 1 } };
    expect(poolSize(pool, { groups: [], pools: [{ ...share, capped_by: "provider" }] })).toBe(
      "0 to 3 instances · 3 queued for it, 3 wanted, 1 running, capped by provider capacity at 1",
    );
    expect(poolSize(pool, { groups: [], pools: [{ ...share, size: 3 }] })).toBe("0 to 3 instances · 3 queued for it, 3 wanted, 1 running");
    const spent = { ...share, size: 0, capped_by: "budget", budget: { hours_per_day: 8, used_hours: 8.04 } };
    expect(poolSize(pool, { groups: [], pools: [spent] })).toBe(
      "0 to 3 instances · 3 queued for it, 3 wanted, 1 running, capped by the daily budget at 0 · 8 of 8 worker-hours today",
    );
  });

  it("writes the join command", () => {
    expect(joinCommand({ code: "mgj_x" }, "https://board.lan/")).toBe("board worker join \\\n  --url https://board.lan \\\n  --code mgj_x");
    expect(joinCommand({ code: "mgj_x", ca_fingerprint: "ab:cd" }, "https://b")).toContain("--fingerprint ab:cd");
  });
});

describe("routes", () => {
  it("round-trips the day 5 views", () => {
    for (const route of [{ view: "runs" }, { view: "ladder" }, { view: "workers" }, { view: "workers", id: "a b" }] as const) {
      expect(parseRoute(href(route))).toEqual(route);
    }
  });
});

describe("holders", () => {
  it("counts the tasks each worker holds now", () => {
    const held = holders([
      { state: "claimed", holder: "a" },
      { state: "in_progress", holder: "a" },
      { state: "awaiting_approval", holder: "b" },
      { state: "queued", holder: null },
    ]);
    expect([...held]).toEqual([["a", 2]]);
  });
});

describe("traceHref", () => {
  const id = "4bf92f3577b34da6a3ce929d0e0e4736";
  it("links the run's trace in the viewer", () => {
    expect(traceHref("http://127.0.0.1:16686", id)).toBe(`http://127.0.0.1:16686/trace/${id}`);
    expect(traceHref("https://jaeger.example.com/", id)).toBe(`https://jaeger.example.com/trace/${id}`);
  });
  it("shows no link without a viewer, a trace or a sound one of each", () => {
    expect(traceHref(null, id)).toBeNull();
    expect(traceHref("http://127.0.0.1:16686", null)).toBeNull();
    expect(traceHref("http://127.0.0.1:16686", "../../evil")).toBeNull();
    expect(traceHref("javascript:alert(1)", id)).toBeNull();
  });
});

describe("copilot helpers", () => {
  const waiting = { ahead: 0, workers: ["unreal-1"], pools: [], unmatched: false };

  it("says where a request stands", () => {
    expect(copilotWaitNote(waiting)).toBe("Waiting for a copilot: you are next.");
    expect(copilotWaitNote({ ...waiting, ahead: 1 })).toBe("Waiting for a copilot: 1 ahead of you.");
    expect(copilotWaitNote({ ...waiting, workers: [], pools: ["unreal"] })).toBe(
      "Waiting for a copilot: you are next. The unreal pool is starting one.",
    );
    expect(copilotWaitNote({ ...waiting, pools: ["unreal"], capped_by: "max" })).toBe(
      "Waiting for a copilot: you are next. The unreal pool is capped by max.",
    );
    expect(copilotWaitNote({ ...waiting, workers: [], unmatched: true })).toContain("No active worker and no pool");
  });

  it("finds the worker's latest proposal", () => {
    const message = (seq: number, author: "person" | "worker", proposal?: unknown) => ({
      seq,
      lease: "01L",
      task: "01T",
      at: "2026-12-13T10:00:00Z",
      author,
      name: author === "person" ? "gautier" : "unreal-1",
      body: "…",
      ...(proposal === undefined ? {} : { proposal }),
    });
    expect(latestProposal([])).toBeNull();
    expect(latestProposal([message(1, "worker", { a: 1 }), message(2, "person"), message(3, "worker", { a: 2 })])?.proposal).toEqual({ a: 2 });
    expect(latestProposal([message(1, "worker", { a: 1 }), message(2, "worker")])?.seq).toBe(1);
  });
});
