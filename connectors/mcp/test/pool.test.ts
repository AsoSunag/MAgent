// Week 7, day 3 (design decision 19): change_pool. The board takes a pool
// change only from an admin person, here through their copilot, and the
// server sends nothing until the user confirms it in a form that shows the
// old and new values: a declined, cancelled or unanswerable confirm, or a
// pool that changed after the form, leaves the board as it was.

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
  dana = await board.register({ id: "dana-copilot", kind: "copilot", capabilities: ["chore"], owner: "dana" });
});

afterAll(async () => {
  await Promise.all(clients.map((c) => c.close()));
  await board.stop();
});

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

interface PoolDetail {
  revision: number;
  pool: { scale: { min: number; max: number } };
  events: { actor: { id?: string; worker?: string }; kind: Record<string, unknown> }[];
}

async function summarisers(): Promise<PoolDetail> {
  return (await board.call(board.humanToken, "GET", "/pools/summarisers")) as PoolDetail;
}

describe("change_pool", () => {
  it("sends nothing when the user declines, cancels, leaves the box unticked, or cannot be asked", async () => {
    const answers: (() => Answer)[] = [
      () => ({ action: "decline" }),
      () => ({ action: "cancel" }),
      () => ({ action: "accept", content: { confirm: false } }),
    ];
    for (const answer of [...answers, undefined]) {
      const { client } = await session(board.copilotToken, answer);
      const changed = await call(client, "change_pool", { pool: "summarisers", max: 9, reason: "more" });
      expect(changed.isError).toBe(false);
      expect(changed.json.changed).toBe(false);
      expect(changed.json.reason).toMatch(answer === undefined ? /cannot show one/ : /did not confirm/);
    }
    const nothing = await call((await session(board.copilotToken, accept)).client, "change_pool", {
      pool: "summarisers",
      reason: "nothing named",
    });
    expect(nothing.json.changed).toBe(false);
    expect((await summarisers()).revision).toBe(1);
  });

  it("changes the pool once the user confirms, showing the old and new values first", async () => {
    const { client, asked } = await session(board.copilotToken, accept);
    const changed = await call(client, "change_pool", {
      pool: "summarisers",
      min: 1,
      max: 4,
      reason: "release week",
    });
    expect(changed.isError, JSON.stringify(changed.json)).toBe(false);
    expect(changed.json).toMatchObject({ changed: true, pool: "summarisers", revision: 2 });
    expect(asked[0]).toMatch(/change the pool "summarisers" \(summarise-pr\)/);
    expect(asked[0]).toMatch(/min: 0 -> 1/);
    expect(asked[0]).toMatch(/max: 2 -> 4/);

    const detail = await summarisers();
    expect(detail.pool.scale).toMatchObject({ min: 1, max: 4 });
    const change = detail.events.find((e) => e.kind.type === "pool_changed");
    expect(change?.kind).toMatchObject({ channel: "mcp", reason: "release week" });
    expect(change?.actor).toMatchObject({ id: "gautier", worker: "gautier-copilot" });

    // A change the board refuses, after the confirm: min above max.
    const refused = await call(client, "change_pool", { pool: "summarisers", min: 5, reason: "too many" });
    expect(refused.isError).toBe(true);
    expect(refused.json.error).toMatchObject({ status: 400, rule: "pool.invalid" });
  });

  it("sends nothing when the pool changed between the form and the tick", async () => {
    const { client } = await session(board.copilotToken, accept);
    const asked: string[] = [];
    client.setRequestHandler("elicitation/create", async (request) => {
      asked.push((request.params as unknown as { message: string }).message);
      await board.call(board.adminToken, "PATCH", "/pools/summarisers", {
        changes: { scale: { idle_seconds: 60 } },
        reason: "meanwhile",
      });
      return accept();
    });
    const before = (await summarisers()).revision;
    const changed = await call(client, "change_pool", { pool: "summarisers", max: 3, reason: "the user saw it" });
    expect(asked).toHaveLength(1);
    expect(changed.isError, JSON.stringify(changed.json)).toBe(false);
    expect(changed.json.changed).toBe(false);
    expect(changed.json.reason).toMatch(/changed after the user was asked/);
    expect((await summarisers()).revision).toBe(before + 1);
  });

  it("is refused 403 for a copilot whose owner is not an admin, even when they confirm", async () => {
    const { client } = await session(dana, accept);
    const changed = await call(client, "change_pool", { pool: "summarisers", max: 1, reason: "mine" });
    expect(changed.isError).toBe(true);
    expect(changed.json.error).toMatchObject({ status: 403, rule: "policy.admin_only" });
    const unknown = await call(client, "change_pool", { pool: "nowhere", max: 1, reason: "x" });
    expect(unknown.isError).toBe(true);
  });
});
