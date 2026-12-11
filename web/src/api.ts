// The board's HTTP API, as the web UI calls it (design decision 13).
//
// The page is served by the board, so every call is same-origin and the
// session cookie (HttpOnly, SameSite=Strict) rides along by itself. The page
// never sees the token or the session's secret: it keeps only the CSRF
// token from the sign-in answer, and sends it on every write.

export type TaskState =
  | "blocked"
  | "queued"
  | "claimed"
  | "in_progress"
  | "awaiting_approval"
  | "done"
  | "cancelled";

export const TASK_STATES: readonly TaskState[] = [
  "blocked",
  "queued",
  "claimed",
  "in_progress",
  "awaiting_approval",
  "done",
  "cancelled",
];

export type Actor =
  | { kind: "human"; id: string; worker?: string }
  | { kind: "agent"; worker: string; version: string }
  | { kind: "connector"; name: string }
  | { kind: "pipeline"; task: string }
  | { kind: "system" };

export interface Worker {
  id: string;
  kind: "agent" | "human" | "copilot" | "connector";
  owner: string;
  capabilities: string[];
  version: string;
  status: "active" | "disabled";
  revision: number;
}

export interface Task {
  id: string;
  task_type: string;
  title: string;
  inputs: unknown;
  deps: string[];
  parent: string | null;
  state: TaskState;
  priority: number;
  source: { system: string; external_id?: string; url?: string };
  idempotency_key: string | null;
  created_by: Actor;
  holder: string | null;
  version: number;
  submission?: { by: Actor; worker: string; worker_version?: string };
  feedback?: string;
}

export interface BoardEvent {
  seq: number;
  id: string;
  task_id: string | null;
  version: number;
  at: string;
  actor: Actor;
  kind: { type: string } & Record<string, unknown>;
}

export interface Inbox {
  worker: Worker | null;
  claim: Task[];
  review: Task[];
}

export type Rung = "L0" | "L1" | "L2" | "L3" | "L4";

export interface Policy {
  task_type: string;
  autonomy: Rung;
  input_schema: unknown;
  output_schema?: unknown;
  revision: number;
  can_create: boolean;
}

export interface Session {
  worker: Worker;
  csrf_token: string;
  expires_at: string;
}

export interface NewTask {
  task_type: string;
  title: string;
  inputs: Record<string, unknown>;
  idempotency_key: string;
}

/** A refusal from the board: `{"error": {"rule", "reason"}}` and its status. */
export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly rule: string,
    readonly reason: string,
  ) {
    super(reason);
    this.name = "ApiError";
  }

  /** The session is gone (expired, signed out, token revoked): sign in again. */
  get signedOut(): boolean {
    return this.status === 401;
  }
}

/** What the source of a task created here is called on the board. */
export const SOURCE_SYSTEM = "web";

type Fetch = typeof fetch;

export class Api {
  private csrf = "";

  constructor(
    private readonly base = "",
    private readonly fetcher: Fetch = (...args) => fetch(...args),
  ) {}

  /** Who is signed in, or null when no session is live. */
  async session(): Promise<Session | null> {
    try {
      const session = await this.call<Session>("GET", "/session");
      this.csrf = session.csrf_token;
      return session;
    } catch (e) {
      if (e instanceof ApiError && e.signedOut) return null;
      throw e;
    }
  }

  /** Swap a person's human worker token for a session. The token goes to the board once and is not kept. */
  async signIn(token: string): Promise<Session> {
    const session = await this.call<Session>("POST", "/session", { token });
    this.csrf = session.csrf_token;
    return session;
  }

  async signOut(): Promise<void> {
    try {
      await this.call("DELETE", "/session");
    } finally {
      this.csrf = "";
    }
  }

  inbox(): Promise<Inbox> {
    return this.call("GET", "/inbox");
  }

  tasks(filter: { state?: TaskState | undefined; type?: string | undefined } = {}): Promise<Task[]> {
    const query = new URLSearchParams();
    if (filter.state) query.set("state", filter.state);
    if (filter.type) query.set("type", filter.type);
    const qs = query.toString();
    return this.call("GET", qs ? `/tasks?${qs}` : "/tasks");
  }

  task(id: string): Promise<Task> {
    return this.call("GET", `/tasks/${encodeURIComponent(id)}`);
  }

  events(id: string): Promise<BoardEvent[]> {
    return this.call("GET", `/tasks/${encodeURIComponent(id)}/events`);
  }

  policies(): Promise<Policy[]> {
    return this.call("GET", "/policies");
  }

  /** Create a task through the CLI's route. A repeated key answers with the task the first call made. */
  async createTask(task: NewTask): Promise<Task> {
    const reply = await this.call<{ task: Task }>("POST", "/tasks", {
      ...task,
      source: { system: SOURCE_SYSTEM },
    });
    return reply.task;
  }

  private async call<T = unknown>(method: string, path: string, body?: unknown): Promise<T> {
    const headers: Record<string, string> = { accept: "application/json" };
    if (body !== undefined) headers["content-type"] = "application/json";
    if (method !== "GET" && method !== "HEAD" && this.csrf) headers["x-csrf-token"] = this.csrf;
    const init: RequestInit = { method, headers, credentials: "same-origin", cache: "no-store" };
    if (body !== undefined) init.body = JSON.stringify(body);
    const response = await this.fetcher(this.base + path, init);
    if (response.status === 204) return undefined as T;
    const text = await response.text();
    let json: unknown = undefined;
    try {
      json = text ? JSON.parse(text) : undefined;
    } catch {
      // Not JSON: a proxy's error page, say. Reported below by status.
    }
    if (!response.ok) {
      const error = (json as { error?: { rule?: string; reason?: string } } | undefined)?.error;
      throw new ApiError(
        response.status,
        error?.rule ?? "http",
        error?.reason ?? `the board answered ${response.status} ${response.statusText}`,
      );
    }
    return json as T;
  }
}
