// The Claude Code plugin (week 5, day 5): plugins/magent, with the MCP
// server's address and the copilot token as user options, and a skill on
// working a task. These tests read the plugin's files as Claude Code does and
// work a chore through the server config it declares.

import { readFile } from "node:fs/promises";
import { join, resolve } from "node:path";

import { Client, StreamableHTTPClientTransport } from "@modelcontextprotocol/client";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { DEFAULT_PORT } from "../src/config.js";
import { serveHttp, type HttpServerHandle } from "../src/http.js";
import { Board } from "./board.js";
import { call, connect } from "./mcp.js";

const REPO = resolve(import.meta.dirname, "../../..");
const PLUGIN = join(REPO, "plugins", "magent");

interface UserOption {
  type: string;
  sensitive?: boolean;
  required?: boolean;
  default?: unknown;
}
interface HttpServerEntry {
  type: string;
  url: string;
  headers: Record<string, string>;
}

const readJson = async <T>(path: string): Promise<T> => JSON.parse(await readFile(path, "utf8")) as T;

/** `${user_config.KEY}` replaced with the user's values, as Claude Code does for an MCP server entry. */
function substitute(value: string, options: Record<string, string>): string {
  return value.replace(/\$\{user_config\.([A-Za-z_][A-Za-z0-9_]*)\}/g, (_, key: string) => {
    const option = options[key];
    if (option === undefined) throw new Error(`no value for user_config.${key}`);
    return option;
  });
}

let board: Board;
let server: HttpServerHandle;

beforeAll(async () => {
  board = await Board.start();
  server = await serveHttp({
    transport: "http",
    boardUrl: board.url,
    host: "127.0.0.1",
    port: 0,
    allowedOrigins: [],
    idleMs: 60 * 60_000,
  });
});

afterAll(async () => {
  await server.close();
  await board.stop();
});

describe("the Claude Code plugin", () => {
  it("is listed in the repository's marketplace", async () => {
    const market = await readJson<{ name: string; plugins: { name: string; source: string }[] }>(
      join(REPO, ".claude-plugin", "marketplace.json"),
    );
    expect(market.name).toBe("magent");
    expect(market.plugins).toContainEqual(expect.objectContaining({ name: "magent", source: "./plugins/magent" }));
  });

  it("asks for the copilot token as a secret, and defaults to the Compose MCP service", async () => {
    const manifest = await readJson<{ name: string; userConfig: Record<string, UserOption> }>(
      join(PLUGIN, ".claude-plugin", "plugin.json"),
    );
    expect(manifest.name).toBe("magent");
    expect(manifest.userConfig.copilot_token).toMatchObject({ type: "string", sensitive: true, required: true });
    expect(manifest.userConfig.mcp_url?.default).toBe(`http://127.0.0.1:${DEFAULT_PORT}/mcp`);
    // compose.yaml publishes the mcp service on that port, on loopback only.
    const compose = await readFile(join(REPO, "compose.yaml"), "utf8");
    expect(compose).toContain(`"127.0.0.1:${DEFAULT_PORT}:${DEFAULT_PORT}"`);

    const { mcpServers } = await readJson<{ mcpServers: Record<string, HttpServerEntry> }>(join(PLUGIN, ".mcp.json"));
    expect(Object.keys(mcpServers)).toEqual(["magent"]);
    expect(mcpServers.magent).toEqual({
      type: "http",
      url: "${user_config.mcp_url}",
      headers: { Authorization: "Bearer ${user_config.copilot_token}" },
    });
  });

  it("names in its skill only tools the server offers, and every step of working a task", async () => {
    const skill = await readFile(join(PLUGIN, "skills", "work-a-task", "SKILL.md"), "utf8");
    expect(skill).toMatch(/^---\nname: work-a-task\ndescription: .+\n---\n/);
    const client = await connect(board.url, board.copilotToken);
    const offered = new Set((await client.listTools()).tools.map((t) => t.name));
    await client.close();
    // Backticked names that look like a tool: snake_case ending in a tool noun, or the one-word tools.
    const named = [...skill.matchAll(/`([a-z]+(?:_[a-z]+)*)`/g)]
      .map((m) => m[1] as string)
      .filter((name) => /_(task|tasks|types|result|claims|tree)$/.test(name) || ["inbox", "comment"].includes(name));
    for (const name of named) expect(offered, `the skill names ${name}`).toContain(name);
    for (const step of ["inbox", "get_task", "task_types", "claim_task", "submit_result", "release_task", "comment"]) {
      expect(named, `the skill should say when to use ${step}`).toContain(step);
    }
  });

  it("works a chore through the server entry it declares, up to a person's approval", async () => {
    const { mcpServers } = await readJson<{ mcpServers: Record<string, HttpServerEntry> }>(join(PLUGIN, ".mcp.json"));
    const entry = mcpServers.magent as HttpServerEntry;
    const options = { mcp_url: server.url, copilot_token: board.copilotToken };
    const headers = Object.fromEntries(Object.entries(entry.headers).map(([k, v]) => [k, substitute(v, options)]));
    const transport = new StreamableHTTPClientTransport(new URL(substitute(entry.url, options)), {
      requestInit: { headers },
    });
    const client = new Client({ name: "claude-code", version: "0.0.0" });
    await client.connect(transport);

    // As the quickstart does: the user asks Claude to create a chore, then to work it.
    const created = await call(client, "create_task", {
      task_type: "chore",
      title: "Write hello.txt",
      inputs: { description: "Create hello.txt with one line: hello from Claude" },
    });
    expect(created.isError, JSON.stringify(created.json)).toBe(false);
    const id = (created.json.task as { id: string }).id;
    const claimed = await call(client, "claim_task", { task_type: "chore" });
    expect(claimed.json).toMatchObject({ claimed: true, task: { id } });
    const submitted = await call(client, "submit_result", {
      id,
      result: { summary: "Created hello.txt with the line asked for." },
    });
    expect(submitted.isError, JSON.stringify(submitted.json)).toBe(false);
    expect(submitted.json).toMatchObject({ task: { id, state: "awaiting_approval" } });
    await client.close();

    // The user cannot approve their copilot's result; another person can.
    await expect(board.call(board.humanToken, "POST", `/tasks/${id}/approve`, {})).rejects.toThrow(/403/);
    const ana = await board.register({ id: "ana", kind: "human", capabilities: [], owner: "ana" });
    await board.call(ana, "POST", `/tasks/${id}/approve`, {});
    expect(((await board.call(ana, "GET", `/tasks/${id}`)) as { state: string }).state).toBe("done");
  });
});
