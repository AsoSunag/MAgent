// A real `board serve` for the MCP tests: a temp database, every policy in
// the repo, including `chore`, which people may create and claim, plus
// `quick`, a chore with a 2-second lease for the heartbeat tests, and four
// workers: gautier (human), gautier-copilot (copilot, which the MCP server
// uses), the release-notes agent and the GitHub connector.

import { spawn, type ChildProcess } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

const REPO = resolve(import.meta.dirname, "../../..");

/** A type a person, or their copilot, may create and claim: the repo's own, which the Claude quickstart works. */
/** A pool of summarise-pr agents, as a pool file holds it (week 7, design decision 19). */
const SUMMARISERS = `pool: summarisers
provider: process
worker:
  kind: agent
  owner: gautier
  capabilities: [summarise-pr]
scale:
  max: 2
`;

const CHORE = readFileSync(join(REPO, "policies", "chore.yaml"), "utf8");

/** Like a chore, with a lease short enough that only heartbeats keep it. */
const QUICK = CHORE.replace(/^type: chore$/m, "type: quick").replace(/^lease_seconds: \d+$/m, "lease_seconds: 2");
if (!QUICK.includes("type: quick") || !QUICK.includes("lease_seconds: 2\n")) {
  throw new Error("policies/chore.yaml changed shape: test/board.ts can no longer derive the quick type from it");
}

/** The `board` binary: BOARD_BIN, or the workspace's debug build. */
export function boardBinary(): string {
  const fromEnv = process.env.BOARD_BIN;
  if (fromEnv) return fromEnv;
  const exe = process.platform === "win32" ? "board.exe" : "board";
  const path = join(REPO, "target", "debug", exe);
  if (!existsSync(path)) {
    throw new Error(`${path} is missing: run \`cargo build -p magent-cli\` first, or set BOARD_BIN`);
  }
  return path;
}

export class Board {
  humanToken = "";
  copilotToken = "";
  agentToken = "";
  connectorToken = "";

  private constructor(
    readonly url: string,
    readonly adminToken: string,
    private readonly child: ChildProcess,
    private readonly dir: string,
  ) {}

  static async start(): Promise<Board> {
    const dir = await mkdtemp(join(tmpdir(), "magent-mcp-"));
    const policies = join(dir, "policies");
    await mkdir(policies);
    for (const name of await readdir(join(REPO, "policies"))) {
      if (name.endsWith(".yaml")) {
        await writeFile(join(policies, name), await readFile(join(REPO, "policies", name), "utf8"));
      }
    }
    await writeFile(join(policies, "quick.yaml"), QUICK);
    // One pool (week 7): the change_pool tool's.
    const pools = join(dir, "pools");
    await mkdir(pools);
    await writeFile(join(pools, "summarisers.yaml"), SUMMARISERS);
    const child = spawn(
      boardBinary(),
      [
        "serve",
        "--db",
        join(dir, "board.sqlite"),
        "--policies",
        policies,
        "--pools",
        pools,
        "--addr",
        "127.0.0.1:0",
        "--sweep-ms",
        "100",
        // gautier is an admin person: their copilot may create types and change rungs.
        "--admin",
        "gautier",
      ],
      { env: { ...process.env, RUST_LOG: "warn" }, stdio: ["ignore", "ignore", "pipe"] },
    );
    const { url, admin } = await new Promise<{ url: string; admin: string }>((done, fail) => {
      let admin = "";
      const timer = setTimeout(() => {
        fail(new Error("board serve did not start in 20 s"));
      }, 20_000);
      child.once("exit", (code) => {
        fail(new Error(`board serve exited with ${String(code)}`));
      });
      createInterface({ input: child.stderr }).on("line", (line) => {
        if (process.env.BOARD_LOG) console.error(`[serve] ${line}`);
        if (line.startsWith("board: admin token")) admin = line.split(" ").pop() ?? "";
        const serving = /^board: serving (\S+)/.exec(line);
        if (serving?.[1] !== undefined) {
          clearTimeout(timer);
          done({ url: serving[1], admin });
        }
      });
    });
    const board = new Board(url, admin, child, dir);
    board.humanToken = await board.register({ id: "gautier", kind: "human", capabilities: ["chore", "quick"] });
    board.copilotToken = await board.register({
      id: "gautier-copilot",
      kind: "copilot",
      capabilities: ["chore", "quick"],
    });
    board.agentToken = await board.register({
      id: "release-notes-agent",
      kind: "agent",
      capabilities: ["release-notes.draft"],
    });
    board.connectorToken = await board.register({ id: "github", kind: "connector", capabilities: [] });
    return board;
  }

  async stop(): Promise<void> {
    const exited = new Promise((done) => this.child.once("exit", done));
    this.child.kill();
    await exited;
    await rm(this.dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }

  /** Register a worker, owned by gautier unless `owner` says otherwise; its token. */
  async register(worker: { id: string; kind: string; capabilities: string[]; owner?: string }): Promise<string> {
    const body = (await this.call(this.adminToken, "POST", "/workers", {
      owner: "gautier",
      ...worker,
      version: "0.0.0",
    })) as { token: string };
    return body.token;
  }

  /** Create a task as `token`'s holder; its id. */
  async create(
    token: string,
    task: { task_type: string; title: string; inputs?: Record<string, unknown>; parent?: string },
  ): Promise<string> {
    const body = (await this.call(token, "POST", "/tasks", {
      inputs: {},
      source: { system: "test" },
      ...task,
    })) as { task: { id: string } };
    return body.task.id;
  }

  /** Claim a task as `token`'s worker; the lease id. */
  async claim(token: string, id: string): Promise<string> {
    const body = (await this.call(token, "POST", `/tasks/${id}/claim`)) as { lease: { id: string } };
    return body.lease.id;
  }

  async submit(token: string, lease: string, result: unknown): Promise<void> {
    await this.call(token, "POST", `/leases/${lease}/submit`, { result });
  }

  /** One raw API call with `token`; the parsed answer, or an error on a refusal. */
  async call(token: string, method: string, path: string, body?: unknown): Promise<unknown> {
    const init: RequestInit = { method, headers: { authorization: `Bearer ${token}` } };
    if (body !== undefined) init.body = JSON.stringify(body);
    const response = await fetch(`${this.url}${path}`, init);
    const text = await response.text();
    if (!response.ok) throw new Error(`${method} ${path}: ${response.status} ${text}`);
    return text === "" ? undefined : JSON.parse(text);
  }
}
