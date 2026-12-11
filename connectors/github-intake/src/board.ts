// The board's task API, as the intake uses it. It knows only the board's URL
// and a connector token: the board lets that token create, update, cancel
// and comment, nothing else, so the intake can never claim, submit or
// approve.

import { z } from "zod";

import { TRACEPARENT } from "./otel.js";
import { CommandBody, ErrorBody, Event, PolicyInfo, Task } from "./schemas.js";
import { turnFetch } from "./turn.js";

/** A refusal or failure the board answered with its error body. */
export class BoardError extends Error {
  override readonly name = "BoardError";

  constructor(
    readonly status: number,
    readonly rule: string,
    readonly reason: string,
  ) {
    super(`board answered ${status} ${rule}: ${reason}`);
  }

  /**
   * The board refused the command for what it says, not for a passing
   * reason: invalid inputs, a policy or scope refusal, a state that forbids
   * it. Trying again with the same request gets the same answer.
   */
  get permanent(): boolean {
    return this.status === 400 || this.status === 403 || this.status === 404 || this.status === 409;
  }
}

/** The body of `POST /tasks`. */
export interface NewTask {
  task_type: string;
  title: string;
  inputs: Record<string, unknown>;
  source: { system: string; external_id: string; url: string };
  idempotency_key: string;
}

/** The fields an update may change. */
export interface TaskPatch {
  title?: string;
  inputs?: Record<string, unknown>;
}

export interface BoardClientOptions {
  url: string;
  token: string;
  fetch?: typeof fetch;
}

export class BoardClient {
  private readonly base: string;
  private readonly token: string;
  private readonly fetch: typeof fetch;

  constructor(options: BoardClientOptions) {
    this.base = options.url.replace(/\/+$/, "");
    this.token = options.token;
    // Every request carries the current turn's signal and a timeout (turn.ts).
    this.fetch = turnFetch(options.fetch ?? globalThis.fetch);
  }

  /** Every task type, with its intake and input schema. */
  async policies(): Promise<PolicyInfo[]> {
    return this.request("GET", "/policies", undefined, z.array(PolicyInfo));
  }

  /** Every task, or those of one type. */
  async tasks(taskType?: string): Promise<Task[]> {
    const query = taskType === undefined ? "" : `?type=${encodeURIComponent(taskType)}`;
    return this.request("GET", `/tasks${query}`, undefined, z.array(Task));
  }

  async task(id: string): Promise<Task> {
    return this.request("GET", `/tasks/${encodeURIComponent(id)}`, undefined, Task);
  }

  async events(id: string): Promise<Event[]> {
    return this.request("GET", `/tasks/${encodeURIComponent(id)}/events`, undefined, z.array(Event));
  }

  /**
   * Create a task. A repeated idempotency key answers with the existing task.
   * `traceparent`, the intake's span, is the trace the new run continues.
   */
  async create(task: NewTask, traceparent?: string): Promise<CommandBody> {
    return this.request("POST", "/tasks", task, CommandBody, traceparent);
  }

  async update(id: string, expectedVersion: number, patch: TaskPatch): Promise<CommandBody> {
    return this.request(
      "PATCH",
      `/tasks/${encodeURIComponent(id)}`,
      { expected_version: expectedVersion, ...patch },
      CommandBody,
    );
  }

  /**
   * Cancel the task at `expectedVersion`: the board refuses with 409 if the
   * task moved since that read, so a claim landing in between is kept.
   */
  async cancel(id: string, expectedVersion: number, reason: string): Promise<CommandBody> {
    return this.request(
      "POST",
      `/tasks/${encodeURIComponent(id)}/cancel`,
      { reason, expected_version: expectedVersion },
      CommandBody,
    );
  }

  async comment(id: string, body: string): Promise<CommandBody> {
    return this.request("POST", `/tasks/${encodeURIComponent(id)}/comments`, { body }, CommandBody);
  }

  private async request<S extends z.ZodType>(
    method: string,
    path: string,
    body: unknown,
    schema: S,
    traceparent?: string,
  ): Promise<z.infer<S>> {
    const headers: Record<string, string> = { authorization: `Bearer ${this.token}` };
    if (traceparent !== undefined) headers[TRACEPARENT] = traceparent;
    const init: RequestInit = { method, headers };
    if (body !== undefined) {
      headers["content-type"] = "application/json";
      init.body = JSON.stringify(body);
    }
    const response = await this.fetch(`${this.base}${path}`, init);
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
        const { rule, reason } = error.data.error;
        throw new BoardError(response.status, rule, reason);
      }
      throw new BoardError(response.status, "http", text.slice(0, 200) || response.statusText);
    }
    return schema.parse(json);
  }
}
