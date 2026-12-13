// The worker loop, the same for every role: claim the next task of the
// role's type, keep its lease alive, perform the role, submit the result. A
// lease the board takes back (the task was cancelled, or the lease expired)
// aborts the work at once.

import { setTimeout as sleep } from "node:timers/promises";

import { BoardError, type BoardClient, type Claim } from "./client.js";
import { converse, type Copilot } from "./copilot.js";
import type { Drafter } from "./drafter.js";
import { attr, invokeAgent, type OpenSpan, Tracing } from "./otel.js";
import { drafterRole, DRAFT_TYPE, type Role } from "./roles.js";
import type { TaskState } from "./schemas.js";

/** The type the default role, the drafter, claims. */
export const TASK_TYPE = DRAFT_TYPE;

/** Never heartbeat more often than this, whatever the lease. */
const MIN_HEARTBEAT_MS = 100;

export type Outcome =
  /** Nothing was queued. */
  | { kind: "idle" }
  /** The result was submitted; `state` is the task's state after it. */
  | { kind: "submitted"; taskId: string; state: TaskState }
  /** The board took the lease back; nothing was submitted. */
  | { kind: "lost"; taskId: string; reason: string }
  /** The work or the submit failed; the lease was released. */
  | { kind: "failed"; taskId: string; error: unknown }
  /** The worker was asked to stop; the lease was released. */
  | { kind: "stopped"; taskId: string }
  /** A copilot session whose person went quiet; the lease was released. */
  | { kind: "ended"; taskId: string; reason: string };

/** The client, and the role to perform: a `role`, or a `drafter` for the drafter role. */
export type WorkerOptions = {
  client: BoardClient;
  log?: (line: string) => void;
  /** This process's spans (design decision 14); off when left out. */
  tracing?: Tracing;
  /** The agent's name in its spans; `release-notes-agent` when left out. */
  agent?: string;
  /** The model the role asks, for its spans; none for code. */
  model?: string;
  /**
   * Take people's copilot requests first (week 7, day 7), and work them
   * with this copilot; queued tasks as before otherwise.
   */
  copilot?: Copilot;
  /** How long a copilot waits on a quiet person before it asks, then leaves; COPILOT_IDLE_MS by default. */
  copilotIdleMs?: number;
} & ({ role: Role } | { drafter: Drafter });

/** The pools' default idle time (`scale.idle_seconds`). */
export const COPILOT_IDLE_MS = 300_000;

function roleOf(options: WorkerOptions): Role {
  return "role" in options ? options.role : drafterRole(options.drafter);
}

/** Claim and work at most one task. `stop` ends the work early. */
export async function workOne(
  options: WorkerOptions,
  stop: AbortSignal = new AbortController().signal,
): Promise<Outcome> {
  const { client } = options;
  const role = roleOf(options);
  const log = options.log ?? (() => undefined);

  const claim = await client.claimNext(role.taskType, { copilot: options.copilot !== undefined });
  if (claim === null) return { kind: "idle" };
  const { task, lease } = claim;
  const copilot =
    options.copilot !== undefined && task.copilot !== undefined
      ? { copilot: options.copilot, idleMs: options.copilotIdleMs ?? COPILOT_IDLE_MS }
      : undefined;
  const as = copilot === undefined ? "" : ` as ${task.copilot?.person ?? "?"}'s copilot`;
  log(`claimed ${task.id} (lease ${lease.id}, ${claim.leaseMs} ms)${as}`);

  // The agent's work on the claim is one span below the board's claim
  // span; the submit carries it, so the board's submit span is its child.
  const span = invokeAgent(options.tracing ?? Tracing.off, options.agent ?? "release-notes-agent", {
    parent: claim.traceparent,
    model: options.model,
    attributes: {
      [attr.TASK_ID]: task.id,
      [attr.TASK_TYPE]: task.task_type,
      [attr.LEASE_ID]: lease.id,
      [attr.WORKER_VERSION]: role.version,
    },
  });
  const outcome = await workClaim(client, role, claim, span, stop, log, copilot);
  span.end(
    outcome.kind,
    outcome.kind === "failed"
      ? { ...(outcome.error instanceof BoardError ? { rule: outcome.error.rule } : {}) }
      : undefined,
  );
  return outcome;
}

async function workClaim(
  client: BoardClient,
  role: Role,
  claim: Claim,
  span: OpenSpan,
  stop: AbortSignal,
  log: (line: string) => void,
  copilot?: { copilot: Copilot; idleMs: number },
): Promise<Outcome> {
  const { task, lease } = claim;

  const keeper = new LeaseKeeper(client, claim, log);
  await keeper.beat(); // the first heartbeat starts the task
  const lostAtStart = keeper.lostReason();
  if (lostAtStart !== undefined) return { kind: "lost", taskId: task.id, reason: lostAtStart };
  keeper.start();

  const signal = AbortSignal.any([keeper.lost, stop]);
  try {
    if (copilot !== undefined) {
      // The person submits, not the worker: the chat runs until the board
      // ends the lease, which throws, or the person goes quiet.
      await converse(client, copilot.copilot, claim, copilot.idleMs, signal, log);
      await keeper.stop();
      await releaseQuietly(client, lease.id, log);
      return { kind: "ended", taskId: task.id, reason: "the person went quiet" };
    }
    const result = await role.perform({ task, depResults: claim.depResults, signal });
    signal.throwIfAborted();
    // No heartbeat may race the submit: the board would refuse it once the
    // lease is closed, and that refusal is not a lost lease.
    await keeper.stop();
    const lostBeforeSubmit = keeper.lostReason();
    if (lostBeforeSubmit !== undefined) {
      return { kind: "lost", taskId: task.id, reason: lostBeforeSubmit };
    }
    const submitted = await client.submit(lease.id, result, span.traceparent);
    const state = submitted.task?.state ?? "awaiting_approval";
    log(`submitted ${task.id}: ${state}`);
    return { kind: "submitted", taskId: task.id, state };
  } catch (error) {
    await keeper.stop();
    if (copilot !== undefined && !stop.aborted) {
      // The lease ended under the chat: the person may have submitted.
      const submitted = await submittedBy(client, task.id, lease.worker);
      if (submitted !== undefined) {
        log(`${task.id}: the person submitted it: ${submitted}`);
        return { kind: "submitted", taskId: task.id, state: submitted };
      }
    }
    const lost = keeper.lostReason();
    if (lost !== undefined) {
      log(`lost ${task.id}: ${lost}`);
      return { kind: "lost", taskId: task.id, reason: lost };
    }
    if (error instanceof BoardError && error.leaseGone) {
      const reason = `${error.status} ${error.rule}`;
      log(`lost ${task.id}: ${reason}`);
      return { kind: "lost", taskId: task.id, reason };
    }
    await releaseQuietly(client, lease.id, log);
    if (stop.aborted) {
      log(`stopped; released ${task.id}`);
      return { kind: "stopped", taskId: task.id };
    }
    log(`failed ${task.id}: ${describe(error)}; released it`);
    return { kind: "failed", taskId: task.id, error };
  }
}

export type RunOptions = WorkerOptions & {
  /** How long to wait when nothing is queued. */
  pollMs: number;
  /** Work at most one task, then return. */
  once?: boolean;
};

/** Work tasks until `stop` is aborted (or after one task with `once`). */
export async function run(options: RunOptions, stop: AbortSignal): Promise<void> {
  const log = options.log ?? (() => undefined);
  let backoff = options.pollMs;
  while (!stop.aborted) {
    let outcome: Outcome;
    try {
      outcome = await workOne(options, stop);
    } catch (error) {
      // The board could not be reached, or refused the claim itself.
      log(`claim failed: ${describe(error)}`);
      if (error instanceof BoardError && (error.status === 401 || error.status === 403)) throw error;
      outcome = { kind: "failed", taskId: "", error };
    }
    if (options.once === true && outcome.kind !== "idle") return;
    if (outcome.kind === "failed") {
      // Don't spin on a task that fails every time: wait longer each time.
      await pause(backoff, stop);
      backoff = Math.min(backoff * 2, 5 * 60_000);
      continue;
    }
    backoff = options.pollMs;
    if (outcome.kind === "idle") {
      if (options.once === true) return;
      await pause(options.pollMs, stop);
    }
  }
}

/** Heartbeats a lease every third of its length until stopped or lost. */
class LeaseKeeper {
  private readonly controller = new AbortController();
  private readonly every: number;
  private timer: NodeJS.Timeout | undefined;
  private inFlight: Promise<void> = Promise.resolve();
  private stopped = false;
  private reason: string | undefined;

  constructor(
    private readonly client: BoardClient,
    private readonly claim: Claim,
    private readonly log: (line: string) => void,
  ) {
    this.every = Math.max(MIN_HEARTBEAT_MS, Math.floor(claim.leaseMs / 3));
  }

  /** Why the board took the lease back, once it has. */
  lostReason(): string | undefined {
    return this.reason;
  }

  /** Aborted when the board takes the lease back. */
  get lost(): AbortSignal {
    return this.controller.signal;
  }

  async beat(): Promise<void> {
    try {
      await this.client.heartbeat(this.claim.lease.id);
    } catch (error) {
      if (error instanceof BoardError && error.leaseGone) {
        this.lose(`${error.status} ${error.rule}`);
      } else {
        // A network error or a 5xx: try again at the next beat. The lease
        // has two more beats' worth of time left.
        this.log(`heartbeat failed, will retry: ${describe(error)}`);
      }
    }
  }

  start(): void {
    if (this.stopped || this.reason !== undefined) return;
    this.timer = setTimeout(() => {
      this.inFlight = this.beat().then(() => {
        this.start();
      });
    }, this.every);
  }

  /** Stop beating and wait for a beat in flight. */
  async stop(): Promise<void> {
    this.stopped = true;
    clearTimeout(this.timer);
    await this.inFlight;
  }

  private lose(reason: string): void {
    if (this.reason !== undefined) return;
    this.reason = reason;
    this.stopped = true;
    clearTimeout(this.timer);
    this.controller.abort(new Error(`lease lost: ${reason}`));
  }
}

/** The task's state, if `worker`'s claim ended in a submission. */
async function submittedBy(client: BoardClient, id: string, worker: string): Promise<TaskState | undefined> {
  try {
    const task = await client.task(id);
    const after = task.state === "awaiting_approval" || task.state === "done";
    return after && task.submission?.worker === worker ? task.state : undefined;
  } catch {
    return undefined;
  }
}

async function releaseQuietly(
  client: BoardClient,
  lease: string,
  log: (line: string) => void,
): Promise<void> {
  try {
    await client.release(lease);
  } catch (error) {
    // The lease will expire on its own and the sweeper requeues the task.
    log(`release failed: ${describe(error)}`);
  }
}

async function pause(ms: number, stop: AbortSignal): Promise<void> {
  try {
    await sleep(ms, undefined, { signal: stop });
  } catch {
    // Stopped while waiting.
  }
}

export function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
