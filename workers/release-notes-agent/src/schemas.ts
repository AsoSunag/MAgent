// The board's JSON, as the Rust core writes it (crates/magent-core and
// crates/magent-server/src/http.rs). Only what this worker reads is checked
// closely; unknown fields are dropped, so a newer board still parses.

import { z } from "zod";

/** An RFC 3339 time, such as `2026-12-08T09:05:00.123456789Z`. */
const Time = z.string().refine((s) => !Number.isNaN(Date.parse(s)), {
  error: "not an RFC 3339 time",
});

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

export const Actor = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("human"), id: z.string(), worker: z.string().optional() }),
  z.object({ kind: z.literal("agent"), worker: z.string(), version: z.string() }),
  z.object({ kind: z.literal("connector"), name: z.string() }),
  z.object({ kind: z.literal("pipeline"), task: z.string() }),
  z.object({ kind: z.literal("system") }),
]);
export type Actor = z.infer<typeof Actor>;

export const Task = z.object({
  id: z.string(),
  task_type: z.string(),
  title: z.string(),
  inputs: z.unknown(),
  deps: z.array(z.string()),
  parent: z.string().nullable(),
  state: TaskState,
  priority: z.number().int(),
  source: z.object({
    system: z.string(),
    external_id: z.string().optional(),
    url: z.string().optional(),
  }),
  idempotency_key: z.string().nullable(),
  created_by: Actor,
  holder: z.string().nullable(),
  version: z.number().int(),
  submission: z
    .object({ by: Actor, worker: z.string(), worker_version: z.string().optional() })
    .optional(),
  /** The latest rejection's feedback, for the next claimer. */
  feedback: z.string().optional(),
});
export type Task = z.infer<typeof Task>;

/** One event. `kind.type` names it; the rest of `kind` is its payload. */
export const Event = z.object({
  seq: z.number().int(),
  id: z.string(),
  task_id: z.string().nullable(),
  worker_id: z.string().optional(),
  version: z.number().int().nullable(),
  at: Time,
  actor: Actor,
  schema: z.number().int(),
  kind: z.looseObject({ type: z.string() }),
});
export type Event = z.infer<typeof Event>;

/** A live lease, as a claim or a heartbeat reports it. */
export const Lease = z.object({
  id: z.string(),
  task: z.string(),
  worker: z.string(),
  expires_at: Time,
  last_heartbeat: Time.nullable(),
});
export type Lease = z.infer<typeof Lease>;

/** What an accepted task command answers. */
export const CommandBody = z.object({
  task: Task.nullable(),
  events: z.array(Event),
  lease: Lease.optional(),
});
export type CommandBody = z.infer<typeof CommandBody>;

/** Every error the board answers: `{"error": {"rule", "reason", "event"?}}`. */
export const ErrorBody = z.object({
  error: z.object({
    rule: z.string(),
    reason: z.string(),
    event: z.string().optional(),
  }),
});

/** The inputs of a `release-notes.draft` task; the policy's input_schema. */
export const ReleaseNotesInputs = z.object({
  range: z.string().regex(/^v[0-9.]+\.\.v[0-9.]+$/, "range must look like v1.2..v1.3"),
});
export type ReleaseNotesInputs = z.infer<typeof ReleaseNotesInputs>;

/** The result of a `release-notes.draft` task; the policy's output_schema. */
export const ReleaseNotesResult = z.object({ markdown: z.string().min(1) });
export type ReleaseNotesResult = z.infer<typeof ReleaseNotesResult>;
