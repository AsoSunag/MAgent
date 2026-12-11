// Week 6, day 7 (design decision 15): create_plan. The server asks
// classify-task about each step, shows the user the steps with the
// suggestions, and creates the `plan` run only once they tick the box. A
// declined confirm creates nothing and cancels the questions; the same plan
// sent twice is one run; the run's planner turns it into plan.step tasks.

import { Client, InMemoryTransport } from "@modelcontextprotocol/client";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { BoardClient } from "../src/board.js";
import { createServer } from "../src/server.js";
import { Board } from "./board.js";
import { call } from "./mcp.js";

let board: Board;
let classifier = "";
let planner = "";
const clients: Client[] = [];

type Answer = { action: "accept" | "decline" | "cancel"; content?: Record<string, boolean> };

beforeAll(async () => {
  board = await Board.start();
  classifier = await board.register({ id: "classifier", kind: "agent", capabilities: ["classify-task"] });
  planner = await board.register({ id: "planner", kind: "agent", capabilities: ["plan"] });
});

afterAll(async () => {
  await Promise.all(clients.map((c) => c.close()));
  await board.stop();
});

/** A copilot session that waits `waitMs` for suggestions; with `answer`, the client shows forms. */
async function session(answer?: () => Answer, waitMs = 0): Promise<{ client: Client; asked: string[] }> {
  const server = createServer(new BoardClient({ url: board.url, token: board.copilotToken }), {
    classifyWaitMs: waitMs,
  });
  const [clientSide, serverSide] = InMemoryTransport.createLinkedPair();
  await server.connect(serverSide);
  const client = new Client(
    { name: "test", version: "0.0.0" },
    answer === undefined ? {} : { capabilities: { elicitation: { form: {} } } },
  );
  const asked: string[] = [];
  if (answer !== undefined) {
    client.setRequestHandler("elicitation/create", (request) => {
      asked.push((request.params as unknown as { message: string }).message);
      return answer();
    });
  }
  await client.connect(clientSide);
  clients.push(client);
  return { client, asked };
}

const accept = (): Answer => ({ action: "accept", content: { confirm: true } });

interface TaskRow {
  id: string;
  task_type: string;
  state: string;
  title: string;
  parent: string | null;
  inputs: Record<string, unknown>;
  deps: string[];
}

async function tasks(type: string): Promise<TaskRow[]> {
  return (await board.call(board.adminToken, "GET", `/tasks?type=${type}`)) as TaskRow[];
}

/** Answer every queued classify-task the way a sure classifier would: release-notes.draft for notes, else chore. */
async function classifyQueued(): Promise<number> {
  let answered = 0;
  for (const t of await tasks("classify-task")) {
    if (t.state !== "queued") continue;
    const lease = await board.claim(classifier, t.id);
    await board.call(classifier, "POST", `/leases/${lease}/heartbeat`, {});
    const notes = String(t.inputs.title).includes("release notes");
    await board.submit(classifier, lease, {
      type: notes ? "release-notes.draft" : "chore",
      suggested: notes ? "release-notes.draft" : "chore",
      confidence: notes ? 0.92 : 0.81,
      threshold: 0.7,
    });
    answered++;
  }
  return answered;
}

const plan = (goal: string) => ({
  goal,
  source: "https://claude.ai/artifact/example",
  steps: [
    { step: "notes", title: "Draft the release notes for v1.2.0" },
    { step: "post", title: "Write the LinkedIn post", description: "Short, with the clip", deps: ["notes"] },
  ],
});

describe("create_plan", () => {
  it("creates nothing when the client cannot show a form", async () => {
    const { client } = await session();
    const answer = await call(client, "create_plan", plan("No form"));
    expect(answer.json).toMatchObject({ created: false });
    expect((await tasks("plan")).filter((t) => t.title.includes("No form"))).toHaveLength(0);
    expect(await tasks("classify-task")).toHaveLength(0);
  });

  it("refuses a step that waits on a step the plan does not have, before asking anyone", async () => {
    const { client, asked } = await session(accept);
    const answer = await call(client, "create_plan", {
      goal: "Bad deps",
      steps: [{ step: "a", title: "A", deps: ["b"] }],
    });
    expect(answer.isError).toBe(true);
    expect(JSON.stringify(answer.json)).toContain("not a step of the plan");
    expect(asked).toHaveLength(0);
  });

  it("creates nothing when the user declines, and cancels the questions it asked", async () => {
    const { client, asked } = await session(() => ({ action: "decline" }));
    const answer = await call(client, "create_plan", plan("Declined"));
    expect(asked).toHaveLength(1);
    expect(answer.json).toMatchObject({ created: false });
    expect((await tasks("plan")).filter((t) => t.title.includes("Declined"))).toHaveLength(0);
    const questions = await tasks("classify-task");
    expect(questions).toHaveLength(2);
    expect(questions.every((q) => q.state === "cancelled")).toBe(true);
  });

  it("creates nothing when the box is left unticked", async () => {
    const { client } = await session(() => ({ action: "accept", content: { confirm: false } }));
    expect((await call(client, "create_plan", { ...plan("Unticked"), suggest: false })).json).toMatchObject({
      created: false,
    });
    expect((await tasks("plan")).filter((t) => t.title.includes("Unticked"))).toHaveLength(0);
  });

  it("shows each step's suggestion, creates one run, and the same plan again is the same run", async () => {
    // The classifier answers while create_plan waits for it.
    const { client, asked } = await session(accept, 10_000);
    const answering = (async () => {
      for (let i = 0; i < 100; i++) {
        if ((await classifyQueued()) > 0 && (await tasks("classify-task")).every((t) => t.state !== "queued")) return;
        await new Promise((r) => setTimeout(r, 100));
      }
    })();
    const first = await call(client, "create_plan", plan("Ship v1.2.0"));
    await answering;
    expect(first.isError).toBe(false);
    expect(asked[0]).toContain("Ship v1.2.0");
    expect(asked[0]).toContain("notes: Draft the release notes for v1.2.0 [suggested: release-notes.draft, 92%]");
    expect(asked[0]).toContain("post: Write the LinkedIn post [suggested: chore, 81%]");
    expect(asked[0]).toContain("(after notes)");
    expect(first.json).toMatchObject({ created: true, state: "queued" });
    const run = first.json.run as string;

    const [row] = (await tasks("plan")).filter((t) => t.id === run);
    const steps = row?.inputs.steps as Record<string, unknown>[];
    expect(steps[0]).toMatchObject({ step: "notes", suggested_type: "release-notes.draft", confidence: 0.92 });
    expect(steps[1]).toMatchObject({ step: "post", suggested_type: "chore", deps: ["notes"] });
    expect(typeof steps[0]?.classify_task).toBe("string");

    // A retry of the same plan: the same run, no second one.
    const again = await call(client, "create_plan", plan("Ship v1.2.0"));
    expect(again.json).toMatchObject({ created: false, run });
    expect((await tasks("plan")).filter((t) => t.title.includes("Ship v1.2.0"))).toHaveLength(1);
  });

  it("becomes a run of plan.step tasks once the planner answers, with the deps and suggestions", async () => {
    const { client } = await session(accept);
    const created = await call(client, "create_plan", { ...plan("Run it"), suggest: false });
    const run = created.json.run as string;
    // The planner role's answer (release-notes-agent --role plan): the steps, as plan.step tasks.
    const [row] = (await tasks("plan")).filter((t) => t.id === run);
    const steps = row?.inputs.steps as { step: string; title: string; deps?: string[] }[];
    const lease = await board.claim(planner, run);
    await board.call(planner, "POST", `/leases/${lease}/heartbeat`, {});
    await board.submit(planner, lease, {
      children: steps.map((s) => ({
        step: s.step,
        type: "plan.step",
        title: s.title,
        inputs: { goal: "Run it" },
        ...(s.deps === undefined ? {} : { deps: s.deps }),
      })),
    });
    const children = (await tasks("plan.step")).filter((t) => t.parent === run);
    expect(children.map((c) => [c.title, c.state])).toEqual([
      ["Draft the release notes for v1.2.0", "queued"],
      ["Write the LinkedIn post", "blocked"],
    ]);
    // A plan's spawn rule allows plan.step only: a run cannot make itself anything else.
    expect(await tasks("chore")).toHaveLength(0);
  });
});
