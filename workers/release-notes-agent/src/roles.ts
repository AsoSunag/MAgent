// The four demo roles (D11): each claims one task type and turns a claimed
// task into the result its policy's output_schema asks for. The worker loop
// in worker.ts is the same for all of them; only `perform` differs. Each
// role runs as its own registered worker, with its own token and version.

import { CLASSIFY_TYPE, type Classifier, decide, DEFAULT_THRESHOLD } from "./classifier.js";
import type { Drafter, PrSummary } from "./drafter.js";
import { mergedPrs, type MergedPr } from "./git.js";
import { PLAN_TYPE, PlanInputs, planSteps } from "./plan.js";
import { planFor, RUN_TYPE, RunInputs } from "./planner.js";
import {
  ClassifyInputs,
  type DepResult,
  ReleaseNotesInputs,
  ReleaseNotesResult,
  SummaryInputs,
  SummaryResult,
  type Task,
  TranslateInputs,
} from "./schemas.js";
import { SUMMARY_TYPE, type Summariser } from "./summariser.js";
import { TRANSLATE_TYPE, type Translator } from "./translator.js";
import { VERSION } from "./version.js";

export const DRAFT_TYPE = "release-notes.draft";

/** A claimed task, what its deps produced, and the signal that ends the work. */
export interface Job {
  task: Task;
  depResults: DepResult[];
  /** Aborted when the lease is lost or the worker told to stop. */
  signal: AbortSignal;
}

export interface Role {
  /** The task type this role claims. */
  readonly taskType: string;
  /** The version the worker reports with every claim and heartbeat. */
  readonly version: string;
  /** The task's result, to submit. */
  perform(job: Job): Promise<unknown>;
}

export const ROLE_NAMES = ["planner", "summariser", "drafter", "translator", "classifier", "plan"] as const;
export type RoleName = (typeof ROLE_NAMES)[number];

/** T3.1: plans a release-notes.run from the PRs merged in its range. Code, so L4. */
export function plannerRole(
  repo: string,
  listMerged: (repo: string, range: string, signal: AbortSignal) => Promise<MergedPr[]> = mergedPrs,
  version: string = VERSION,
): Role {
  return {
    taskType: RUN_TYPE,
    version,
    async perform({ task, signal }) {
      const inputs = RunInputs.parse(task.inputs);
      return planFor(inputs, await listMerged(repo, inputs.range, signal));
    },
  };
}

/** Week 6: a plan made with Claude, as a run of plan.step tasks. Code, so L4. */
export function planRole(version: string = VERSION): Role {
  return {
    taskType: PLAN_TYPE,
    version,
    perform({ task }) {
      // Parsed inside the promise, so bad inputs fail the work, not the call.
      return Promise.resolve().then(() => planSteps(PlanInputs.parse(task.inputs)));
    },
  };
}

/** T3.2: one summary per merged PR (L4). */
export function summariserRole(summariser: Summariser): Role {
  return {
    taskType: SUMMARY_TYPE,
    version: summariser.version ?? VERSION,
    async perform({ task, signal }) {
      const inputs = SummaryInputs.parse(task.inputs);
      const summary = await summariser.summarise({
        taskId: task.id,
        pr: inputs.pr,
        ...(inputs.title === undefined ? {} : { title: inputs.title }),
        range: inputs.range,
        signal,
      });
      const result: SummaryResult = {
        summary,
        pr: inputs.pr,
        ...(inputs.title === undefined ? {} : { title: inputs.title }),
      };
      return result;
    },
  };
}

/**
 * T3.3: the release notes (L2). In a run, the draft deps on every summary
 * and is built from them; created on its own, with no deps, the drafter
 * reads the range's history itself, as in week 2.
 */
export function drafterRole(drafter: Drafter): Role {
  return {
    taskType: DRAFT_TYPE,
    version: drafter.version ?? VERSION,
    async perform({ task, depResults, signal }) {
      const inputs = ReleaseNotesInputs.parse(task.inputs);
      const summaries = task.deps.length > 0 ? summariesOf(depResults) : undefined;
      const markdown = await drafter.draft({
        taskId: task.id,
        title: task.title,
        range: inputs.range,
        ...(inputs.language === undefined ? {} : { language: inputs.language }),
        ...(summaries === undefined ? {} : { summaries }),
        ...(task.feedback === undefined ? {} : { feedback: task.feedback }),
        signal,
      });
      return { markdown };
    },
  };
}

/** T3.2: the draft in one language (L3). */
export function translatorRole(translator: Translator): Role {
  return {
    taskType: TRANSLATE_TYPE,
    version: translator.version ?? VERSION,
    async perform({ task, depResults, signal }) {
      const inputs = TranslateInputs.parse(task.inputs);
      const draft = depResults.find((d) => d.task_type === DRAFT_TYPE);
      if (draft === undefined) throw new Error(`${task.id} has no release-notes.draft dep`);
      const { markdown } = ReleaseNotesResult.parse(draft.result);
      const translated = await translator.translate({
        taskId: task.id,
        markdown,
        language: inputs.language,
        ...(task.feedback === undefined ? {} : { feedback: task.feedback }),
        signal,
      });
      return { markdown: translated };
    },
  };
}

/**
 * classify-task (L2): the type a plan step should be, or `chore` when the
 * model is unsure (design decision 16). A person approves each result.
 */
export function classifierRole(classifier: Classifier, threshold: number = DEFAULT_THRESHOLD): Role {
  return {
    taskType: CLASSIFY_TYPE,
    version: classifier.version ?? VERSION,
    async perform({ task, signal }) {
      const inputs = ClassifyInputs.parse(task.inputs);
      const suggestion = await classifier.suggest({
        taskId: task.id,
        title: inputs.title,
        ...(inputs.description === undefined ? {} : { description: inputs.description }),
        candidates: inputs.candidates,
        signal,
      });
      return decide(suggestion, inputs.candidates, threshold);
    },
  };
}

/**
 * The summaries among a draft's dep results, in dep order. A summary that
 * does not carry its PR number takes it from the step name (`pr-17`). A dep
 * with no result is an error: the board unblocks the draft only once every
 * dep is done.
 */
export function summariesOf(depResults: readonly DepResult[]): PrSummary[] {
  return depResults
    .filter((d) => d.task_type === SUMMARY_TYPE)
    .map((d) => {
      const parsed = SummaryResult.safeParse(d.result);
      if (!parsed.success) throw new Error(`summary ${d.task} has no usable result`);
      const { summary, title } = parsed.data;
      const pr = parsed.data.pr ?? Number(/^pr-([0-9]+)$/.exec(d.step ?? "")?.[1]);
      if (!Number.isInteger(pr) || pr < 1) throw new Error(`summary ${d.task} names no PR`);
      return { pr, summary, ...(title === undefined ? {} : { title }) };
    });
}
