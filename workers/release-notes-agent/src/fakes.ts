// Fake models (T2.2): with MAGENT_FAKE_MODELS=1 each role answers from these
// instead of calling Claude, so CI and a Quickstart with no API key run the
// whole demo. They are the fakes `demo_run_reaches_done_with_fakes` uses.
// Every fake reports FAKE_VERSION, so `board metrics` never mixes fake
// results with real ones.

import type { Classifier, ClassifyRequest, Suggestion } from "./classifier.js";
import type { DraftRequest, Drafter } from "./drafter.js";
import type { SummaryRequest, Summariser } from "./summariser.js";
import type { TranslateRequest, Translator } from "./translator.js";
import { VERSION } from "./version.js";

/** The version every role reports in fake-model mode, such as `0.2.0+fake`. */
export const FAKE_VERSION = `${VERSION}+fake`;

/** Whether the environment asks for fake models: `MAGENT_FAKE_MODELS=1` (or `true`). */
export function fakeModelsOn(env: Record<string, string | undefined>): boolean {
  const value = env.MAGENT_FAKE_MODELS?.trim().toLowerCase();
  return value === "1" || value === "true";
}

/** The release notes' heading in a language the fakes know; English otherwise. */
function heading(language: string | undefined, range: string): string {
  return language === "fr" ? `# Notes de version ${range}` : `# Release notes ${range}`;
}

/** The line a fake adds for a reviewer's feedback: on one line, as plain text. */
function revisedLine(feedback: string): string {
  return `- Revised after review: ${feedback.replace(/\s+/g, " ").trim()}`;
}

export class FakeSummariser implements Summariser {
  readonly version = FAKE_VERSION;
  summarise({ pr, title, signal }: SummaryRequest): Promise<string> {
    signal.throwIfAborted();
    return Promise.resolve(title === undefined ? `PR ${pr} changes the board.` : `PR ${pr}: ${title}.`);
  }
}

export class FakeDrafter implements Drafter {
  readonly version = FAKE_VERSION;
  /** What each draft was asked for, for tests. */
  readonly requests: Omit<DraftRequest, "signal">[] = [];
  draft({ signal, ...request }: DraftRequest): Promise<string> {
    signal.throwIfAborted();
    this.requests.push(request);
    const lines = (request.summaries ?? []).map((s) => `- #${s.pr} ${s.summary}`);
    // A redraft after a rejection adds one line from the feedback, so the
    // review's diff shows a change, as a real model's answer would.
    if (request.feedback !== undefined) lines.push(revisedLine(request.feedback));
    return Promise.resolve([heading(request.language, request.range), "", ...lines].join("\n"));
  }
}

export class FakeTranslator implements Translator {
  readonly version = FAKE_VERSION;
  /** What each translation was asked for, for tests. */
  readonly requests: Omit<TranslateRequest, "signal">[] = [];
  translate({ signal, ...request }: TranslateRequest): Promise<string> {
    signal.throwIfAborted();
    this.requests.push(request);
    const [first = "", ...rest] = request.markdown.split("\n");
    if (request.feedback !== undefined) rest.push(revisedLine(request.feedback));
    const range = /^# (?:Notes de version|Release notes) (\S+)$/.exec(first)?.[1];
    if (range === undefined) return Promise.resolve(`[${request.language}] ${request.markdown}`);
    return Promise.resolve([heading(request.language, range), ...rest].join("\n"));
  }
}

/**
 * Keyword rules on the step's title in place of a model: enough to run
 * classify-task and its evaluation in CI. A rule picks a type only when the candidates list it;
 * anything else is an unsure `chore`.
 */
const FAKE_RULES: readonly [RegExp, string, number][] = [
  [/\btranslat/i, "translate", 0.9],
  [/\bsummar(y|ise|ize)\b.*\b(pr|pull request)s?\b|\b(pr|pull request)s?\b.*\bsummar/i, "summarise-pr", 0.85],
  [/\brelease[- ]notes?\b.*\b(run|pipeline)\b|\b(run|start)\b.*\brelease[- ]notes? (run|pipeline)\b/i, "release-notes.run", 0.8],
  [/\b(draft|write)\b.*\brelease[- ]notes?\b|\brelease[- ]notes?\b/i, "release-notes.draft", 0.75],
  [/\bsign[- ]off\b|\b(ships?|hold|held)\b/i, "sign-off", 0.8],
];

export class FakeClassifier implements Classifier {
  readonly version = FAKE_VERSION;
  suggest({ title, candidates, signal }: ClassifyRequest): Promise<Suggestion> {
    signal.throwIfAborted();
    // The title only: a description often names other things.
    for (const [pattern, type, confidence] of FAKE_RULES) {
      if (pattern.test(title) && candidates.some((c) => c.type === type)) {
        return Promise.resolve({ type, confidence, reason: `matched ${String(pattern)}` });
      }
    }
    return Promise.resolve({ type: "chore", confidence: 0.6, reason: "no rule matched" });
  }
}
