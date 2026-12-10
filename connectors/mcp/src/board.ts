// The board's read routes, as the MCP server uses them on day 1. It knows
// only the board's URL and one token, a copilot worker's: the board decides
// what that token may do, so nothing here widens it.

import { z } from "zod";

import { ErrorBody, Event, Inbox, PolicyInfo, Task, type TaskState } from "./schemas.js";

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

  /** Every task type: its autonomy rung and input schema. */
  async policies(): Promise<PolicyInfo[]> {
    return this.request("/policies", z.array(PolicyInfo));
  }

  private async request<S extends z.ZodType>(path: string, schema: S): Promise<z.infer<S>> {
    let response: Response;
    try {
      response = await this.fetch(`${this.base}${path}`, {
        headers: { authorization: `Bearer ${this.token}` },
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
      });
    } catch (error) {
      throw new BoardError(0, "unreachable", `${this.base}: ${errorText(error)}`);
    }
    const text = await response.text();
    let json: unknown;
    try {
      json = text === "" ? undefined : JSON.parse(text);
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
