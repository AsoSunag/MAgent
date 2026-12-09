// The release-notes.run planner (T3.1). It is code, not a model: it lists
// the PRs merged in the run's range and returns the plan the board checks
// and turns into children. The run's free-text `description` (an issue body,
// say) is untrusted and never read here.

import { z } from "zod";

import type { MergedPr } from "./git.js";

export const RUN_TYPE = "release-notes.run";

/** The language the draft is written in; the translations start from it. */
export const DRAFT_LANGUAGE = "fr";

/** The policy's spawn.max_children. */
export const MAX_CHILDREN = 60;

/** The inputs of a `release-notes.run`; the policy's input_schema. */
export const RunInputs = z.object({
  range: z.string().regex(/^v[0-9.]+\.\.v[0-9.]+$/, "range must look like v1.2..v1.3"),
  languages: z.array(z.string().regex(/^[a-z]{2}$/)).default(["en"]),
  description: z.string().optional(),
});
export type RunInputs = z.infer<typeof RunInputs>;

/** One child of the plan; the policy's output_schema item. */
export interface PlanStep {
  step: string;
  type: string;
  title: string;
  inputs: Record<string, unknown>;
  deps?: string[];
}

export interface Plan {
  children: PlanStep[];
}

/**
 * The plan for a run: one summarise-pr per merged PR, one draft in French
 * that waits on every summary, one translate per language that waits on the
 * draft, and a sign-off that waits on every translation (or on the draft,
 * with no languages).
 */
export function planFor(inputs: RunInputs, prs: readonly MergedPr[]): Plan {
  const { range } = inputs;
  const languages = [...new Set(inputs.languages)].filter((l) => l !== DRAFT_LANGUAGE);
  const total = prs.length + 2 + languages.length;
  if (total > MAX_CHILDREN) {
    throw new Error(
      `${range} merged ${prs.length} PRs: the plan would have ${total} children, ` +
        `over the policy's ${MAX_CHILDREN}; split the range`,
    );
  }

  const summaries: PlanStep[] = prs.map((pr) => ({
    step: `pr-${pr.number}`,
    type: "summarise-pr",
    title: `Summarise #${pr.number}: ${pr.title}`.slice(0, 200),
    inputs: { pr: pr.number, title: pr.title, range },
  }));
  const draft: PlanStep = {
    step: "draft",
    type: "release-notes.draft",
    title: `Draft the release notes for ${range} in French`,
    inputs: { range, language: DRAFT_LANGUAGE },
    deps: summaries.map((s) => s.step),
  };
  const translations: PlanStep[] = languages.map((language) => ({
    step: `translate-${language}`,
    type: "translate",
    title: `Translate the ${range} notes into ${languageName(language)}`,
    inputs: { language },
    deps: [draft.step],
  }));
  const signOff: PlanStep = {
    step: "sign-off",
    type: "sign-off",
    title: `Sign off the ${range} release notes`,
    inputs: { range },
    deps: translations.length > 0 ? translations.map((t) => t.step) : [draft.step],
  };
  return { children: [...summaries, draft, ...translations, signOff] };
}

const NAMES: Record<string, string> = {
  de: "German",
  en: "English",
  es: "Spanish",
  fr: "French",
  it: "Italian",
  ja: "Japanese",
  nl: "Dutch",
  pt: "Portuguese",
};

/** A language's English name, or its code. */
export function languageName(code: string): string {
  return NAMES[code] ?? code;
}
