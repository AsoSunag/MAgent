#!/usr/bin/env node
// npm run eval:classify: score classify-task against the 20 hand-labelled
// plan steps in eval/classify-steps.json and print a table. With Claude
// (ANTHROPIC_API_KEY or a signed-in Claude Code), or with the fake rules
// when MAGENT_FAKE_MODELS=1. CLASSIFY_MODEL and MAGENT_CLASSIFY_THRESHOLD
// work as for the worker. --min-accuracy N exits 1 below N (0 to 1).

import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { evaluate, formatReport, loadSteps } from "./classify-eval.js";
import { ClaudeClassifier, DEFAULT_THRESHOLD } from "./classifier.js";
import { FakeClassifier, fakeModelsOn } from "./fakes.js";

const STEPS = join(dirname(fileURLToPath(import.meta.url)), "..", "eval", "classify-steps.json");

async function main(): Promise<number> {
  const argv = process.argv.slice(2);
  const at = argv.indexOf("--min-accuracy");
  const min = at >= 0 ? Number(argv[at + 1]) : 0;
  if (!Number.isFinite(min) || min < 0 || min > 1) {
    console.error("eval-classify: --min-accuracy takes a number from 0 to 1");
    return 2;
  }
  const raw = process.env.MAGENT_CLASSIFY_THRESHOLD?.trim();
  const threshold = raw ? Number(raw) : DEFAULT_THRESHOLD;
  if (!Number.isFinite(threshold) || threshold < 0 || threshold > 1) {
    console.error("eval-classify: MAGENT_CLASSIFY_THRESHOLD must be a number from 0 to 1");
    return 2;
  }
  const model = process.env.CLASSIFY_MODEL?.trim();
  const classifier = fakeModelsOn(process.env)
    ? new FakeClassifier()
    : new ClaudeClassifier(model ? { model } : {});
  const report = await evaluate(classifier, loadSteps(STEPS), threshold, new AbortController().signal);
  console.log(formatReport(report));
  return report.accuracy < min ? 1 : 0;
}

process.exitCode = await main();
