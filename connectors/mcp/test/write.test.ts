// The write tools over an in-memory MCP connection, against a real board:
// create, update, cancel and comment, and a claim the server keeps alive
// until Claude submits or releases it.

import { setTimeout as sleep } from "node:timers/promises";

import type { Client } from "@modelcontextprotocol/client";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { Board } from "./board.js";
import { call, connect } from "./mcp.js";

let board: Board;
const clients: Client[] = [];

beforeAll(async () => {
  board = await Board.start();
});

afterAll(async () => {
  await Promise.all(clients.map((c) => c.close()));
  await board.stop();
});

async function copilot(): Promise<Client> {
  const client = await connect(board.url, board.copilotToken);
  clients.push(client);
  return client;
}

interface TaskJson {
  id: string;
  state: string;
  title: string;
  version: number;
  inputs: unknown;
  priority?: number;
}

async function events(id: string): Promise<string[]> {
  const list = (await board.call(board.humanToken, "GET", `/tasks/${id}/events`)) as { kind: { type: string } }[];
  return list.map((e) => e.kind.type);
}

describe("create, update, cancel and comment", () => {
  it("creates a task for the user, and a repeated idempotency key returns the same one", async () => {
    const client = await copilot();
    const args = {
      task_type: "chore",
      title: "Water the plants",
      inputs: { description: "The ones on the balcony" },
      idempotency_key: "plants-1",
    };
    const first = await call(client, "create_task", args);
    expect(first.isError).toBe(false);
    const task = first.json.task as TaskJson;
    expect(task.state).toBe("queued");
    expect(first.json.created).toBe(true);
    expect(first.json.events).toEqual(["task_created"]);

    const again = await call(client, "create_task", args);
    expect((again.json.task as TaskJson).id).toBe(task.id);
    expect(again.json.created).toBe(false);

    const stored = (await board.call(board.humanToken, "GET", `/tasks/${task.id}`)) as { source: { system: string } };
    expect(stored.source.system).toBe("mcp");
  });

  it("takes inputs given as JSON text, as some clients send them", async () => {
    const client = await copilot();
    const { isError, json } = await call(client, "create_task", {
      task_type: "chore",
      title: "Text inputs",
      inputs: '{"description": "as a string"}',
    });
    expect(isError).toBe(false);
    expect((json.task as TaskJson).inputs).toEqual({ description: "as a string" });
  });

  it("refuses inputs the type's schema refuses, with the board's rule and the event that records it", async () => {
    const client = await copilot();
    const { isError, json } = await call(client, "create_task", {
      task_type: "chore",
      title: "Bad inputs",
      inputs: { description: 42 },
    });
    expect(isError).toBe(true);
    const error = json.error as { status: number; rule: string; reason: string };
    expect(error.status).toBe(400);
    expect(error.rule).toMatch(/input/);
    expect(json.hint).toMatch(/task_types/);
  });

  it("updates with the version it read, and a stale version is a 409 with a hint to read again", async () => {
    const client = await copilot();
    const created = await call(client, "create_task", { task_type: "chore", title: "Old title" });
    const task = created.json.task as TaskJson;

    const updated = await call(client, "update_task", {
      id: task.id,
      expected_version: task.version,
      title: "New title",
      priority: 5,
    });
    expect(updated.isError).toBe(false);
    expect((updated.json.task as TaskJson).title).toBe("New title");
    expect((updated.json.task as TaskJson).priority).toBe(5);

    const stale = await call(client, "update_task", { id: task.id, expected_version: task.version, title: "Lost" });
    expect(stale.isError).toBe(true);
    expect((stale.json.error as { status: number; rule: string }).status).toBe(409);
    expect((stale.json.error as { rule: string }).rule).toBe("version_conflict");
    expect(stale.json.hint).toMatch(/get_task/);
  });

  it("cannot change a task someone else created: the board's 403 and its event come back", async () => {
    // The admin made it, not the user: the board refuses the user's copilot.
    const id = await board.create(board.adminToken, { task_type: "chore", title: "The admin's" });
    const client = await copilot();
    const { isError, json } = await call(client, "cancel_task", { id, reason: "not mine" });
    expect(isError).toBe(true);
    const error = json.error as { status: number; rule: string; event?: string };
    expect(error.status).toBe(403);
    expect(error.rule).toBe("policy.not_creator");
    expect(error.event).toMatch(/^[0-9A-Z]{26}$/);
    expect(await events(id)).not.toContain("task_cancelled");
  });

  it("cancels a task the user created, and comments on any task", async () => {
    const client = await copilot();
    const created = await call(client, "create_task", { task_type: "chore", title: "Not needed" });
    const id = (created.json.task as TaskJson).id;

    const commented = await call(client, "comment", { id, body: "Turns out this is done already." });
    expect(commented.isError).toBe(false);
    expect(commented.json.events).toEqual(["comment_added"]);

    const cancelled = await call(client, "cancel_task", { id, reason: "duplicate" });
    expect(cancelled.isError).toBe(false);
    expect((cancelled.json.task as TaskJson).state).toBe("cancelled");
  });
});

describe("claims", () => {
  it("claims by id, starts the task, and submits a result that then waits for a person", async () => {
    const id = await board.create(board.humanToken, { task_type: "chore", title: "Sort the mail" });
    const client = await copilot();
    const claimed = await call(client, "claim_task", { id });
    expect(claimed.isError).toBe(false);
    expect(claimed.json.claimed).toBe(true);
    expect(claimed.json.dep_results).toEqual([]);
    expect(claimed.json).not.toHaveProperty("upload");
    expect(await events(id)).toContain("task_started");

    const mine = await call(client, "my_claims");
    expect((mine.json.claims as { task: string }[]).map((c) => c.task)).toContain(id);

    const submitted = await call(client, "submit_result", { id, result: { summary: "Two bills, one letter" } });
    expect(submitted.isError).toBe(false);
    expect((submitted.json.task as TaskJson).state).toBe("awaiting_approval");

    const after = await call(client, "my_claims");
    expect((after.json.claims as { task: string }[]).map((c) => c.task)).not.toContain(id);

    // The copilot cannot approve its own result, and the person it works for
    // submitted through it, so they cannot either: someone else reviews it.
    await expect(board.call(board.copilotToken, "POST", `/tasks/${id}/approve`)).rejects.toThrow(/403/);
    await expect(board.call(board.humanToken, "POST", `/tasks/${id}/approve`)).rejects.toThrow(/self_approval/);
  });

  it("claims the next task of a type, and says so when none is queued", async () => {
    const client = await copilot();
    const none = await call(client, "claim_task", { task_type: "quick" });
    expect(none.isError).toBe(false);
    expect(none.json.claimed).toBe(false);

    const id = await board.create(board.humanToken, { task_type: "quick", title: "Next one" });
    const next = await call(client, "claim_task", { task_type: "quick" });
    expect(next.json.claimed).toBe(true);
    expect((next.json.task as TaskJson).id).toBe(id);
    await call(client, "release_task", { id });

    const both = await call(client, "claim_task", { id, task_type: "quick" });
    expect(both.isError).toBe(true);
  });

  it("keeps the claim alive past its 2-second lease with heartbeats", async () => {
    const id = await board.create(board.humanToken, { task_type: "quick", title: "Slow work" });
    const client = await copilot();
    expect((await call(client, "claim_task", { id })).json.claimed).toBe(true);

    await sleep(3_500);
    const submitted = await call(client, "submit_result", { id, result: { summary: "done slowly" } });
    expect(submitted.isError).toBe(false);
    expect((submitted.json.task as TaskJson).state).toBe("awaiting_approval");
    const history = await events(id);
    expect(history).not.toContain("lease_expired");
  });

  it("keeps the claim when the board refuses a result, so Claude can fix it and submit again", async () => {
    const id = await board.create(board.humanToken, { task_type: "quick", title: "Picky output" });
    const client = await copilot();
    await call(client, "claim_task", { id });

    const refused = await call(client, "submit_result", { id, result: { summary: "" } });
    expect(refused.isError).toBe(true);
    expect((refused.json.error as { status: number }).status).toBe(400);

    // Still held, past the lease, by the heartbeat.
    await sleep(2_500);
    const fixed = await call(client, "submit_result", { id, result: { summary: "now it has words" } });
    expect(fixed.isError).toBe(false);
    expect(await events(id)).not.toContain("lease_expired");
  });

  it("releases a claim, and then holds nothing to submit", async () => {
    const id = await board.create(board.humanToken, { task_type: "chore", title: "Give it back" });
    const client = await copilot();
    await call(client, "claim_task", { id });

    const released = await call(client, "release_task", { id });
    expect(released.isError).toBe(false);
    expect((released.json.task as TaskJson).state).toBe("queued");

    const late = await call(client, "submit_result", { id, result: { summary: "too late" } });
    expect(late.isError).toBe(true);
    expect(late.json.text).toMatch(/holds no claim on task/);
  });

  it("stops heartbeating when the task is cancelled, and says why on the next submit", async () => {
    const id = await board.create(board.humanToken, { task_type: "quick", title: "Cancelled under me" });
    const client = await copilot();
    await call(client, "claim_task", { id });
    await board.call(board.humanToken, "POST", `/tasks/${id}/cancel`, { reason: "changed my mind" });

    // The next heartbeat (within ~700 ms) finds the lease gone.
    await sleep(1_200);
    const late = await call(client, "submit_result", { id, result: { summary: "never sent" } });
    expect(late.isError).toBe(true);
    expect(late.json.text).toMatch(/took back this session's claim .*410 lease_cancelled/);
    expect(await events(id)).not.toContain("result_submitted");
  });

  it("lets the lease lapse when the session ends, and the sweeper puts the task back", async () => {
    const id = await board.create(board.humanToken, { task_type: "quick", title: "Abandoned" });
    const client = await connect(board.url, board.copilotToken);
    await call(client, "claim_task", { id });
    await client.close();

    await sleep(3_000);
    const task = (await board.call(board.humanToken, "GET", `/tasks/${id}`)) as TaskJson;
    expect(task.state).toBe("queued");
    expect(await events(id)).toContain("lease_expired");
  });

  it("lets the claims go once the session calls no tool for the idle cap, and says why on submit", async () => {
    const id = await board.create(board.humanToken, { task_type: "quick", title: "Left open" });
    const lines: string[] = [];
    const client = await connect(board.url, board.copilotToken, undefined, {
      idleMs: 500,
      log: (line) => lines.push(line),
    });
    clients.push(client);
    expect((await call(client, "claim_task", { id })).isError).toBe(false);

    // The session stays open, but calls nothing: past the 2-second lease,
    // the heartbeats have stopped and the sweeper has put the task back.
    await sleep(3_500);
    const task = (await board.call(board.humanToken, "GET", `/tasks/${id}`)) as TaskJson;
    expect(task.state).toBe("queued");
    expect(await events(id)).toContain("lease_expired");
    expect(lines.some((l) => l.includes("idle: stopped the heartbeats of 1 claim"))).toBe(true);

    const late = await call(client, "submit_result", { id, result: { summary: "done" } });
    expect(late.isError).toBe(true);
    expect(JSON.stringify(late.json)).toMatch(/called no tool for/);
  });

  it("keeps a claim alive past the idle cap while the session keeps calling tools", async () => {
    const id = await board.create(board.humanToken, { task_type: "quick", title: "Busy" });
    const client = await connect(board.url, board.copilotToken, undefined, { idleMs: 1_000 });
    clients.push(client);
    await call(client, "claim_task", { id });
    for (let n = 0; n < 6; n++) {
      await sleep(500);
      await call(client, "my_claims");
    }
    const done = await call(client, "submit_result", { id, result: { summary: "done" } });
    expect(done.isError, JSON.stringify(done.json)).toBe(false);
  });
});
