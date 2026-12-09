// A real `board serve` for the intake tests: a temp database, every policy
// in the repo as written, and three workers: the GitHub connector, the
// planner agent and gautier.

import { spawn, type ChildProcess } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, readFile, readdir, rm, writeFile, mkdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

import { z } from "zod";

import { Task } from "../src/schemas.js";

const REPO = resolve(import.meta.dirname, "../../..");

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
  connectorToken = "";
  plannerToken = "";
  humanToken = "";

  private constructor(
    readonly url: string,
    readonly adminToken: string,
    private readonly child: ChildProcess,
    private readonly dir: string,
  ) {}

  /** Start a board with every policy in the repo, plus `extraPolicies` (file name to YAML). */
  static async start(extraPolicies: Record<string, string> = {}): Promise<Board> {
    const dir = await mkdtemp(join(tmpdir(), "magent-intake-"));
    const policies = join(dir, "policies");
    await mkdir(policies);
    for (const name of await readdir(join(REPO, "policies"))) {
      if (name.endsWith(".yaml")) {
        await writeFile(join(policies, name), await readFile(join(REPO, "policies", name), "utf8"));
      }
    }
    for (const [name, yaml] of Object.entries(extraPolicies)) {
      await writeFile(join(policies, name), yaml);
    }
    const child = spawn(
      boardBinary(),
      ["serve", "--db", join(dir, "board.sqlite"), "--policies", policies, "--addr", "127.0.0.1:0"],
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
    board.connectorToken = await board.register({ id: "github", kind: "connector", capabilities: [] });
    board.plannerToken = await board.register({
      id: "planner",
      kind: "agent",
      capabilities: ["release-notes.run"],
    });
    board.humanToken = await board.register({ id: "gautier", kind: "human", capabilities: [] });
    return board;
  }

  async stop(): Promise<void> {
    const exited = new Promise((done) => this.child.once("exit", done));
    this.child.kill();
    await exited;
    await rm(this.dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }

  async register(worker: { id: string; kind: string; capabilities: string[] }): Promise<string> {
    const body = (await this.call(this.adminToken, "POST", "/workers", {
      ...worker,
      owner: "gautier",
      version: "0.0.0",
    })) as { token: string };
    return body.token;
  }

  async tasks(): Promise<Task[]> {
    return z.array(Task).parse(await this.call(this.humanToken, "GET", "/tasks"));
  }

  async task(id: string): Promise<Task> {
    return Task.parse(await this.call(this.humanToken, "GET", `/tasks/${id}`));
  }

  async events(id: string): Promise<{ kind: Record<string, unknown> & { type: string } }[]> {
    return (await this.call(this.humanToken, "GET", `/tasks/${id}/events`)) as {
      kind: Record<string, unknown> & { type: string };
    }[];
  }

  /** The planner claims a run; its lease id. */
  async claim(id: string): Promise<string> {
    const body = (await this.call(this.plannerToken, "POST", `/tasks/${id}/claim`)) as {
      lease: { id: string };
    };
    return body.lease.id;
  }

  /** The planner submits a plan with one sign-off child; the run is applied (L4). */
  async submitPlan(lease: string): Promise<void> {
    await this.call(this.plannerToken, "POST", `/leases/${lease}/submit`, {
      result: { children: [{ step: "sign-off", type: "sign-off", title: "Sign off", inputs: {} }] },
    });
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
