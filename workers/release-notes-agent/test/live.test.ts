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
import { mergedPrs } from "../src/git.js";
import { ClaudeSummariser } from "../src/summariser.js";
import { ClaudeTranslator } from "../src/translator.js";
import { BoardClient } from "../src/client.js";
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
    const drafter = new ClaudeDrafter({
      repo: clone,
      ...(process.env.RELEASE_NOTES_MODEL ? { model: process.env.RELEASE_NOTES_MODEL } : {}),
      maxBudgetUsd: 2,
    });
    const client = new BoardClient({ url: board.url, token: board.agentToken, version: drafter.version });

    const outcome = await workOne({ client, drafter, log: (line) => { console.error(line); } });

    expect(outcome).toMatchObject({ kind: "submitted", state: "awaiting_approval" });
    const submitted = (await board.events(id)).find((e) => e.kind.type === "result_submitted");
    const markdown = (submitted?.kind.result as { markdown: string }).markdown;
    console.error(`\n----- drafted by ${drafter.model} -----\n${markdown}\n-----`);
    expect(markdown).toMatch(/^# /);
  },
  15 * 60_000,
);

it.runIf(live)(
  "summarises a real PR and translates French notes with the models",
  async () => {
    const [pr] = (await mergedPrs(clone, "v0.1..v0.2")).slice(-1);
    if (pr === undefined) throw new Error("no PR merged between v0.1 and v0.2");
    const signal = new AbortController().signal;
    const summariser = new ClaudeSummariser({
      repo: clone,
      ...(process.env.SUMMARY_MODEL ? { model: process.env.SUMMARY_MODEL } : {}),
      maxBudgetUsd: 0.5,
    });
    const summary = await summariser.summarise({
      taskId: "live",
      pr: pr.number,
      title: pr.title,
      range: "v0.1..v0.2",
      signal,
    });
    console.error(`\n----- #${pr.number} by ${summariser.version} -----\n${summary}\n-----`);
    expect(summary.length).toBeGreaterThan(0);

    const translator = new ClaudeTranslator({
      ...(process.env.TRANSLATION_MODEL ? { model: process.env.TRANSLATION_MODEL } : {}),
      maxBudgetUsd: 0.5,
    });
    const english = await translator.translate({
      taskId: "live",
      markdown: "# Notes de version v0.2\n\n## Nouveautés\n\n- Les réclamations sont plus rapides (#12).",
      language: "en",
      signal,
    });
    console.error(`\n----- translated by ${translator.version} -----\n${english}\n-----`);
    expect(english).toMatch(/^# /);
    expect(english).toContain("#12");
  },
  5 * 60_000,
);
