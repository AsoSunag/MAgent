// The `plan` planner (week 6, design decision 15). Like the release-notes
// planner it is code, not a model: it returns the plan's steps, as the user
// confirmed them in create_plan, as the run's plan. The board checks it
// against the type's spawn rule, which allows only `plan.step`, and creates
// every step in one transaction. Nothing here reads a step's text: it is
// copied to the step's task, where a person reads it.

import { z } from "zod";

import type { Plan, PlanStep } from "./planner.js";

export const PLAN_TYPE = "plan";
/** What every step becomes: a chore a run may create (policies/plan.step.yaml). */
export const STEP_TYPE = "plan.step";

const StepName = z.string().regex(/^[A-Za-z0-9._-]{1,64}$/);

/** The inputs of a `plan` task; the policy's input_schema. */
export const PlanInputs = z.object({
  goal: z.string().min(1),
  source: z.string().optional(),
  steps: z
    .array(
      z.object({
        step: StepName,
        title: z.string().min(1),
        description: z.string().optional(),
        deps: z.array(StepName).optional(),
        suggested_type: z.string().optional(),
        confidence: z.number().min(0).max(1).optional(),
        classify_task: z.string().optional(),
      }),
    )
    .min(1),
});
export type PlanInputs = z.infer<typeof PlanInputs>;

/** The run's plan: one `plan.step` per step, with its deps, its description and its suggestion. */
export function planSteps(inputs: PlanInputs): Plan {
  return {
    children: inputs.steps.map((s): PlanStep => {
      const stepInputs: Record<string, unknown> = { goal: inputs.goal };
      if (s.description !== undefined) stepInputs.description = s.description;
      if (s.suggested_type !== undefined) stepInputs.suggested_type = s.suggested_type;
      if (s.confidence !== undefined) stepInputs.confidence = s.confidence;
      if (s.classify_task !== undefined) stepInputs.classify_task = s.classify_task;
      return {
        step: s.step,
        type: STEP_TYPE,
        title: s.title,
        inputs: stepInputs,
        ...(s.deps === undefined || s.deps.length === 0 ? {} : { deps: s.deps }),
      };
    }),
  };
}
