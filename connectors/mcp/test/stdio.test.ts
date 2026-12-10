// The built server as Claude Code runs it: `node dist/main.js` over stdio,
// with BOARD_URL and BOARD_TOKEN in its environment.

import { execFileSync, spawnSync } from "node:child_process";
import { join, resolve } from "node:path";

import { Client } from "@modelcontextprotocol/client";
import { StdioClientTransport } from "@modelcontextprotocol/client/stdio";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { Board } from "./board.js";

const PACKAGE = resolve(import.meta.dirname, "..");
const MAIN = join(PACKAGE, "dist", "main.js");

let board: Board;

beforeAll(async () => {
  const tsc = join(PACKAGE, "node_modules", "typescript", "bin", "tsc");
  execFileSync(process.execPath, [tsc, "-p", "tsconfig.build.json"], { cwd: PACKAGE, stdio: "inherit" });
  board = await Board.start();
});

afterAll(async () => {
  await board.stop();
});

describe("magent-mcp over stdio", () => {
  it("lists the inbox and explains a task to an MCP client", async () => {
    const id = await board.create(board.humanToken, {
      task_type: "chore",
      title: "Update the changelog",
      inputs: { description: "Add the v1.1.0 entry" },
    });
    const transport = new StdioClientTransport({
      command: process.execPath,
      args: [MAIN],
      env: { BOARD_URL: board.url, BOARD_TOKEN: board.copilotToken },
      stderr: "pipe",
    });
    const client = new Client({ name: "stdio-test", version: "0.0.0" });
    await client.connect(transport);
    expect(client.getServerVersion()?.name).toBe("magent");

    const inbox = await client.callTool({ name: "inbox", arguments: {} });
    expect(inbox.isError).not.toBe(true);
    const text = (inbox.content as { text: string }[])[0]?.text ?? "";
    expect((JSON.parse(text) as { claim: { id: string }[] }).claim.map((t) => t.id)).toContain(id);

    const task = await client.callTool({ name: "get_task", arguments: { id } });
    expect((task.content as { text: string }[])[0]?.text).toContain("Add the v1.1.0 entry");
    await client.close();
  });

  it("exits 2 with the usage when BOARD_URL is missing, and writes nothing to stdout", () => {
    const run = spawnSync(process.execPath, [MAIN], { env: { PATH: process.env.PATH }, encoding: "utf8" });
    expect(run.status).toBe(2);
    expect(run.stdout).toBe("");
    expect(run.stderr).toMatch(/BOARD_URL is not set/);
    expect(run.stderr).toMatch(/Usage: magent-mcp/);
  });
});
