// One live poll of the real repository: opt-in, never in CI.
//
//   MAGENT_LIVE=1 npm test -- live
//
// It needs GITHUB_REPO and a way in (GITHUB_TOKEN, or GITHUB_APP_ID and
// GITHUB_APP_PRIVATE_KEY or GITHUB_APP_PRIVATE_KEY_FILE) and the board
// binary. It reads issues only; the tasks go to a throwaway board, and the
// write-back is not run.

import { afterAll, beforeAll, expect, it } from "vitest";

import { BoardClient } from "../src/board.js";
import { loadConfig } from "../src/config.js";
import { GitHubRepo } from "../src/github.js";
import { Intake } from "../src/intake.js";
import { MemoryCursor, Poller } from "../src/poller.js";
import { Board } from "./board.js";

const live = process.env.MAGENT_LIVE === "1";
let board: Board | undefined;

beforeAll(async () => {
  if (live) board = await Board.start();
});

afterAll(async () => {
  await board?.stop();
});

it.runIf(live)("polls the repository's issues", async () => {
  if (board === undefined) throw new Error("no board");
  const config = loadConfig(
    { ...process.env, BOARD_URL: board.url, BOARD_TOKEN: board.connectorToken },
    [],
    process.cwd(),
  );
  const source = new GitHubRepo(config.repo, { auth: config.auth });
  const botLogin = await source.botLogin();
  if (config.auth.kind === "app") expect(botLogin).toMatch(/\[bot\]$/);
  else expect(botLogin).toBeNull();
  const client = new BoardClient({ url: board.url, token: board.connectorToken });
  const intake = new Intake({ board: client, repo: config.repo, botLogin, log: console.error });
  const cursor = new MemoryCursor();
  const { handled } = await new Poller(source, intake, cursor).pollOnce();
  console.error(`live poll: ${handled.length} issue(s), cursor ${cursor.since ?? "unset"}`);
  // A second poll creates nothing new.
  const before = (await board.tasks()).length;
  await new Poller(source, intake, cursor).pollOnce();
  expect((await board.tasks()).length).toBe(before);
});
