// Week 6, day 2 (design decision 16): create_task_type and set_rung. The
// board takes them only from an admin person, here through their copilot,
// and the server sends nothing until the user confirms the change in a form:
// a declined, cancelled or unanswerable confirm leaves the board as it was.

import { Client, InMemoryTransport } from "@modelcontextprotocol/client";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { BoardClient } from "../src/board.js";
import { createServer } from "../src/server.js";
import { Board } from "./board.js";
import { call } from "./mcp.js";

let board: Board;
let dana = "";
const clients: Client[] = [];

type Answer = { action: "accept" | "decline" | "cancel"; content?: Record<string, boolean> };

beforeAll(async () => {
  board = await Board.start();
  // A person who is not an admin, working through their own copilot.
  dana = await board.register({ id: "dana-copilot", kind: "copilot", capabilities: ["chore"], owner: "dana" });
});

afterAll(async () => {
  await Promise.all(clients.map((c) => c.close()));
  await board.stop();
});

/** A copilot session; with `answer`, the client shows the user a form and answers it. */
async function session(token: string, answer?: () => Answer): Promise<{ client: Client; asked: string[] }> {
  const server = createServer(new BoardClient({ url: board.url, token }));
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

interface PolicyRow {
  task_type: string;
  autonomy: string;
  revision: number;
  can_create: boolean;
}

async function policies(): Promise<PolicyRow[]> {
  return (await board.call(board.humanToken, "GET", "/policies")) as PolicyRow[];
}

async function rungOf(taskType: string): Promise<string | undefined> {
  return (await policies()).find((p) => p.task_type === taskType)?.autonomy;
}

describe("policy tools", () => {
  it("sends nothing when the user declines, cancels, leaves the box unticked, or cannot be asked", async () => {
    const answers: (() => Answer)[] = [
      () => ({ action: "decline" }),
      () => ({ action: "cancel" }),
      () => ({ action: "accept", content: { confirm: false } }),
    ];
    for (const answer of [...answers, undefined]) {
      const { client } = await session(board.copilotToken, answer);
      const created = await call(client, "create_task_type", { name: "triage", reason: "we triage on Mondays" });
      expect(created.isError).toBe(false);
      expect(created.json.created).toBe(false);
      const moved = await call(client, "set_rung", { task_type: "chore", to: "L1", reason: "all approved" });
      expect(moved.isError).toBe(false);
      expect(moved.json.changed).toBe(false);
      expect(moved.json.reason).toMatch(answer === undefined ? /cannot show one/ : /did not confirm/);
    }
    expect(await rungOf("triage")).toBeUndefined();
    expect(await rungOf("chore")).toBe("L0");
  });

  it("creates a type and moves its rung once the user confirms, showing the evidence first", async () => {
    const { client, asked } = await session(board.copilotToken, accept);
    const created = await call(client, "create_task_type", {
      name: "triage",
      description: "Sort a new bug into a component",
      reason: "we triage on Mondays",
    });
    expect(created.isError, JSON.stringify(created.json)).toBe(false);
    expect(created.json).toMatchObject({ created: true, task_type: "triage", autonomy: "L0", revision: 1 });
    expect(asked[0]).toMatch(/create the task type "triage"/);

    // The running board offers it at once: a person may create one.
    const row = (await policies()).find((p) => p.task_type === "triage");
    expect(row?.can_create).toBe(true);

    const moved = await call(client, "set_rung", { task_type: "triage", to: "L2", reason: "it has been right" });
    expect(moved.isError, JSON.stringify(moved.json)).toBe(false);
    expect(moved.json).toMatchObject({ changed: true, autonomy: "L2", revision: 2 });
    expect(asked[1]).toMatch(/from L0 to L2/);
    expect(asked[1]).toMatch(/No result of this type has been submitted yet/);

    // The event says it came through MCP, from the user, with the reason.
    const detail = (await board.call(board.humanToken, "GET", "/policies/triage")) as {
      events: { actor: { id?: string; worker?: string }; kind: Record<string, unknown> }[];
    };
    const change = detail.events.find((e) => e.kind.type === "autonomy_changed");
    expect(change?.kind).toMatchObject({ channel: "mcp", reason: "it has been right", from: "L0", to: "L2" });
    expect(change?.actor).toMatchObject({ id: "gautier", worker: "gautier-copilot" });

    // L3 without an output schema: the board refuses, after the confirm.
    const refused = await call(client, "set_rung", { task_type: "triage", to: "L3", reason: "trust it" });
    expect(refused.isError).toBe(true);
    expect(refused.json.error).toMatchObject({ status: 400, rule: "policy.invalid_policy" });
    expect(await rungOf("triage")).toBe("L2");
  });

  it("sends nothing when the type moved between the form and the tick", async () => {
    const { client } = await session(board.copilotToken, accept);
    const created = await call(client, "create_task_type", { name: "raced", reason: "for the race" });
    expect(created.json.created).toBe(true);
    // Another admin moves the type while the user reads the form, then the user ticks the box.
    const asked: string[] = [];
    client.setRequestHandler("elicitation/create", async (request) => {
      asked.push((request.params as unknown as { message: string }).message);
      await board.call(board.adminToken, "POST", "/policies/raced/rung", { to: "L2", reason: "meanwhile" });
      return accept();
    });
    const moved = await call(client, "set_rung", { task_type: "raced", to: "L1", reason: "the user saw L0" });
    expect(asked).toEqual([expect.stringMatching(/from L0 to L1/)]);
    expect(moved.isError, JSON.stringify(moved.json)).toBe(false);
    expect(moved.json.changed).toBe(false);
    expect(moved.json.reason).toMatch(/changed after the user was asked \(they saw L0, it is now at L2\)/);
    expect(await rungOf("raced")).toBe("L2");
  });

  it("is refused 403 for a copilot whose owner is not an admin, even when they confirm", async () => {
    const { client } = await session(dana, accept);
    const created = await call(client, "create_task_type", { name: "dana-type", reason: "mine" });
    expect(created.isError).toBe(true);
    expect(created.json.error).toMatchObject({ status: 403, rule: "policy.admin_only" });
    const moved = await call(client, "set_rung", { task_type: "chore", to: "L4", reason: "faster" });
    expect(moved.isError).toBe(true);
    expect(moved.json.error).toMatchObject({ status: 403, rule: "policy.admin_only" });
    expect(await rungOf("chore")).toBe("L0");
    expect(await rungOf("dana-type")).toBeUndefined();
  });
});
