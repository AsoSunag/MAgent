// One live poll of the real repository: opt-in, never in CI.
//
//   MAGENT_LIVE=1 npm test -- live
//
// It needs the GitHub App's settings (GITHUB_REPO, GITHUB_APP_ID and
// GITHUB_APP_PRIVATE_KEY or GITHUB_APP_PRIVATE_KEY_FILE) and the board
// binary. It reads issues only; the tasks go to a throwaway board.

import { afterAll, beforeAll, expect, it } from "vitest";

import { BoardClient } from "../src/board.js";
import { loadConfig } from "../src/config.js";
import { GitHubAppSource } from "../src/github.js";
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

it.runIf(live)("polls the repository's issues as the GitHub App", async () => {
  if (board === undefined) throw new Error("no board");
  const config = loadConfig(
    { ...process.env, BOARD_URL: board.url, BOARD_TOKEN: board.connectorToken },
    [],
    process.cwd(),
  );
  const source = new GitHubAppSource(config.repo, {
    appId: config.appId,
    privateKey: config.privateKey,
    ...(config.installationId === undefined ? {} : { installationId: config.installationId }),
  });
  const botLogin = await source.botLogin();
  expect(botLogin).toMatch(/\[bot\]$/);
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
