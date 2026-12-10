// The built server as Claude Code runs it: `node dist/main.js` over stdio,
// with BOARD_URL and BOARD_TOKEN in its environment.

import { execFileSync, spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

import { Client } from "@modelcontextprotocol/client";
import { StdioClientTransport } from "@modelcontextprotocol/client/stdio";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { Board, boardBinary } from "./board.js";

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

/** Call a tool and parse its JSON answer; a tool error fails the test. */
async function tool(client: Client, name: string, args: Record<string, unknown>): Promise<Record<string, unknown>> {
  const result = await client.callTool({ name, arguments: args });
  const text = (result.content as { text: string }[])[0]?.text ?? "";
  expect(result.isError, text).not.toBe(true);
  return JSON.parse(text) as Record<string, unknown>;
}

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

  it("claims and submits a task end to end, and a person approves it with the board CLI", async () => {
    // Claude Code starts the server in the session's directory.
    const work = await mkdtemp(join(tmpdir(), "magent-stdio-"));
    const reviewer = await board.register({ id: "ana", kind: "human", capabilities: [], owner: "ana" });
    const id = await board.create(board.humanToken, {
      task_type: "chore",
      title: "Write the changelog entry",
      inputs: { description: "One line for v1.1.0" },
    });
    const transport = new StdioClientTransport({
      command: process.execPath,
      args: [MAIN],
      env: { BOARD_URL: board.url, BOARD_TOKEN: board.copilotToken },
      cwd: work,
      stderr: "pipe",
    });
    const client = new Client({ name: "stdio-e2e", version: "0.0.0" });
    await client.connect(transport);

    const claimed = await tool(client, "claim_task", { id });
    expect(claimed.claimed).toBe(true);
    // The claim left its context where `board transcript hook` looks for it.
    const claim = JSON.parse(await readFile(join(work, ".magent", "claim.json"), "utf8")) as { task: string };
    expect(claim.task).toBe(id);
    const submitted = await tool(client, "submit_result", { id, result: { summary: "Added the MCP server" } });
    expect((submitted.task as { state: string }).state).toBe("awaiting_approval");
    expect(existsSync(join(work, ".magent", "claim.json"))).toBe(false);
    await client.close();
    await rm(work, { recursive: true, force: true });

    // A person, not the copilot's owner, approves with the CLI.
    const approve = spawnSync(boardBinary(), ["approve", id], {
      env: { ...process.env, BOARD_URL: board.url, BOARD_TOKEN: reviewer },
      encoding: "utf8",
    });
    expect(approve.status, approve.stderr).toBe(0);

    const task = (await board.call(board.humanToken, "GET", `/tasks/${id}`)) as { state: string };
    expect(task.state).toBe("done");
    const events = (await board.call(board.humanToken, "GET", `/tasks/${id}/events`)) as {
      kind: { type: string };
      actor?: { kind: string };
    }[];
    expect(events.map((e) => e.kind.type)).toEqual(
      expect.arrayContaining(["task_claimed", "task_started", "result_submitted", "result_approved"]),
    );
  });

  it("exits 2 with the usage when BOARD_URL is missing, and writes nothing to stdout", () => {
    const run = spawnSync(process.execPath, [MAIN], { env: { PATH: process.env.PATH }, encoding: "utf8" });
    expect(run.status).toBe(2);
    expect(run.stdout).toBe("");
    expect(run.stderr).toMatch(/BOARD_URL is not set/);
    expect(run.stderr).toMatch(/Usage: magent-mcp/);
  });
});
