// A real `board serve` for the end-to-end tests: a temp database, the repo's
// release-notes.draft policy with a short lease (or every policy, for the
// pipeline), and two registered workers: this agent and a person.

import { execFile, spawn, type ChildProcess } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, readFile, readdir, rm, writeFile, mkdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { promisify } from "node:util";

import { Task } from "../src/schemas.js";
import { TASK_TYPE } from "../src/worker.js";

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
  agentToken = "";
  humanToken = "";

  private constructor(
    readonly url: string,
    readonly adminToken: string,
    private readonly child: ChildProcess,
    private readonly dir: string,
  ) {}

  /**
   * Serve a fresh board whose release-notes.draft leases last `leaseSeconds`
   * (or the policy's own length).
   */
  static async start(leaseSeconds?: number): Promise<Board> {
    const policy = await readFile(join(REPO, "policies", `${TASK_TYPE}.yaml`), "utf8");
    let served = policy;
    if (leaseSeconds !== undefined) {
      served = policy.replace("lease_seconds: 300", `lease_seconds: ${leaseSeconds}`);
      if (served === policy) throw new Error("the policy's lease_seconds line moved");
    }
    const board = await Board.serve({ [`${TASK_TYPE}.yaml`]: served });
    board.agentToken = await board.register({
      id: "release-notes-agent",
      kind: "agent",
      capabilities: [TASK_TYPE],
    });
    board.humanToken = await board.register({ id: "gautier", kind: "human", capabilities: [] });
    return board;
  }

  /**
   * Serve a fresh board whose release-notes.draft people may also claim, so
   * gautier may ask for a copilot on it (week 7, day 7); leases last
   * `leaseSeconds`.
   */
  static async startCopilot(leaseSeconds: number): Promise<Board> {
    const policy = await readFile(join(REPO, "policies", `${TASK_TYPE}.yaml`), "utf8");
    const served = policy
      .replace("lease_seconds: 300", `lease_seconds: ${String(leaseSeconds)}`)
      .replace(/\n {2}kinds: \[agent\] .*\n {2}workers: .*\n/, "\n  kinds: [agent, human]\n");
    if (!served.includes("kinds: [agent, human]")) throw new Error("the policy's claim block moved");
    const board = await Board.serve({ [`${TASK_TYPE}.yaml`]: served });
    board.agentToken = await board.register({
      id: "release-notes-agent",
      kind: "agent",
      capabilities: [TASK_TYPE],
    });
    board.humanToken = await board.register({ id: "gautier", kind: "human", capabilities: [TASK_TYPE] });
    return board;
  }

  /**
   * Serve a fresh board with every policy in the repo, as written, and
   * gautier registered as a person who may sign off. Register the role
   * workers with `register`.
   */
  static async startPipeline(): Promise<Board> {
    const files: Record<string, string> = {};
    for (const name of await readdir(join(REPO, "policies"))) {
      if (name.endsWith(".yaml")) files[name] = await readFile(join(REPO, "policies", name), "utf8");
    }
    const board = await Board.serve(files);
    board.humanToken = await board.register({
      id: "gautier",
      kind: "human",
      capabilities: ["sign-off"],
    });
    return board;
  }

  private static async serve(files: Record<string, string>): Promise<Board> {
    const dir = await mkdtemp(join(tmpdir(), "magent-ts-"));
    const policies = join(dir, "policies");
    await mkdir(policies);
    for (const [name, text] of Object.entries(files)) await writeFile(join(policies, name), text);

    const child = spawn(
      boardBinary(),
      [
        "serve",
        "--db",
        join(dir, "board.sqlite"),
        "--policies",
        policies,
        "--addr",
        "127.0.0.1:0",
        "--sweep-ms",
        "100",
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
      // Keep reading stderr after the start, so a full pipe never blocks it.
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
    return new Board(url, admin, child, dir);
  }

  async stop(): Promise<void> {
    const exited = new Promise((done) => this.child.once("exit", done));
    this.child.kill();
    await exited;
    await rm(this.dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }

  /** Register a worker owned by gautier, as the admin; its token. */
  async register(worker: { id: string; kind: string; capabilities: string[] }): Promise<string> {
    const body = (await this.call(this.adminToken, "POST", "/workers", {
      ...worker,
      owner: "gautier",
      version: "0.0.0",
    })) as { token: string };
    return body.token;
  }

  /** gautier creates a release-notes.draft task; its id. */
  async createTask(range: string): Promise<string> {
    const body = (await this.call(this.humanToken, "POST", "/tasks", {
      task_type: TASK_TYPE,
      title: `Release notes for ${range}`,
      inputs: { range },
      source: { system: "test" },
    })) as { task: { id: string } };
    return body.task.id;
  }

  async cancel(id: string): Promise<void> {
    await this.call(this.humanToken, "POST", `/tasks/${id}/cancel`, { reason: "not needed" });
  }

  async reject(id: string, feedback: string): Promise<void> {
    await this.call(this.humanToken, "POST", `/tasks/${id}/reject`, { feedback });
  }

  async task(id: string): Promise<Task> {
    return Task.parse(await this.call(this.humanToken, "GET", `/tasks/${id}`));
  }

  async events(id: string): Promise<{ kind: Record<string, unknown> & { type: string } }[]> {
    return (await this.call(this.humanToken, "GET", `/tasks/${id}/events`)) as {
      kind: Record<string, unknown> & { type: string };
    }[];
  }

  /**
   * Run the `board` CLI against this board with `token`; its stdout. A
   * refused command rejects with the CLI's output.
   */
  async cli(token: string, args: string[]): Promise<string> {
    const { stdout } = await promisify(execFile)(boardBinary(), args, {
      env: { ...process.env, BOARD_URL: this.url, BOARD_TOKEN: token },
      encoding: "utf8",
    });
    return stdout;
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
