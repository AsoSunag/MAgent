// The worker against a real `board serve`, with a fake drafter: the
// protocol, not the model. Leases last 2 seconds, so heartbeats every ~667 ms.

import { setTimeout as sleep } from "node:timers/promises";

import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { BoardClient } from "../src/client.js";
import type { DraftRequest, Drafter } from "../src/drafter.js";
import { VERSION } from "../src/version.js";
import { workOne } from "../src/worker.js";
import { Board } from "./board.js";

/** Returns fixed notes after `delayMs`, and remembers what it was asked. */
class FakeDrafter implements Drafter {
  readonly requests: Omit<DraftRequest, "signal">[] = [];

  constructor(private readonly delayMs = 0) {}

  async draft({ signal, ...request }: DraftRequest): Promise<string> {
    this.requests.push(request);
    await sleep(this.delayMs, undefined, { signal });
    return `# ${request.range}\n\n- Faster claims.`;
  }
}

/** Drafts until aborted, like a model run that is still going. */
class EndlessDrafter implements Drafter {
  started = Promise.withResolvers<undefined>();
  abortedWith: unknown;

  draft({ signal }: DraftRequest): Promise<string> {
    this.started.resolve(undefined);
    return new Promise((_, fail) => {
      signal.addEventListener("abort", () => {
        this.abortedWith = signal.reason;
        fail(signal.reason as Error);
      });
    });
  }
}

let board: Board;
let client: BoardClient;

beforeEach(async () => {
  board = await Board.start(2);
  client = new BoardClient({ url: board.url, token: board.agentToken, version: VERSION });
});

afterEach(async () => {
  await board.stop();
});

describe("the release notes worker", () => {
  it("ts_worker_drafts_and_submits", async () => {
    const id = await board.createTask("v1.2..v1.3");
    // The draft takes longer than the 2-second lease: only heartbeats keep it.
    const drafter = new FakeDrafter(3000);

    const outcome = await workOne({ client, drafter });

    expect(outcome).toEqual({ kind: "submitted", taskId: id, state: "awaiting_approval" });
    expect(drafter.requests).toEqual([
      { taskId: id, title: "Release notes for v1.2..v1.3", range: "v1.2..v1.3" },
    ]);
    const task = await board.task(id);
    expect(task.state).toBe("awaiting_approval");
    expect(task.submission?.worker).toBe("release-notes-agent");
    expect(task.submission?.worker_version).toBe(VERSION);

    const events = await board.events(id);
    const kinds = events.map((e) => e.kind.type);
    expect(kinds).toEqual(["task_created", "task_claimed", "task_started", "result_submitted"]);
    expect(kinds).not.toContain("lease_expired");
    const submitted = events.at(-1)?.kind;
    expect(submitted?.result).toEqual({ markdown: "# v1.2..v1.3\n\n- Faster claims." });
    expect(submitted?.worker_version).toBe(VERSION);
  });

  it("ts_worker_stops_when_cancelled", async () => {
    const id = await board.createTask("v1.2..v1.3");
    const drafter = new EndlessDrafter();

    const working = workOne({ client, drafter });
    await drafter.started.promise;
    await board.cancel(id);
    const outcome = await working;

    // The next heartbeat met 410 Gone and aborted the run; nothing was submitted.
    expect(outcome).toEqual({ kind: "lost", taskId: id, reason: "410 lease_cancelled" });
    expect(String(drafter.abortedWith)).toContain("lease lost: 410 lease_cancelled");
    const task = await board.task(id);
    expect(task.state).toBe("cancelled");
    const kinds = (await board.events(id)).map((e) => e.kind.type);
    expect(kinds).not.toContain("result_submitted");
  });

  it("finds nothing to do on an empty queue", async () => {
    const outcome = await workOne({ client, drafter: new FakeDrafter() });
    expect(outcome).toEqual({ kind: "idle" });
  });

  it("drafts again with the reviewer's feedback after a rejection", async () => {
    const id = await board.createTask("v1.2..v1.3");
    const drafter = new FakeDrafter();
    await workOne({ client, drafter });
    await board.reject(id, "Group the fixes by component");

    const outcome = await workOne({ client, drafter });

    expect(outcome).toEqual({ kind: "submitted", taskId: id, state: "awaiting_approval" });
    expect(drafter.requests[1]?.feedback).toBe("Group the fixes by component");
  });

  it("releases the task when drafting fails", async () => {
    const id = await board.createTask("v1.2..v1.3");
    const failing: Drafter = {
      draft: () => Promise.reject(new Error("model unavailable")),
    };

    const outcome = await workOne({ client, drafter: failing });

    expect(outcome).toMatchObject({ kind: "failed", taskId: id });
    expect((await board.task(id)).state).toBe("queued");
  });

  it("releases the task when told to stop", async () => {
    const id = await board.createTask("v1.2..v1.3");
    const drafter = new EndlessDrafter();
    const stop = new AbortController();

    const working = workOne({ client, drafter }, stop.signal);
    await drafter.started.promise;
    stop.abort();

    expect(await working).toEqual({ kind: "stopped", taskId: id });
    expect((await board.task(id)).state).toBe("queued");
  });
});
