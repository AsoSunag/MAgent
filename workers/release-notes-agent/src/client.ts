// A small typed client for the board's lease routes, over fetch. It knows
// only the board's URL and a bearer token: no database, no shared files.

import type { z } from "zod";

import { TRACEPARENT } from "./otel.js";
import {
  ChatMessage,
  CommandBody,
  type DepResult,
  ErrorBody,
  Lease,
  MessagesBody,
  Task,
} from "./schemas.js";

/** A refusal or failure the board answered with its error body. */
export class BoardError extends Error {
  override readonly name = "BoardError";

  constructor(
    readonly status: number,
    readonly rule: string,
    readonly reason: string,
    /** The `command_rejected` event that recorded a refusal, if one did. */
    readonly event?: string,
  ) {
    super(`board answered ${status} ${rule}: ${reason}`);
  }

  /**
   * The lease is over and no retry will bring it back: the task was cancelled
   * (410), the lease expired or was replaced (409), or this token no longer
   * holds it (401 revoked, 403 not the holder). The worker must stop.
   */
  get leaseGone(): boolean {
    if (this.status === 410 || this.status === 401 || this.status === 403) return true;
    if (this.status === 404) return true;
    // 409 version_conflict and lease_taken are races the board lost before
    // writing anything; every other 409 is a lease or task that moved on.
    return this.status === 409 && this.rule !== "version_conflict" && this.rule !== "lease_taken";
  }
}

/** A claimed task and its lease. */
export interface Claim {
  task: Task;
  lease: Lease;
  /** The lease length the board granted, in milliseconds. */
  leaseMs: number;
  /** What the task's deps produced, in the task's dep order. */
  depResults: DepResult[];
  /** The claim's `traceparent`, when the board traces (design decision 14). */
  traceparent?: string;
}

export interface BoardClientOptions {
  url: string;
  token: string;
  /** The version this worker runs, sent with every claim and heartbeat. */
  version: string;
  fetch?: typeof fetch;
}

export class BoardClient {
  private readonly base: string;
  private readonly token: string;
  private readonly version: string;
  private readonly fetch: typeof fetch;

  constructor(options: BoardClientOptions) {
    this.base = options.url.replace(/\/+$/, "");
    this.token = options.token;
    this.version = options.version;
    this.fetch = options.fetch ?? globalThis.fetch;
  }

  /**
   * Claim the next queued task of a type; `null` when none is queued (204).
   * With `copilot`, a person's copilot request whose labels this worker
   * meets comes first (week 7, day 7): the claim's task then names the
   * person in `copilot`.
   */
  async claimNext(taskType: string, options: { copilot?: boolean } = {}): Promise<Claim | null> {
    const body = await this.command("POST", "/tasks/claim", {
      task_type: taskType,
      version: this.version,
      ...(options.copilot === true ? { modes: ["copilot", "auto"] } : {}),
    });
    if (body === null) return null;
    return claimOf(body);
  }

  /**
   * A copilot chat's messages after `after`; with none yet, the board
   * waits up to `waitSeconds` (25 at most) for one.
   */
  async messages(lease: string, after: number, waitSeconds = 0, signal?: AbortSignal): Promise<ChatMessage[]> {
    const query = `after=${String(after)}&wait=${String(waitSeconds)}`;
    const path = `/leases/${encodeURIComponent(lease)}/messages?${query}`;
    const body = await this.request("GET", path, undefined, MessagesBody, undefined, signal);
    return body?.messages ?? [];
  }

  /** Say something in a copilot chat, and maybe propose a result. */
  async say(lease: string, body: string, proposal?: unknown): Promise<ChatMessage> {
    const message = await this.request(
      "POST",
      `/leases/${encodeURIComponent(lease)}/messages`,
      { body, ...(proposal === undefined ? {} : { proposal }) },
      ChatMessage,
    );
    if (message === null) throw new Error("the board answered a message with no body");
    return message;
  }

  /** Keep a lease alive; the first heartbeat starts the task. */
  async heartbeat(lease: string): Promise<Lease> {
    const body = await this.command("POST", `/leases/${encodeURIComponent(lease)}/heartbeat`, {
      version: this.version,
    });
    if (body?.lease === undefined) {
      throw new Error("the board answered a heartbeat without the lease");
    }
    return body.lease;
  }

  /** Hand the task back to the queue. */
  async release(lease: string): Promise<CommandBody> {
    return this.required(await this.command("POST", `/leases/${encodeURIComponent(lease)}/release`));
  }

  /**
   * Submit the result, checked by the board against the type's
   * output_schema. `traceparent`, the worker's span, makes the board's
   * submit span its child.
   */
  async submit(lease: string, result: unknown, traceparent?: string): Promise<CommandBody> {
    return this.required(
      await this.command("POST", `/leases/${encodeURIComponent(lease)}/submit`, { result }, traceparent),
    );
  }

  /** One task. */
  async task(id: string): Promise<Task> {
    const task = await this.request("GET", `/tasks/${encodeURIComponent(id)}`, undefined, Task);
    if (task === null) throw new Error("the board answered a task read with no body");
    return task;
  }

  private required(body: CommandBody | null): CommandBody {
    if (body === null) throw new Error("the board answered a command with no body");
    return body;
  }

  /** A command route: its answer, or `null` for 204 No Content. */
  private async command(
    method: string,
    path: string,
    body?: unknown,
    traceparent?: string,
  ): Promise<CommandBody | null> {
    return this.request(method, path, body, CommandBody, traceparent);
  }

  private async request<S extends z.ZodType>(
    method: string,
    path: string,
    body: unknown,
    schema: S,
    traceparent?: string,
    signal?: AbortSignal,
  ): Promise<z.infer<S> | null> {
    const headers: Record<string, string> = { authorization: `Bearer ${this.token}` };
    if (traceparent !== undefined) headers[TRACEPARENT] = traceparent;
    const init: RequestInit = { method, headers };
    if (signal !== undefined) init.signal = signal;
    if (body !== undefined) {
      headers["content-type"] = "application/json";
      init.body = JSON.stringify(body);
    }
    const response = await this.fetch(`${this.base}${path}`, init);
    if (response.status === 204) return null;
    const text = await response.text();
    let json: unknown;
    try {
      json = text === "" ? undefined : JSON.parse(text);
    } catch {
      json = undefined;
    }
    if (!response.ok) {
      const error = ErrorBody.safeParse(json);
      if (error.success) {
        const { rule, reason, event } = error.data.error;
        throw new BoardError(response.status, rule, reason, event);
      }
      throw new BoardError(response.status, "http", text.slice(0, 200) || response.statusText);
    }
    return schema.parse(json);
  }
}

/** The claim and its lease length, from a claim's answer. */
function claimOf(body: CommandBody): Claim {
  const { task, lease } = body;
  if (task === null || lease === undefined) {
    throw new Error("the board answered a claim without the task or the lease");
  }
  // The lease length the server granted, by the server's clock: the claim
  // event's time to the lease's expiry. Falls back to the local clock.
  const claimed = body.events.find((e) => e.kind.type === "task_claimed");
  const from = claimed === undefined ? Date.now() : Date.parse(claimed.at);
  const leaseMs = Math.max(0, Date.parse(lease.expires_at) - from);
  return {
    task,
    lease,
    leaseMs,
    depResults: body.dep_results,
    ...(body.trace === undefined ? {} : { traceparent: body.trace.traceparent }),
  };
}
