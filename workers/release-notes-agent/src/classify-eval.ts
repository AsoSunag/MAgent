// Scores classify-task against hand-labelled plan steps (week 6, day 6):
// eval/classify-steps.json holds 20 steps from the week 1 to 6 plans, each
// with the type a person gave it. A step counts as right when the type it
// ends up with, after the threshold's fallback to `chore`, is its label.

import { readFileSync } from "node:fs";

import { z } from "zod";

import { type Candidate, type Classification, type Classifier, decide } from "./classifier.js";

export const LabelledSteps = z.object({
  candidates: z.array(z.object({ type: z.string().min(1), description: z.string().optional() })).min(1),
  steps: z
    .array(
      z.object({
        week: z.number().int().min(1),
        title: z.string().min(1),
        description: z.string().optional(),
        label: z.string().min(1),
      }),
    )
    .min(1),
});
export type LabelledSteps = z.infer<typeof LabelledSteps>;

/** The labelled steps, checked: every label is one of the candidates. */
export function loadSteps(path: string): LabelledSteps {
  const data = LabelledSteps.parse(JSON.parse(readFileSync(path, "utf8")));
  const types = new Set(data.candidates.map((c) => c.type));
  for (const step of data.steps) {
    if (!types.has(step.label)) throw new Error(`${step.title}: label ${step.label} is not a candidate`);
  }
  return data;
}

export interface Scored extends Classification {
  title: string;
  week: number;
  label: string;
  right: boolean;
}

export interface Report {
  version: string;
  threshold: number;
  steps: Scored[];
  /** Right after the fallback, out of all steps. */
  accuracy: number;
  /** How many suggestions fell back to chore. */
  fallbacks: number;
  /** Steps put in a wrong type other than chore: the costly mistake. */
  wrongTypes: number;
}

export async function evaluate(
  classifier: Classifier,
  data: LabelledSteps,
  threshold: number,
  signal: AbortSignal,
): Promise<Report> {
  const candidates: Candidate[] = data.candidates;
  const steps: Scored[] = [];
  for (const [i, step] of data.steps.entries()) {
    const suggestion = await classifier.suggest({
      taskId: `eval-${String(i + 1)}`,
      title: step.title,
      ...(step.description === undefined ? {} : { description: step.description }),
      candidates,
      signal,
    });
    const classified = decide(suggestion, candidates, threshold);
    steps.push({
      ...classified,
      title: step.title,
      week: step.week,
      label: step.label,
      right: classified.type === step.label,
    });
  }
  const right = steps.filter((s) => s.right).length;
  return {
    version: classifier.version ?? "unknown",
    threshold,
    steps,
    accuracy: right / steps.length,
    fallbacks: steps.filter((s) => s.type !== s.suggested).length,
    wrongTypes: steps.filter((s) => !s.right && s.type !== "chore").length,
  };
}

/** The report as a Markdown table and a summary line. */
export function formatReport(report: Report): string {
  const pct = (n: number) => `${(n * 100).toFixed(0)}%`;
  const lines = [
    `classify-task ${report.version}, threshold ${String(report.threshold)}`,
    "",
    "| Week | Step | Label | Suggested | Confidence | Result | |",
    "|---|---|---|---|---|---|---|",
  ];
  for (const s of report.steps) {
    lines.push(
      `| ${String(s.week)} | ${s.title.replaceAll("|", "\\|")} | ${s.label} | ${s.suggested} | ` +
        `${s.confidence.toFixed(2)} | ${s.type} | ${s.right ? "right" : "wrong"} |`,
    );
  }
  const right = report.steps.filter((s) => s.right).length;
  lines.push(
    "",
    `${String(right)} of ${String(report.steps.length)} right (${pct(report.accuracy)}); ` +
      `${String(report.fallbacks)} fell back to chore; ${String(report.wrongTypes)} put in a wrong type other than chore.`,
  );
  return lines.join("\n");
}
