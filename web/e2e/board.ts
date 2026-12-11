// A real `board serve` for the browser tests: a temp database, the repo's
// policies, and three workers owned by gautier: a person (human), their
// copilot and an agent. The board binary must embed the UI: build `web/`
// first, then `cargo build -p magent-cli`.

import { spawn, type ChildProcess } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

const REPO = resolve(import.meta.dirname, "../..");

/** The `board` binary: BOARD_BIN, or the workspace's debug build. */
export function boardBinary(): string {
  const fromEnv = process.env.BOARD_BIN;
  if (fromEnv) return fromEnv;
  const path = join(REPO, "target", "debug", process.platform === "win32" ? "board.exe" : "board");
  if (!existsSync(path)) {
    throw new Error(`${path} is missing: run \`npm run build\` here, then \`cargo build -p magent-cli\`, or set BOARD_BIN`);
  }
  return path;
}

export class Board {
  humanToken = "";
  copilotToken = "";
  agentToken = "";

  private constructor(
    readonly url: string,
    readonly adminToken: string,
    private readonly child: ChildProcess,
    private readonly dir: string,
  ) {}

  static async start(): Promise<Board> {
    const dir = await mkdtemp(join(tmpdir(), "magent-web-"));
    const child = spawn(
      boardBinary(),
      ["serve", "--db", join(dir, "board.sqlite"), "--policies", join(REPO, "policies"), "--addr", "127.0.0.1:0"],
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
    board.humanToken = await board.register({ id: "gautier", kind: "human", capabilities: ["chore"] });
    board.copilotToken = await board.register({ id: "gautier-copilot", kind: "copilot", capabilities: ["chore"] });
    board.agentToken = await board.register({ id: "drafter", kind: "agent", capabilities: ["release-notes.draft"] });
    return board;
  }

  async stop(): Promise<void> {
    const exited = new Promise((done) => this.child.once("exit", done));
    this.child.kill();
    await exited;
    await rm(this.dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }

  /** Register a worker owned by gautier; its token. */
  async register(worker: { id: string; kind: string; capabilities: string[] }): Promise<string> {
    const body = (await this.call(this.adminToken, "POST", "/workers", {
      owner: "gautier",
      ...worker,
      version: "0.0.0",
    })) as { token: string };
    return body.token;
  }

  /** Every task, as the admin token sees them. */
  async tasks(): Promise<{ id: string; title: string; state: string; source: { system: string } }[]> {
    return (await this.call(this.adminToken, "GET", "/tasks")) as {
      id: string;
      title: string;
      state: string;
      source: { system: string };
    }[];
  }

  async call(token: string, method: string, path: string, body?: unknown): Promise<unknown> {
    const init: RequestInit = {
      method,
      headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
    };
    if (body !== undefined) init.body = JSON.stringify(body);
    const response = await fetch(`${this.url}${path}`, init);
    const text = await response.text();
    if (!response.ok) throw new Error(`${method} ${path}: ${response.status} ${text}`);
    return text === "" ? undefined : JSON.parse(text);
  }
}
