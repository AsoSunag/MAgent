// The board's task routes, as the MCP server uses them. It knows only the
// board's URL and one token, a copilot worker's: the board decides what that
// token may do, so nothing here widens it.

import { z } from "zod";

import { TRACEPARENT } from "./otel.js";
import {
  CommandBody,
  ErrorBody,
  Event,
  Inbox,
  Ladder,
  PolicyCommandBody,
  PolicyInfo,
  PoolCommandBody,
  PoolInfo,
  Task,
  Transcript,
  type TaskState,
} from "./schemas.js";

/** Every board request gives up after this long. */
export const REQUEST_TIMEOUT_MS = 30_000;

/** A refusal or failure the board answered, or a board that did not answer. */
export class BoardError extends Error {
  override readonly name = "BoardError";

  constructor(
    /** The HTTP status; 0 when the board could not be reached. */
    readonly status: number,
    readonly rule: string,
    readonly reason: string,
    /** The `command_rejected` event the refusal wrote, if any. */
    readonly event?: string,
  ) {
    super(status === 0 ? `board unreachable: ${reason}` : `board answered ${status} ${rule}: ${reason}`);
  }

  /**
   * The board has taken the lease back, or never gave it to this token:
   * cancelled (410), revoked (401), not the holder (403), gone (404), or a
   * task that moved on (409, except the races the board lost before writing
   * anything). Heartbeats stop for good.
   */
  get leaseGone(): boolean {
    if (this.status === 410 || this.status === 401 || this.status === 403 || this.status === 404) return true;
    return this.status === 409 && this.rule !== "version_conflict" && this.rule !== "lease_taken";
  }
}

/** A new task, as `POST /tasks` takes it. `source` is set by the client. */
export interface NewTask {
  task_type: string;
  title: string;
  inputs?: unknown;
  deps?: string[] | undefined;
  parent?: string | undefined;
  priority?: number | undefined;
  idempotency_key?: string | undefined;
}

/** The fields an update may change. */
export interface TaskPatch {
  title?: string;
  inputs?: unknown;
  priority?: number;
}

/** Who the server says created a task: tasks Claude creates are marked as such. */
export const SOURCE = { system: "mcp" } as const;

/** A new task type, as `POST /policies` takes it. */
export interface NewTaskType {
  type: string;
  autonomy: string;
  reason: string;
  description?: string;
  input_schema?: Record<string, unknown>;
  output_schema?: Record<string, unknown>;
}

export interface BoardClientOptions {
  url: string;
  token: string;
  fetch?: typeof fetch;
}

export class BoardClient {
  readonly base: string;
  private readonly token: string;
  private readonly fetch: typeof fetch;

  constructor(options: BoardClientOptions) {
    this.base = options.url.replace(/\/+$/, "");
    this.token = options.token;
    this.fetch = options.fetch ?? globalThis.fetch;
  }

  /** What the token's holder may claim and review, and the worker it acts through. */
  async inbox(): Promise<Inbox> {
    return this.request("/inbox", Inbox);
  }

  /** Every task, or those in one state or of one type. */
  async tasks(filter: { state?: TaskState; type?: string } = {}): Promise<Task[]> {
    const query = new URLSearchParams();
    if (filter.state !== undefined) query.set("state", filter.state);
    if (filter.type !== undefined) query.set("type", filter.type);
    const qs = query.toString();
    return this.request(`/tasks${qs === "" ? "" : `?${qs}`}`, z.array(Task));
  }

  async task(id: string): Promise<Task> {
    return this.request(`/tasks/${encodeURIComponent(id)}`, Task);
  }

  async events(id: string): Promise<Event[]> {
    return this.request(`/tasks/${encodeURIComponent(id)}/events`, z.array(Event));
  }

  /** The ladder's counts and rates for one task type. */
  async ladder(taskType: string): Promise<Ladder> {
    return this.request(`/metrics/ladder?type=${encodeURIComponent(taskType)}`, Ladder);
  }

  /** Create a task type from the chore template (week 6). Admin people only. */
  async createTaskType(body: NewTaskType): Promise<PolicyCommandBody> {
    return this.request("/policies", PolicyCommandBody, { method: "POST", body: { ...body, channel: "mcp" } });
  }

  /** Move a task type to another rung (week 6). Admin people only. */
  async setRung(
    taskType: string,
    body: { to: string; reason: string; expected_revision?: number },
  ): Promise<PolicyCommandBody> {
    return this.request(`/policies/${encodeURIComponent(taskType)}/rung`, PolicyCommandBody, {
      method: "POST",
      body: { ...body, channel: "mcp" },
    });
  }

  /** Every pool (week 7, design decision 19). */
  async pools(): Promise<PoolInfo[]> {
    return this.request("/pools", z.array(PoolInfo));
  }

  /** Change a pool with a JSON merge patch over its file (week 7). Admin people only. */
  async changePool(
    name: string,
    body: { changes: Record<string, unknown>; reason: string; expected_revision?: number },
  ): Promise<PoolCommandBody> {
    return this.request(`/pools/${encodeURIComponent(name)}`, PoolCommandBody, {
      method: "PATCH",
      body: { ...body, channel: "mcp" },
    });
  }

  /** Every task type: its autonomy rung and input schema. */
  async policies(): Promise<PolicyInfo[]> {
    return this.request("/policies", z.array(PolicyInfo));
  }

  /** `traceparent`: the tool's span, which a create that starts a run continues (week 6). */
  async createTask(task: NewTask, traceparent?: string): Promise<CommandBody> {
    return this.command("POST", "/tasks", { ...task, source: SOURCE }, traceparent);
  }

  async updateTask(id: string, expectedVersion: number, patch: TaskPatch): Promise<CommandBody> {
    return this.command("PATCH", `/tasks/${encodeURIComponent(id)}`, { ...patch, expected_version: expectedVersion });
  }

  async cancelTask(id: string, options: { reason?: string; expectedVersion?: number } = {}): Promise<CommandBody> {
    const body: Record<string, unknown> = {};
    if (options.reason !== undefined) body.reason = options.reason;
    if (options.expectedVersion !== undefined) body.expected_version = options.expectedVersion;
    return this.command("POST", `/tasks/${encodeURIComponent(id)}/cancel`, body);
  }

  async comment(id: string, body: string): Promise<CommandBody> {
    return this.command("POST", `/tasks/${encodeURIComponent(id)}/comments`, { body });
  }

  /** Claim one task by id. */
  async claimTask(id: string): Promise<CommandBody> {
    return this.command("POST", `/tasks/${encodeURIComponent(id)}/claim`, {});
  }

  /** Claim the next queued task of a type; `null` when none is queued. */
  async claimNext(taskType: string): Promise<CommandBody | null> {
    return this.request("/tasks/claim", CommandBody.nullable(), { method: "POST", body: { task_type: taskType } });
  }

  async heartbeat(lease: string): Promise<CommandBody> {
    return this.command("POST", `/leases/${encodeURIComponent(lease)}/heartbeat`, {});
  }

  async release(lease: string): Promise<CommandBody> {
    return this.command("POST", `/leases/${encodeURIComponent(lease)}/release`, {});
  }

  /**
   * Submit `result`, attaching the uploaded transcripts the user confirmed.
   * `traceparent`, the tool's span, makes the board's submit span its child.
   */
  async submit(
    lease: string,
    result: unknown,
    transcripts: readonly string[] = [],
    traceparent?: string,
  ): Promise<CommandBody> {
    return this.command("POST", `/leases/${encodeURIComponent(lease)}/submit`, { result, transcripts }, traceparent);
  }

  /** The transcripts uploaded on a live claim, attached or waiting, for its holder. */
  async claimTranscripts(lease: string): Promise<Transcript[]> {
    return this.request(`/leases/${encodeURIComponent(lease)}/transcripts`, z.array(Transcript));
  }

  private async command(method: string, path: string, body: unknown, traceparent?: string): Promise<CommandBody> {
    return this.request(path, CommandBody, { method, body, ...(traceparent === undefined ? {} : { traceparent }) });
  }

  private async request<S extends z.ZodType>(
    path: string,
    schema: S,
    send: { method: string; body: unknown; traceparent?: string } = { method: "GET", body: undefined },
  ): Promise<z.infer<S>> {
    const headers: Record<string, string> = { authorization: `Bearer ${this.token}` };
    if (send.traceparent !== undefined) headers[TRACEPARENT] = send.traceparent;
    const init: RequestInit = { method: send.method, headers, signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS) };
    if (send.body !== undefined) {
      init.body = JSON.stringify(send.body);
      headers["content-type"] = "application/json";
    }
    let response: Response;
    try {
      response = await this.fetch(`${this.base}${path}`, init);
    } catch (error) {
      throw new BoardError(0, "unreachable", `${this.base}: ${errorText(error)}`);
    }
    const text = await response.text();
    let json: unknown;
    try {
      // 204 (nothing to claim) has no body: read it as null.
      json = text === "" ? null : JSON.parse(text);
    } catch {
      json = undefined;
    }
    if (!response.ok) {
      const body = ErrorBody.safeParse(json);
      if (body.success) {
        const { rule, reason, event } = body.data.error;
        throw new BoardError(response.status, rule, reason, event);
      }
      throw new BoardError(response.status, "http", text.slice(0, 200) || response.statusText);
    }
    const parsed = schema.safeParse(json);
    if (!parsed.success) {
      const issues = parsed.error.issues
        .slice(0, 3)
        .map((issue) => `${issue.path.join(".") || "(root)"}: ${issue.message}`)
        .join("; ");
      throw new BoardError(response.status, "unexpected_answer", `${path}: ${issues}`);
    }
    return parsed.data;
  }
}

function errorText(error: unknown): string {
  if (error instanceof Error) {
    const cause = error.cause instanceof Error ? `: ${error.cause.message}` : "";
    return `${error.message}${cause}`;
  }
  return String(error);
}
