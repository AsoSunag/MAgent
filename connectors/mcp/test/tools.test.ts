// The read tools over an in-memory MCP connection, against a real board.

import { Client, InMemoryTransport } from "@modelcontextprotocol/client";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { BoardClient } from "../src/board.js";
import { MAX_DEPTH, createServer } from "../src/server.js";
import { Board } from "./board.js";

let board: Board;

beforeAll(async () => {
  board = await Board.start();
});

afterAll(async () => {
  await board.stop();
});

/** An MCP client connected to a fresh server holding `token`. */
async function connect(token: string, url = board.url): Promise<Client> {
  const server = createServer(new BoardClient({ url, token }));
  const [clientSide, serverSide] = InMemoryTransport.createLinkedPair();
  await server.connect(serverSide);
  const client = new Client({ name: "test", version: "0.0.0" });
  await client.connect(clientSide);
  return client;
}

interface Answer {
  isError: boolean;
  json: Record<string, unknown>;
}

async function call(client: Client, name: string, args: Record<string, unknown> = {}): Promise<Answer> {
  const result = await client.callTool({ name, arguments: args });
  const content = result.content as { type: string; text: string }[];
  const text = content[0]?.text ?? "";
  let json: Record<string, unknown>;
  try {
    json = JSON.parse(text) as Record<string, unknown>;
  } catch {
    json = { text };
  }
  return { isError: result.isError === true, json };
}

function ids(list: unknown): string[] {
  return (list as { id: string }[]).map((t) => t.id);
}

describe("the read tools", () => {
  it("offers the five read tools, all read-only, and no approve or reject", async () => {
    const client = await connect(board.copilotToken);
    const { tools } = await client.listTools();
    expect(tools.map((t) => t.name).sort()).toEqual(["get_task", "inbox", "list_tasks", "run_tree", "task_types"]);
    for (const tool of tools) {
      expect(tool.annotations?.readOnlyHint, tool.name).toBe(true);
      expect(tool.annotations?.destructiveHint, tool.name).toBe(false);
    }
    await client.close();
  });

  it("inbox lists what the copilot may claim, and never a result to review", async () => {
    const chore = await board.create(board.humanToken, { task_type: "chore", title: "Tidy the README" });
    // A draft the agent submits waits for a person's approval (L2).
    const draft = await board.create(board.humanToken, {
      task_type: "release-notes.draft",
      title: "Draft v1.0.0..v1.1.0",
      inputs: { range: "v1.0.0..v1.1.0" },
    });
    const lease = await board.claim(board.agentToken, draft);
    await board.submit(board.agentToken, lease, { markdown: "# Notes" });

    const human = (await board.call(board.humanToken, "GET", "/inbox")) as { review: { id: string }[] };
    expect(ids(human.review)).toContain(draft);

    const client = await connect(board.copilotToken);
    const { isError, json } = await call(client, "inbox");
    expect(isError).toBe(false);
    expect((json.worker as { id: string; kind: string }).kind).toBe("copilot");
    expect(ids(json.claim)).toContain(chore);
    expect(ids(json.claim)).not.toContain(draft);
    expect(json.review).toEqual([]);
    await client.close();
  });

  it("list_tasks filters, pages newest first, and returns summaries", async () => {
    const made: string[] = [];
    for (let i = 0; i < 3; i++) {
      made.push(await board.create(board.humanToken, { task_type: "chore", title: `Paging ${i}` }));
    }
    const client = await connect(board.copilotToken);
    const first = await call(client, "list_tasks", { type: "chore", limit: 2 });
    expect(first.isError).toBe(false);
    const total = first.json.total as number;
    expect(total).toBeGreaterThanOrEqual(3);
    expect(ids(first.json.tasks)).toEqual([made[2], made[1]]);
    expect(first.json.next_offset).toBe(2);
    expect(Object.keys((first.json.tasks as object[])[0] ?? {})).not.toContain("inputs");

    const second = await call(client, "list_tasks", { type: "chore", limit: 2, offset: 2 });
    expect(ids(second.json.tasks)[0]).toBe(made[0]);

    const queued = await call(client, "list_tasks", { state: "awaiting_approval" });
    for (const task of queued.json.tasks as { state: string }[]) expect(task.state).toBe("awaiting_approval");

    const tooMany = await call(client, "list_tasks", { limit: 1000 });
    expect(tooMany.isError).toBe(true);
    await client.close();
  });

  it("get_task returns the task, and its newest events on request", async () => {
    const id = await board.create(board.humanToken, {
      task_type: "chore",
      title: "Read me",
      inputs: { description: "Check the links" },
    });
    for (const body of ["one", "two", "three"]) {
      await board.call(board.humanToken, "POST", `/tasks/${id}/comments`, { body });
    }
    const client = await connect(board.copilotToken);
    const plain = await call(client, "get_task", { id });
    expect(plain.isError).toBe(false);
    expect((plain.json.task as { inputs: unknown }).inputs).toEqual({ description: "Check the links" });
    expect(plain.json.events).toBeUndefined();

    const withEvents = await call(client, "get_task", { id, events: true, events_limit: 2 });
    expect(withEvents.json.events_total).toBe(4);
    const events = withEvents.json.events as { kind: { type: string; body?: string } }[];
    expect(events.map((e) => e.kind.body)).toEqual(["two", "three"]);
    await client.close();
  });

  it("task_types lists every type with its autonomy rung and input schema", async () => {
    const client = await connect(board.copilotToken);
    const { json } = await call(client, "task_types");
    const types = json.task_types as { task_type: string; autonomy: string; input_schema: unknown }[];
    const draft = types.find((t) => t.task_type === "release-notes.draft");
    expect(draft?.autonomy).toBe("L2");
    expect(draft?.input_schema).toMatchObject({ required: ["range"] });
    expect(types.map((t) => t.task_type)).toContain("chore");
    await client.close();
  });

  it("run_tree climbs to the run and returns its children", async () => {
    const run = await board.create(board.humanToken, { task_type: "chore", title: "Run" });
    const a = await board.create(board.humanToken, { task_type: "chore", title: "Step a", parent: run });
    const b = await board.create(board.humanToken, { task_type: "chore", title: "Step b", parent: run });
    const a1 = await board.create(board.humanToken, { task_type: "chore", title: "Step a.1", parent: a });

    const client = await connect(board.copilotToken);
    const { isError, json } = await call(client, "run_tree", { id: a1 });
    expect(isError).toBe(false);
    const tree = json.run as { id: string; children: { id: string; children: { id: string }[] }[] };
    expect(tree.id).toBe(run);
    expect(tree.children.map((c) => c.id)).toEqual([a, b]);
    expect(tree.children[0]?.children.map((c) => c.id)).toEqual([a1]);
    expect(json.truncated).toBeUndefined();
    await client.close();
  });

  it("run_tree says when the run is more parents up than it climbs", async () => {
    let parent = await board.create(board.humanToken, { task_type: "chore", title: "Level 0" });
    const chain = [parent];
    for (let level = 1; level <= MAX_DEPTH + 1; level++) {
      parent = await board.create(board.humanToken, { task_type: "chore", title: `Level ${level}`, parent });
      chain.push(parent);
    }

    const client = await connect(board.copilotToken);
    const { isError, json } = await call(client, "run_tree", { id: chain[MAX_DEPTH + 1] });
    expect(isError).toBe(false);
    expect((json.run as { id: string }).id).toBe(chain[1]);
    expect(json.truncated).toBe(true);
    expect(json.parent).toBe(chain[0]);
    await client.close();
  });
});

describe("errors", () => {
  it("an unknown task is a tool error with the board's rule", async () => {
    const client = await connect(board.copilotToken);
    const { isError, json } = await call(client, "get_task", { id: "01JZZZZZZZZZZZZZZZZZZZZZZZ" });
    expect(isError).toBe(true);
    expect((json.error as { status: number }).status).toBe(404);
    expect(json.hint).toMatch(/list_tasks/);
    await client.close();
  });

  it.each([
    ["a human worker's", () => board.humanToken, /a human worker, gautier/],
    ["an agent's", () => board.agentToken, /an? agent worker/],
    ["the admin", () => board.adminToken, /no worker/],
  ])("refuses every tool with %s token: only a copilot token is accepted", async (_, token, message) => {
    const client = await connect(token());
    for (const name of ["inbox", "list_tasks", "task_types"]) {
      const { isError, json } = await call(client, name);
      expect(isError, name).toBe(true);
      expect(json.text).toMatch(/BOARD_TOKEN must be a copilot worker's token/);
      expect(json.text).toMatch(message);
    }
    await client.close();
  });

  it("a revoked token is a 401 tool error", async () => {
    const client = await connect("not-a-token");
    const { isError, json } = await call(client, "inbox");
    expect(isError).toBe(true);
    expect((json.error as { status: number }).status).toBe(401);
    await client.close();
  });

  it("a board that does not answer is a tool error, and the next call tries again", async () => {
    let down = true;
    const flaky: typeof fetch = (input, init) =>
      down ? Promise.reject(new TypeError("fetch failed")) : fetch(input, init);
    const server = createServer(new BoardClient({ url: board.url, token: board.copilotToken, fetch: flaky }));
    const [clientSide, serverSide] = InMemoryTransport.createLinkedPair();
    await server.connect(serverSide);
    const client = new Client({ name: "test", version: "0.0.0" });
    await client.connect(clientSide);

    const failed = await call(client, "inbox");
    expect(failed.isError).toBe(true);
    expect((failed.json.error as { rule: string }).rule).toBe("unreachable");
    expect(failed.json.hint).toMatch(/BOARD_URL/);

    down = false;
    const retried = await call(client, "inbox");
    expect(retried.isError).toBe(false);
    expect((retried.json.worker as { kind: string }).kind).toBe("copilot");
    await client.close();
  });

  it("an answer the server does not read is a tool error, and the next call tries again", async () => {
    let garbled = true;
    const odd: typeof fetch = async (input, init) => {
      const response = await fetch(input, init);
      if (!garbled) return response;
      const inbox = (await response.json()) as { worker: { kind: string } };
      inbox.worker.kind = "robot";
      return new Response(JSON.stringify(inbox), { status: response.status, headers: response.headers });
    };
    const server = createServer(new BoardClient({ url: board.url, token: board.copilotToken, fetch: odd }));
    const [clientSide, serverSide] = InMemoryTransport.createLinkedPair();
    await server.connect(serverSide);
    const client = new Client({ name: "test", version: "0.0.0" });
    await client.connect(clientSide);

    const failed = await call(client, "inbox");
    expect(failed.isError).toBe(true);
    expect((failed.json.error as { rule: string }).rule).toBe("unexpected_answer");
    expect((failed.json.error as { reason: string }).reason).toMatch(/^\/inbox: worker\.kind: /);
    expect(failed.json.hint).toMatch(/versions may differ/);

    garbled = false;
    const retried = await call(client, "inbox");
    expect(retried.isError).toBe(false);
    expect((retried.json.worker as { kind: string }).kind).toBe("copilot");
    await client.close();
  });
});
