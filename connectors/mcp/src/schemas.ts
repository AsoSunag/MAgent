// The board's JSON, as the Rust core writes it (crates/magent-core and
// crates/magent-server/src/http.rs). Only what the tools read is checked;
// other fields are kept as they are (looseObject), so a newer board still
// parses and Claude sees everything the board sent.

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

export const Task = z.looseObject({
  id: z.string(),
  task_type: z.string(),
  title: z.string(),
  inputs: z.unknown(),
  deps: z.array(z.string()).optional(),
  parent: z.string().nullable(),
  state: TaskState,
  priority: z.number().int().optional(),
  holder: z.string().nullable().optional(),
  version: z.number().int(),
});
export type Task = z.infer<typeof Task>;

/** One event. `kind.type` names it; the rest of `kind` is its payload. */
export const Event = z.looseObject({
  id: z.string(),
  task_id: z.string().nullable(),
  at: z.string().optional(),
  actor: z.looseObject({ kind: z.string() }).optional(),
  kind: z.looseObject({ type: z.string() }),
});
export type Event = z.infer<typeof Event>;

export const WorkerKind = z.enum(["agent", "human", "copilot", "connector", "scaler"]);

/** A worker record, as `GET /inbox` names the one a token acts through. */
export const Worker = z.looseObject({
  id: z.string(),
  kind: WorkerKind,
  owner: z.string(),
  capabilities: z.array(z.string()),
  status: z.string(),
});
export type Worker = z.infer<typeof Worker>;

/** `GET /inbox`: what the token's holder may do next. */
export const Inbox = z.object({
  worker: Worker.nullable(),
  claim: z.array(Task),
  review: z.array(Task),
});
export type Inbox = z.infer<typeof Inbox>;

/** One task type, from `GET /policies`. */
export const PolicyInfo = z.looseObject({
  task_type: z.string(),
  autonomy: z.string(),
  input_schema: z.unknown(),
  /** Since week 6: the policy stream's revision, for `set_rung`'s expected_revision. */
  revision: z.number().int().optional(),
  /** Since week 6: what the type is for, when its policy says. */
  description: z.string().optional(),
  /** Since week 6: whether the caller may create a task of the type. */
  can_create: z.boolean().optional(),
});
export type PolicyInfo = z.infer<typeof PolicyInfo>;

/** What a policy command answers (week 6, design decision 16): the type's policy after it, and the event. */
export const PolicyCommandBody = z.looseObject({
  policy: z.looseObject({
    task_type: z.string(),
    autonomy: z.string(),
    revision: z.number().int(),
    policy: z.unknown(),
  }),
  events: z.array(Event),
});
export type PolicyCommandBody = z.infer<typeof PolicyCommandBody>;

/** One pool, from `GET /pools` (week 7, design decision 19): the pool file as the log holds it. */
export const PoolInfo = z.looseObject({
  name: z.string(),
  revision: z.number().int(),
  pool: z.looseObject({
    pool: z.string(),
    provider: z.string(),
    worker: z.looseObject({
      capabilities: z.array(z.string()),
      labels: z.record(z.string(), z.string()).optional(),
    }),
    scale: z.looseObject({
      min: z.number().int(),
      max: z.number().int(),
      tasks_per_worker: z.number().int(),
      idle_seconds: z.number().int(),
    }),
  }),
});
export type PoolInfo = z.infer<typeof PoolInfo>;

/** What a pool change answers: the pool after it, and the event. */
export const PoolCommandBody = z.looseObject({
  pool: z.looseObject({ name: z.string(), revision: z.number().int(), pool: z.unknown() }),
  events: z.array(Event),
});
export type PoolCommandBody = z.infer<typeof PoolCommandBody>;

/** One row of `GET /metrics/ladder`: a type's counts and rates. */
export const LadderRow = z.looseObject({
  task_type: z.string(),
  submitted: z.number(),
  approved: z.number(),
  rejected: z.number(),
  approval_rate: z.number().nullable(),
  rework_rate: z.number().nullable(),
});
export const Ladder = z.looseObject({ by_type: z.array(LadderRow) });
export type Ladder = z.infer<typeof Ladder>;

/** A live lease, as a claim or a heartbeat reports it. */
export const Lease = z.looseObject({
  id: z.string(),
  task: z.string(),
  worker: z.string(),
  expires_at: z.string(),
  last_heartbeat: z.string().nullable(),
});
export type Lease = z.infer<typeof Lease>;

/** A claimed task's dep: its step in the run's plan, its type, and its applied result. */
export const DepResult = z.looseObject({
  task: z.string(),
  step: z.string().optional(),
  task_type: z.string(),
  result: z.unknown(),
});
export type DepResult = z.infer<typeof DepResult>;

/** The upload token a person's claim answers with: it uploads transcripts for that claim only. */
export const UploadToken = z.looseObject({
  token: z.string(),
  expires_at: z.string(),
});
export type UploadToken = z.infer<typeof UploadToken>;

/** A transcript uploaded on a claim, as `GET /leases/{id}/transcripts` lists it. */
export const Transcript = z.looseObject({
  id: z.string(),
  session: z.string(),
  bytes: z.number(),
  redactions: z.number(),
  uploaded_at: z.string(),
  attached_at: z.string().nullable().optional(),
});
export type Transcript = z.infer<typeof Transcript>;

/** What an accepted task command answers. */
export const CommandBody = z.looseObject({
  task: Task.nullable(),
  events: z.array(Event),
  lease: Lease.optional(),
  /** After a person's claim: the claim's transcript upload token, shown once. */
  upload: UploadToken.optional(),
  dep_results: z.array(DepResult).default([]),
  cascade: z.array(Event).default([]),
  /** After a claim, when the board traces: the run's trace and the claim's `traceparent` (week 6). */
  trace: z.looseObject({ trace_id: z.string(), traceparent: z.string() }).optional(),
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
