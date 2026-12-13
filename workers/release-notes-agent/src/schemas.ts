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
  /**
   * A person's copilot request (week 7, day 7): the person, when they asked,
   * and the worker that took it, once one has.
   */
  copilot: z.object({ person: z.string(), requested_at: Time, worker: z.string().optional() }).optional(),
});
export type Task = z.infer<typeof Task>;

/** One message of a copilot chat (week 7, day 7). */
export const ChatMessage = z.object({
  /** Its place in the chat: later messages have larger numbers. */
  seq: z.number().int(),
  lease: z.string(),
  task: z.string(),
  at: Time,
  author: z.enum(["person", "worker"]),
  /** The person's id or the worker's. */
  name: z.string(),
  body: z.string(),
  /** A result the worker proposes, which the person may submit. */
  proposal: z.unknown().optional(),
});
export type ChatMessage = z.infer<typeof ChatMessage>;

export const MessagesBody = z.object({ messages: z.array(ChatMessage) });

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

/**
 * A claimed task's dep and what it produced: its step in the run's plan (for
 * a pipeline child), its type, and its applied result (`null` if not done).
 */
export const DepResult = z.object({
  task: z.string(),
  step: z.string().optional(),
  task_type: z.string(),
  result: z.unknown(),
});
export type DepResult = z.infer<typeof DepResult>;

/** What an accepted task command answers. */
export const CommandBody = z.object({
  task: Task.nullable(),
  events: z.array(Event),
  lease: Lease.optional(),
  /** After a claim of a task with deps. */
  dep_results: z.array(DepResult).default([]),
  /** After a claim, when the board traces: the run's trace and the claim's `traceparent`. */
  trace: z.object({ trace_id: z.string(), traceparent: z.string() }).optional(),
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
  language: z.string().regex(/^[a-z]{2}$/).optional(),
});
export type ReleaseNotesInputs = z.infer<typeof ReleaseNotesInputs>;

/** The result of a `release-notes.draft` task; the policy's output_schema. */
export const ReleaseNotesResult = z.object({ markdown: z.string().min(1) });
export type ReleaseNotesResult = z.infer<typeof ReleaseNotesResult>;

/** The inputs of a `summarise-pr` task. */
export const SummaryInputs = z.object({
  pr: z.number().int().min(1),
  title: z.string().optional(),
  range: z.string().regex(/^v[0-9.]+\.\.v[0-9.]+$/, "range must look like v1.2..v1.3"),
});

/**
 * The result of a `summarise-pr` task. The policy requires only `summary`;
 * the worker adds the PR's number and title for the drafter.
 */
export const SummaryResult = z.object({
  summary: z.string().min(1),
  pr: z.number().int().optional(),
  title: z.string().optional(),
});
export type SummaryResult = z.infer<typeof SummaryResult>;

/** The inputs of a `translate` task. */
export const TranslateInputs = z.object({ language: z.string().regex(/^[a-z]{2}$/) });

/** A classify-task's inputs (policies/classify-task.yaml). */
export const ClassifyInputs = z.object({
  title: z.string().min(1),
  description: z.string().optional(),
  candidates: z
    .array(z.object({ type: z.string().min(1), description: z.string().optional() }))
    .min(1),
});
export type ClassifyInputs = z.infer<typeof ClassifyInputs>;
