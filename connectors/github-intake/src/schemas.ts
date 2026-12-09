// The board's JSON, as the Rust core writes it (crates/magent-core and
// crates/magent-server/src/http.rs). Only what the intake reads is checked
// closely; unknown fields are dropped, so a newer board still parses.

import { z } from "zod";

export const TaskState = z.enum([
  "blocked",
  "queued",
  "claimed",
  "in_progress",
  "awaiting_approval",
  "done",
  "cancelled",
]);
export type TaskState = z.infer<typeof TaskState>;

export const Task = z.object({
  id: z.string(),
  task_type: z.string(),
  title: z.string(),
  inputs: z.unknown(),
  parent: z.string().nullable(),
  state: TaskState,
  source: z.object({
    system: z.string(),
    external_id: z.string().optional(),
    url: z.string().optional(),
  }),
  idempotency_key: z.string().nullable(),
  version: z.number().int(),
});
export type Task = z.infer<typeof Task>;

/** One event. `kind.type` names it; the rest of `kind` is its payload. */
export const Event = z.object({
  id: z.string(),
  task_id: z.string().nullable(),
  /** Who wrote it; `kind` is human, agent, connector, pipeline or system. */
  actor: z.looseObject({ kind: z.string() }).optional(),
  kind: z.looseObject({ type: z.string() }),
});
export type Event = z.infer<typeof Event>;

/** What an accepted task command answers. */
export const CommandBody = z.object({
  task: Task.nullable(),
  events: z.array(Event),
});
export type CommandBody = z.infer<typeof CommandBody>;

/** One task type, from `GET /policies`. */
export const PolicyInfo = z.object({
  task_type: z.string(),
  autonomy: z.string(),
  intake: z.object({ github: z.object({ label: z.string() }).optional() }),
  input_schema: z.looseObject({
    properties: z.record(z.string(), z.looseObject({ type: z.unknown().optional() })).optional(),
  }),
});
export type PolicyInfo = z.infer<typeof PolicyInfo>;

/** Every error the board answers: `{"error": {"rule", "reason", "event"?}}`. */
export const ErrorBody = z.object({
  error: z.object({
    rule: z.string(),
    reason: z.string(),
    event: z.string().optional(),
  }),
});
