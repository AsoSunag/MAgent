// magent-mcp --http (week 5, day 4): the same tools over Streamable HTTP,
// with each client's copilot token in the Authorization header, against a
// real `board serve`.

import { spawnSync } from "node:child_process";

import { Client, StreamableHTTPClientTransport } from "@modelcontextprotocol/client";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import type { HttpConfig } from "../src/config.js";
import { bearer, serveHttp, type HttpServerHandle } from "../src/http.js";
import { Board, boardBinary } from "./board.js";
import { call } from "./mcp.js";

let board: Board;
let server: HttpServerHandle;
const ORIGIN = "http://localhost:6274";

function config(overrides: Partial<HttpConfig> = {}): HttpConfig {
  return {
    transport: "http",
    boardUrl: board.url,
    host: "127.0.0.1",
    port: 0,
    allowedOrigins: [ORIGIN],
    idleMs: 60 * 60_000,
    ...overrides,
  };
}

beforeAll(async () => {
  board = await Board.start();
  server = await serveHttp(config());
});

afterAll(async () => {
  await server.close();
  await board.stop();
});

/** An MCP client over Streamable HTTP, sending `token` as a bearer token. */
async function connect(token: string, url = server.url): Promise<Client> {
  const transport = new StreamableHTTPClientTransport(new URL(url), {
    requestInit: { headers: { Authorization: `Bearer ${token}` } },
  });
  const client = new Client({ name: "http-test", version: "0.0.0" });
  await client.connect(transport);
  return client;
}

async function state(id: string): Promise<string> {
  return ((await board.call(board.humanToken, "GET", `/tasks/${id}`)) as { state: string }).state;
}

const sleep = (ms: number): Promise<void> =>
  new Promise((done) => {
    setTimeout(done, ms);
  });

describe("the HTTP endpoint", () => {
  it("answers /health without a token", async () => {
    const response = await fetch(server.url.replace("/mcp", "/health"));
    expect(response.status).toBe(200);
    expect(await response.json()).toEqual({ status: "ok" });
  });

  it("refuses a request without a bearer token, and says how to send one", async () => {
    const response = await fetch(server.url, {
      method: "POST",
      headers: { "Content-Type": "application/json", Accept: "application/json, text/event-stream" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list" }),
    });
    expect(response.status).toBe(401);
    expect(response.headers.get("www-authenticate")).toMatch(/^Bearer/);
    expect(await response.text()).toMatch(/Authorization: Bearer/);
  });

  it("refuses a browser origin it was not told to allow, and serves one it was", async () => {
    const refused = await fetch(server.url, {
      method: "POST",
      headers: { Authorization: `Bearer ${board.copilotToken}`, Origin: "https://evil.example" },
      body: "{}",
    });
    expect(refused.status).toBe(403);
    const allowed = await fetch(server.url, {
      method: "POST",
      headers: { Authorization: `Bearer ${board.copilotToken}`, Origin: ORIGIN, "Content-Type": "application/json" },
      body: "{}",
    });
    expect(allowed.status).not.toBe(403);
  });

  it("answers 404 off the MCP path", async () => {
    const response = await fetch(server.url.replace("/mcp", "/other"), {
      headers: { Authorization: `Bearer ${board.copilotToken}` },
    });
    expect(response.status).toBe(404);
  });

  it.each([
    ["Bearer abc", "abc"],
    ["bearer abc ", "abc"],
    ["Bearer", undefined],
    ["Basic abc", undefined],
    ["Bearer a b", undefined],
    [undefined, undefined],
  ])("reads the token from %o", (header, token) => {
    expect(bearer(header)).toBe(token);
  });
});

describe("the tools over HTTP", () => {
  it("lists the inbox for the copilot whose token the client sends", async () => {
    const id = await board.create(board.humanToken, { task_type: "chore", title: "Read over HTTP" });
    const client = await connect(board.copilotToken);
    const inbox = await call(client, "inbox");
    expect(inbox.isError).toBe(false);
    expect((inbox.json.claim as { id: string }[]).map((t) => t.id)).toContain(id);
    await client.close();
  });

  it("refuses a token that is not a copilot's, as over stdio", async () => {
    const client = await connect(board.agentToken);
    const inbox = await call(client, "inbox");
    expect(inbox.isError).toBe(true);
    expect(inbox.json.text).toMatch(/The token must be a copilot worker's token/);
    await client.close();
  });

  it("keeps a claim, and its heartbeat, between requests and connections, through to a person's approval", async () => {
    // A 2-second lease: only the server's heartbeats keep it past that.
    const id = await board.create(board.humanToken, { task_type: "quick", title: "Hold me over HTTP" });
    const first = await connect(board.copilotToken);
    const claimed = await call(first, "claim_task", { id });
    expect(claimed.isError, JSON.stringify(claimed.json)).toBe(false);
    // No directory to leave claim.json in, and the answer says so.
    expect(JSON.stringify(claimed.json)).toMatch(/writes no claim context/);
    await first.close();

    await sleep(3_500);
    expect(await state(id)).toBe("in_progress");

    // A new connection with the same token sees the claim and submits it.
    const second = await connect(board.copilotToken);
    const claims = await call(second, "my_claims");
    expect((claims.json.claims as { task: string }[]).map((c) => c.task)).toContain(id);
    const submitted = await call(second, "submit_result", { id, result: { summary: "Done over HTTP" } });
    expect(submitted.isError, JSON.stringify(submitted.json)).toBe(false);
    expect((submitted.json.task as { state: string }).state).toBe("awaiting_approval");
    await second.close();

    // Another person approves with the CLI: the copilot's owner cannot.
    const reviewer = await board.register({ id: "ana", kind: "human", capabilities: [], owner: "ana" });
    const approve = spawnSync(boardBinary(), ["approve", id], {
      env: { ...process.env, BOARD_URL: board.url, BOARD_TOKEN: reviewer },
      encoding: "utf8",
    });
    expect(approve.status, approve.stderr).toBe(0);
    expect(await state(id)).toBe("done");
  });

  it("keeps each token's claims to itself", async () => {
    const other = await board.register({
      id: "ana-copilot",
      kind: "copilot",
      capabilities: ["chore"],
      owner: "ana",
    });
    const id = await board.create(board.humanToken, { task_type: "chore", title: "Mine, not ana's" });
    const mine = await connect(board.copilotToken);
    expect((await call(mine, "claim_task", { id })).isError).toBe(false);

    const theirs = await connect(other);
    const claims = await call(theirs, "my_claims");
    expect(claims.json.claims).toEqual([]);
    const submit = await call(theirs, "submit_result", { id, result: { summary: "Not my claim" } });
    expect(submit.isError).toBe(true);
    expect(submit.json.text).toMatch(/holds no claim on task/);

    expect((await call(mine, "release_task", { id })).isError).toBe(false);
    await mine.close();
    await theirs.close();
  });
});

describe("tokens the board does not vouch for", () => {
  it("take no place, so they cannot crowd out a copilot", async () => {
    const full = await serveHttp(config(), { maxSessions: 1 });
    try {
      for (const token of ["junk-1", "junk-2", board.agentToken]) {
        const response = await fetch(full.url, {
          method: "POST",
          headers: {
            Authorization: `Bearer ${token}`,
            "Content-Type": "application/json",
            Accept: "application/json, text/event-stream",
          },
          body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list" }),
        });
        expect(response.status).not.toBe(503);
      }
      const client = await connect(board.copilotToken, full.url);
      expect((await call(client, "inbox")).isError).toBe(false);
      await client.close();
    } finally {
      await full.close();
    }
  });
});

describe("an idle token", () => {
  it("has its heartbeats stopped, so the lease expires and the task goes back to the queue", async () => {
    const idle = await serveHttp(config({ idleMs: 200 }));
    try {
      const id = await board.create(board.humanToken, { task_type: "quick", title: "Left alone" });
      const client = await connect(board.copilotToken, idle.url);
      expect((await call(client, "claim_task", { id })).isError).toBe(false);
      await client.close();
      // The sweep runs every second; then the 2-second lease runs out.
      let now = "";
      for (let i = 0; i < 40 && now !== "queued"; i++) {
        await sleep(250);
        now = await state(id);
      }
      expect(now).toBe("queued");
    } finally {
      await idle.close();
    }
  });
});
