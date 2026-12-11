// Week 6, design decision 15: a plan made with Claude becomes a run on the
// board. `create_plan` takes the plan's goal, its source and its steps, asks
// `classify-task` which type each step looks like, shows the user the steps
// with those suggestions in a form, and creates one `plan` task only once
// they tick the box. A worker's `plan` role (release-notes-agent --role
// plan) then returns the steps as the run's plan, and the board checks it
// against the type's spawn rule, which allows only `plan.step`, a chore a
// run may create: every step waits for a person, whatever was suggested.

import { createHash } from "node:crypto";
import { setTimeout as sleep } from "node:timers/promises";

import {
  inputRequired,
  inputResponse,
  type InputRequiredResult,
  type ServerContext,
} from "@modelcontextprotocol/server";
import { z } from "zod";

import { BoardError, type BoardClient } from "./board.js";
import { attr, executeTool, type OpenSpan, type Tracing } from "./otel.js";
import { stateCodec } from "./request-state.js";

/** The pipeline type a plan becomes (policies/plan.yaml). */
export const PLAN_TYPE = "plan";
/** The type that suggests what a step is (policies/classify-task.yaml). */
export const CLASSIFY_TYPE = "classify-task";
/** What every step becomes on the board today: a chore a run may create (policies/plan.step.yaml). */
export const STEP_TYPE = "plan.step";
/** What classify-task answers when it is unsure. */
const FALLBACK_TYPE = "chore";
/** The plan policy's spawn.max_children. */
export const MAX_STEPS = 40;
/** How long `create_plan` waits for the classifier, by default. */
export const DEFAULT_CLASSIFY_WAIT_MS = 20_000;
const POLL_MS = 500;

const STEP_NAME = /^[A-Za-z0-9._-]{1,64}$/;

export const PlanArgs = z.object({
  goal: z.string().trim().min(1).max(500).describe("What the plan is for, in a sentence"),
  source: z
    .string()
    .trim()
    .min(1)
    .max(2000)
    .optional()
    .describe("A link to where the plan was made: a Claude doc, an artifact or an issue"),
  steps: z
    .array(
      z.object({
        step: z
          .string()
          .regex(STEP_NAME)
          .optional()
          .describe("A short name other steps use in deps (letters, digits, '.', '_', '-'); step-1, step-2… if left out"),
        title: z.string().trim().min(1).max(200).describe("What to do, as a task title"),
        description: z.string().trim().min(1).max(4000).optional().describe("More detail for whoever does it"),
        deps: z.array(z.string().regex(STEP_NAME)).optional().describe("The steps that must be done first"),
      }),
    )
    .min(1)
    .max(MAX_STEPS)
    .describe("The plan's steps, in order"),
  suggest: z
    .boolean()
    .default(true)
    .describe("Ask classify-task for a suggested type per step (true by default)"),
});
export type PlanArgs = z.infer<typeof PlanArgs>;

/** One step as the `plan` task's inputs hold it (policies/plan.yaml). */
export interface PlanStep {
  step: string;
  title: string;
  description?: string;
  deps?: string[];
  /** What classify-task answered: the type after its threshold, or chore. */
  suggested_type?: string;
  confidence?: number;
  /** The classify-task that answered, for a person to approve or reject. */
  classify_task?: string;
}

/** A classify-task's answer, as its output schema holds it. */
const Classification = z.looseObject({
  type: z.string(),
  suggested: z.string(),
  confidence: z.number(),
});

interface Suggestion {
  type: string;
  suggested: string;
  confidence: number;
  task: string;
}

/**
 * What the confirm form showed, carried to the confirm round in the signed
 * request state: the plan it was about, the suggestions, the classify-tasks
 * asked, and the first round's span, so both rounds are one trace.
 */
interface Shown {
  key: string;
  suggestions: Record<string, Suggestion>;
  asked: string[];
  traceparent?: string;
}

/** Signs the request state, which comes back through the client (request-state.ts). */
const SHOWN = stateCodec<Shown>();

/** The elicitation key for the plan's confirm form. */
export const CONFIRM_PLAN = "confirm_plan";

/** The steps with their names filled in, checked: unique names, and deps on other steps of the plan. */
export function namedSteps(args: PlanArgs): PlanStep[] {
  const steps = args.steps.map((s, i) => ({
    step: s.step ?? `step-${String(i + 1)}`,
    title: s.title,
    ...(s.description === undefined ? {} : { description: s.description }),
    ...(s.deps === undefined || s.deps.length === 0 ? {} : { deps: [...new Set(s.deps)] }),
  }));
  const names = new Set<string>();
  for (const s of steps) {
    if (names.has(s.step)) throw new PlanError(`Two steps are named ${s.step}; give each a unique name.`);
    names.add(s.step);
  }
  for (const s of steps) {
    for (const dep of s.deps ?? []) {
      if (dep === s.step) throw new PlanError(`Step ${s.step} waits on itself.`);
      if (!names.has(dep)) throw new PlanError(`Step ${s.step} waits on ${dep}, which is not a step of the plan.`);
    }
  }
  return steps;
}

/** A plan this tool refuses before asking anyone: Claude fixes it and calls again. */
export class PlanError extends Error {
  override readonly name = "PlanError";
}

/**
 * The plan's idempotency key: a hash of the goal, the source and the steps,
 * so the same plan sent twice (a retry, or the confirm round) is one run.
 */
export function planKey(args: PlanArgs, steps: readonly PlanStep[]): string {
  const hash = createHash("sha256")
    .update(JSON.stringify({ goal: args.goal, source: args.source ?? null, steps }))
    .digest("hex");
  return `plan:${hash.slice(0, 32)}`;
}

export interface PlanToolOptions {
  board: BoardClient;
  tracing: Tracing;
  /** Whether this request's client can show the user a form. */
  canAskUser: (ctx: ServerContext) => boolean;
  /** How long to wait for the classifier's answers. */
  classifyWaitMs: number;
  log: (line: string) => void;
}

const NOT_SENT_NO_FORM =
  "Nothing was created: a plan becomes tasks only once the user confirms its steps in a form, and this " +
  "client cannot show one. They can create the tasks themselves with create_task or on the board's web UI.";
const NOT_SENT_UNMATCHED =
  "Nothing was created: the confirm did not come back with the plan it answers. Ask the user again.";

/** create_plan's handler: the confirm form on the first round, the plan task on the second. */
export async function createPlan(
  args: PlanArgs,
  ctx: ServerContext,
  options: PlanToolOptions,
): Promise<Record<string, unknown> | InputRequiredResult> {
  const { board, tracing } = options;
  const steps = namedSteps(args);
  const key = planKey(args, steps);
  const answer = inputResponse(ctx.mcpReq.inputResponses, CONFIRM_PLAN);

  if (answer.kind === "missing") {
    if (!options.canAskUser(ctx)) return { created: false, reason: NOT_SENT_NO_FORM };
    // The first round: the trace of the whole plan starts here.
    const span = executeTool(tracing, "create_plan", { attributes: { [attr.STEPS]: steps.length } });
    try {
      const { suggestions, asked } = args.suggest
        ? await suggest(board, steps, key, span, options)
        : { suggestions: {}, asked: [] };
      const shown: Shown = {
        key,
        suggestions,
        asked,
        ...(span.traceparent === undefined ? {} : { traceparent: span.traceparent }),
      };
      span.end("asked");
      return confirmPlanForm(formMessage(args, steps, suggestions, asked.length), await SHOWN.mint(shown));
    } catch (error) {
      span.end("refused", error instanceof BoardError ? { rule: error.rule } : {});
      throw error;
    }
  }

  const shown = ctx.mcpReq.requestState<Shown>();
  if (shown?.key !== key) return { created: false, reason: NOT_SENT_UNMATCHED };
  // The confirm round: a child of the first round's span.
  const span = executeTool(tracing, "create_plan", {
    parent: shown.traceparent,
    attributes: { [attr.STEPS]: steps.length },
  });
  const ticked = answer.kind === "elicit" && answer.action === "accept" && answer.content?.confirm === true;
  if (!ticked) {
    // Nothing of the plan is created, and the questions asked about it go too.
    const cancelled = await cancelQuietly(board, shown.asked, options.log);
    span.end("declined");
    return {
      created: false,
      reason:
        "The user did not confirm the plan, so no task was created." +
        (cancelled > 0 ? ` The ${String(cancelled)} classify-task question(s) asked about its steps were cancelled.` : ""),
    };
  }
  const withSuggestions = steps.map((s) => {
    const found = shown.suggestions[s.step];
    if (found === undefined) return s;
    return { ...s, suggested_type: found.type, confidence: found.confidence, classify_task: found.task };
  });
  try {
    const body = await board.createTask(
      {
        task_type: PLAN_TYPE,
        title: `Plan: ${args.goal}`.slice(0, 200),
        inputs: {
          goal: args.goal,
          ...(args.source === undefined ? {} : { source: args.source }),
          steps: withSuggestions,
        },
        idempotency_key: key,
      },
      span.traceparent,
    );
    if (body.task === null) throw new BoardError(200, "unexpected_answer", "the board answered a create without the task");
    span.set({ [attr.TASK_ID]: body.task.id, [attr.TASK_TYPE]: PLAN_TYPE });
    span.end("accepted");
    return {
      created: body.events.length > 0,
      run: body.task.id,
      state: body.task.state,
      steps: withSuggestions.map((s) => ({
        step: s.step,
        title: s.title,
        type: STEP_TYPE,
        ...(s.suggested_type === undefined ? {} : { suggested_type: s.suggested_type, confidence: s.confidence }),
      })),
      note:
        `The run ${body.task.id} is queued. A worker with the plan role turns its ${String(steps.length)} step(s) ` +
        "into chores on the board (run_tree shows them); each result waits for a person.",
    };
  } catch (error) {
    span.end("refused", error instanceof BoardError ? { rule: error.rule } : {});
    throw error;
  }
}

/**
 * Ask classify-task about each step, as the user's copilot, and wait up to
 * `classifyWaitMs` for the classifier's answers. Nothing is asked when the
 * board has no classify-task type or the user may not create one; a step
 * with no answer in time has no suggestion. Each question's key comes from
 * the plan's, so a retry asks nothing twice.
 */
async function suggest(
  board: BoardClient,
  steps: readonly PlanStep[],
  key: string,
  span: OpenSpan,
  options: PlanToolOptions,
): Promise<{ suggestions: Record<string, Suggestion>; asked: string[] }> {
  const policies = await board.policies();
  const classify = policies.find((p) => p.task_type === CLASSIFY_TYPE);
  if (classify === undefined || classify.can_create === false) return { suggestions: {}, asked: [] };
  const candidates = policies
    .filter((p) => p.task_type !== CLASSIFY_TYPE && p.task_type !== PLAN_TYPE && p.task_type !== STEP_TYPE)
    .map((p) => ({
      type: p.task_type,
      ...(typeof p.description === "string" ? { description: p.description } : {}),
    }));
  const asked = new Map<string, string>();
  for (const s of steps) {
    const body = await board.createTask(
      {
        task_type: CLASSIFY_TYPE,
        title: `Classify: ${s.title}`.slice(0, 200),
        inputs: {
          title: s.title,
          ...(s.description === undefined ? {} : { description: s.description }),
          candidates,
        },
        idempotency_key: `${key}:classify:${s.step}`,
      },
      span.traceparent,
    );
    if (body.task !== null) asked.set(s.step, body.task.id);
  }

  const suggestions: Record<string, Suggestion> = {};
  const deadline = Date.now() + options.classifyWaitMs;
  const pending = new Map(asked);
  while (pending.size > 0) {
    for (const [step, task] of [...pending]) {
      const found = await answerOf(board, task);
      if (found === "never") pending.delete(step);
      else if (found !== undefined) {
        suggestions[step] = { ...found, task };
        pending.delete(step);
      }
    }
    if (pending.size === 0 || Date.now() >= deadline) break;
    await sleep(POLL_MS);
  }
  return { suggestions, asked: [...asked.values()] };
}

/** A classify-task's answer once submitted; `never` if it ended without one; `undefined` while it waits. */
async function answerOf(
  board: BoardClient,
  task: string,
): Promise<Omit<Suggestion, "task"> | "never" | undefined> {
  const current = await board.task(task);
  if (current.state === "cancelled") return "never";
  if (current.state !== "awaiting_approval" && current.state !== "done") return undefined;
  const events = await board.events(task);
  const submitted = events.filter((e) => e.kind.type === "result_submitted").at(-1);
  const parsed = Classification.safeParse((submitted?.kind as { result?: unknown } | undefined)?.result);
  if (!parsed.success) return "never";
  return { type: parsed.data.type, suggested: parsed.data.suggested, confidence: parsed.data.confidence };
}

async function cancelQuietly(board: BoardClient, tasks: readonly string[], log: (line: string) => void): Promise<number> {
  let cancelled = 0;
  for (const task of tasks) {
    try {
      const body = await board.cancelTask(task, { reason: "the user declined the plan this step was part of" });
      if (body.events.length > 0) cancelled++;
    } catch (error) {
      // Already answered and approved, say: it stays as it is.
      log(`could not cancel ${task}: ${error instanceof Error ? error.message : String(error)}`);
    }
  }
  return cancelled;
}

function formMessage(
  args: PlanArgs,
  steps: readonly PlanStep[],
  suggestions: Record<string, Suggestion>,
  asked: number,
): string {
  const lines = [
    `Claude wants to create a run of ${String(steps.length)} task(s) on the board for: ${args.goal}`,
    ...(args.source === undefined ? [] : [`From: ${args.source}`]),
    "Each step becomes a chore on the board (plan.step): you or another person does it, and another person " +
      "approves each result.",
    "",
  ];
  steps.forEach((s, i) => {
    const found = suggestions[s.step];
    const hint =
      found === undefined
        ? ""
        : found.type === FALLBACK_TYPE && found.suggested !== FALLBACK_TYPE
          ? ` [suggested: chore; ${found.suggested} at ${pct(found.confidence)} was under the threshold]`
          : ` [suggested: ${found.type}, ${pct(found.confidence)}]`;
    const after = s.deps === undefined ? "" : ` (after ${s.deps.join(", ")})`;
    lines.push(`${String(i + 1)}. ${s.step}: ${s.title}${hint}${after}`);
  });
  if (asked > 0) {
    const answered = Object.keys(suggestions).length;
    lines.push(
      "",
      `Suggestions come from classify-task (${String(answered)} of ${String(asked)} answered in time). ` +
        "They wait in the inbox for a person to approve; if you decline the plan, they are cancelled.",
    );
  }
  return lines.join("\n");
}

function pct(n: number): string {
  return `${String(Math.round(n * 100))}%`;
}

/** The form asking the user to confirm the plan's steps; nothing is ticked. */
function confirmPlanForm(message: string, requestState: string): InputRequiredResult {
  return inputRequired({
    requestState,
    inputRequests: {
      [CONFIRM_PLAN]: inputRequired.elicit({
        message,
        requestedSchema: {
          type: "object",
          properties: {
            confirm: {
              type: "boolean",
              title: "Create these tasks",
              description: "Tick to create the run on the board. Leave it, decline or cancel, and nothing is created.",
              default: false,
            },
          },
          required: ["confirm"],
        },
      }),
    },
  });
}
