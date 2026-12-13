// Copilot mode against a real `board serve` (week 7, day 7): gautier asks
// for a copilot on a task, the worker takes the request, proposes a draft in
// the chat, answers, and gautier submits the proposal with the chat as the
// transcript. A person who goes quiet is asked once, then the task goes back.

import { setTimeout as sleep } from "node:timers/promises";

import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { BoardClient } from "../src/client.js";
import { roleCopilot } from "../src/copilot.js";
import { FAKE_VERSION, FakeDrafter } from "../src/fakes.js";
import { drafterRole } from "../src/roles.js";
import { ChatMessage } from "../src/schemas.js";
import { workOne } from "../src/worker.js";
import { Board } from "./board.js";

let board: Board;
let client: BoardClient;

beforeEach(async () => {
  board = await Board.startCopilot(2);
  client = new BoardClient({
    url: board.url,
    token: board.agentToken,
    version: FAKE_VERSION,
  });
});

afterEach(async () => {
  await board.stop();
});

/** The lease gautier's copilot works under, once a worker has taken the request. */
async function copilotLease(id: string): Promise<string> {
  for (let i = 0; i < 100; i++) {
    const body = (await board.call(board.humanToken, "GET", `/tasks/${id}/copilot`)) as {
      copilot: { state: string; lease?: string } | null;
    };
    if (body.copilot?.state === "working" && body.copilot.lease !== undefined) return body.copilot.lease;
    await sleep(50);
  }
  throw new Error("no worker took the copilot request");
}

/** gautier's read of the chat after `after`, waiting for a message. */
async function read(lease: string, after: number): Promise<ChatMessage[]> {
  const body = (await board.call(
    board.humanToken,
    "GET",
    `/leases/${lease}/messages?after=${String(after)}&wait=10`,
  )) as {
    messages: unknown[];
  };
  return body.messages.map((m) => ChatMessage.parse(m));
}

describe("the worker as a copilot", () => {
  it("proposes in the chat and lets the person submit", async () => {
    const id = await board.createTask("v1.2..v1.3");
    await board.call(board.humanToken, "POST", `/tasks/${id}/copilot`);
    const role = drafterRole(new FakeDrafter());
    const working = workOne({
      client,
      role,
      copilot: roleCopilot(role),
      copilotIdleMs: 60_000,
    });

    const lease = await copilotLease(id);
    const [hello] = await read(lease, 0);
    expect(hello?.author).toBe("worker");
    expect(hello?.body).toMatch(/^Hello gautier\. Here is a first proposal/);
    expect(hello?.proposal).toEqual({
      markdown: "# Release notes v1.2..v1.3\n",
    });

    await board.call(board.humanToken, "POST", `/leases/${lease}/messages`, {
      body: "Looks right.",
    });
    const answers = await read(lease, (hello?.seq ?? 0) + 1);
    expect(answers.map((m) => m.body)).toEqual(["Noted. Press Submit when the proposal looks right."]);

    await board.call(board.humanToken, "POST", `/leases/${lease}/submit`, {
      result: hello?.proposal,
      chat: true,
    });
    expect(await working).toEqual({
      kind: "submitted",
      taskId: id,
      state: "awaiting_approval",
    });
    const task = await board.task(id);
    expect(task.submission?.worker).toBe("release-notes-agent");
    expect(task.submission?.worker_version).toBe(FAKE_VERSION);
    const kinds = (await board.events(id)).map((e) => e.kind.type);
    expect(kinds).toEqual([
      "task_created",
      "copilot_requested",
      "task_claimed",
      "task_started",
      "transcript_attached",
      "result_submitted",
    ]);
  });

  it("asks a quiet person once, then hands the task back", async () => {
    const id = await board.createTask("v1.2..v1.3");
    await board.call(board.humanToken, "POST", `/tasks/${id}/copilot`);
    const role = drafterRole(new FakeDrafter());
    const working = workOne({
      client,
      role,
      copilot: roleCopilot(role),
      copilotIdleMs: 500,
    });

    const lease = await copilotLease(id);
    const [hello] = await read(lease, 0);
    const [asked] = await read(lease, hello?.seq ?? 0);
    expect(asked?.body).toMatch(/^Are you still there\?/);

    expect(await working).toEqual({
      kind: "ended",
      taskId: id,
      reason: "the person went quiet",
    });
    const task = await board.task(id);
    expect([task.state, task.copilot]).toEqual(["queued", undefined]);
    expect((await board.events(id)).map((e) => e.kind.type).at(-1)).toBe("lease_released");
  });
});
