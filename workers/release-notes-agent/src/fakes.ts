// Fake models (T2.2): with MAGENT_FAKE_MODELS=1 each role answers from these
// instead of calling Claude, so CI and a Quickstart with no API key run the
// whole demo. They are the fakes `demo_run_reaches_done_with_fakes` uses.
// Every fake reports FAKE_VERSION, so `board metrics` never mixes fake
// results with real ones.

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
    const range = /^# (?:Notes de version|Release notes) (\S+)$/.exec(first)?.[1];
    if (range === undefined) return Promise.resolve(`[${request.language}] ${request.markdown}`);
    return Promise.resolve([heading(request.language, range), ...rest].join("\n"));
  }
}
