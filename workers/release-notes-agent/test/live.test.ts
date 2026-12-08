// One live run with a real model: opt-in, never in CI. It costs money.
//
//   MAGENT_LIVE=1 npm test -- live
//
// It needs Claude credentials the Agent SDK can use (ANTHROPIC_API_KEY, or a
// Claude Code sign-in) and the board binary. It drafts the notes for this
// repository's own history, in a throwaway clone tagged v0.1 and v0.2.

import { execFileSync } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

import { afterAll, beforeAll, expect, it } from "vitest";

import { ClaudeDrafter } from "../src/claude-drafter.js";
import { BoardClient } from "../src/client.js";
import { VERSION } from "../src/version.js";
import { workOne } from "../src/worker.js";
import { Board } from "./board.js";

const live = process.env.MAGENT_LIVE === "1";
const REPO = resolve(import.meta.dirname, "../../..");

let board: Board;
let clone: string;

beforeAll(async () => {
  if (!live) return;
  clone = await mkdtemp(join(tmpdir(), "magent-live-"));
  const git = (...args: string[]) =>
    execFileSync("git", args, { cwd: clone, encoding: "utf8" }).trim();
  execFileSync("git", ["clone", "--quiet", "--no-hardlinks", REPO, clone]);
  // v0.1 is the end of week 1 (the merge of the CLI day), v0.2 is HEAD.
  const week1 = git("log", "--format=%H", "-1", "--grep=week1/d6-cli-e2e");
  git("tag", "v0.1", week1 || "HEAD~5");
  git("tag", "v0.2", "HEAD");
  board = await Board.start();
});

afterAll(async () => {
  if (!live) return;
  await board.stop();
  await rm(clone, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
});

it.runIf(live)(
  "drafts real release notes with the model",
  async () => {
    const id = await board.createTask("v0.1..v0.2");
    const client = new BoardClient({ url: board.url, token: board.agentToken, version: VERSION });
    const drafter = new ClaudeDrafter({
      repo: clone,
      ...(process.env.RELEASE_NOTES_MODEL ? { model: process.env.RELEASE_NOTES_MODEL } : {}),
      maxBudgetUsd: 2,
    });

    const outcome = await workOne({ client, drafter, log: (line) => { console.error(line); } });

    expect(outcome).toMatchObject({ kind: "submitted", state: "awaiting_approval" });
    const submitted = (await board.events(id)).find((e) => e.kind.type === "result_submitted");
    const markdown = (submitted?.kind.result as { markdown: string }).markdown;
    console.error(`\n----- drafted by ${drafter.model} -----\n${markdown}\n-----`);
    expect(markdown).toMatch(/^# /);
  },
  15 * 60_000,
);
