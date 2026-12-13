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
  | { kind: "scaler"; name: string }
  | { kind: "pipeline"; task: string }
  | { kind: "system" };

export interface Worker {
  id: string;
  kind: "agent" | "human" | "copilot" | "connector" | "scaler";
  owner: string;
  capabilities: string[];
  /** Set by an admin (week 7): facts about the worker that tasks can require. */
  labels: Record<string, string>;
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
  /** What the claiming worker's labels must meet (week 7); absent when nothing. */
  requires?: string[];
  /** A blocked or queued task with requirements no active worker can meet. */
  unmatched?: boolean;
  /** A person's copilot request (week 7, day 7), and the worker that took it, once one has. */
  copilot?: { person: string; requested_at: string; worker?: string };
}

/** `GET /tasks/{id}/copilot`: where a copilot request stands (week 7, day 7). */
export interface CopilotStatus {
  person: string;
  requested_at: string;
  /** `waiting` for a worker, or `working` once one took it. */
  state: "waiting" | "working";
  worker?: string;
  /** The claim the chat runs on: shown to the person who asked and to admins. */
  lease?: string;
  /** Requests for the same kind of worker made earlier and still waiting. */
  ahead: number;
  /** The active agents whose labels meet the task's requirements. */
  workers: string[];
  /** The pools that could start one, the scaler's first choice first. */
  pools: string[];
  /** The limit holding the first pool below its demand, such as `max` or `provider`. */
  capped_by?: string;
  /** No agent and no pool could take it: it would wait forever. */
  unmatched: boolean;
}

/** One message of a copilot chat. */
export interface ChatMessage {
  seq: number;
  lease: string;
  task: string;
  at: string;
  author: "person" | "worker";
  name: string;
  body: string;
  /** A result the worker proposes; the person may submit it. */
  proposal?: unknown;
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
  /** An admin person (`board serve --admin`): the page offers type, rung and worker changes. */
  admin: boolean;
  /** Where the task page links a run's trace (`board serve --trace-ui`), or null for no link. */
  trace_ui?: string | null;
  csrf_token: string;
  expires_at: string;
}

/** `GET /tasks/{id}/trace`: the task's run, and its trace id once tracing has one. */
export interface TaskTrace {
  run: string;
  trace_id: string | null;
}

/** When a worker last reached the board, since the board started. */
export interface Seen {
  at: string;
  address?: string;
  /** The address is the board's own machine. */
  local: boolean;
  /** The request came through TLS at the board's proxy. */
  tls: boolean;
}

export interface WorkerItem extends Worker {
  seen?: Seen;
}

/** A pool of workers a scaler may start (week 7, design decision 19), as the log holds it. */
export interface PoolFile {
  pool: string;
  description?: string;
  provider: string;
  worker: { kind: string; owner: string; capabilities: string[]; labels?: Record<string, string> };
  scale: { min: number; max: number; tasks_per_worker: number; idle_seconds: number; cooldown_seconds: number };
}

export interface Pool {
  name: string;
  pool: PoolFile;
  /** Send back as `expected_revision`, so a change on a stale read is refused. */
  revision: number;
}

/** One pool's share of `GET /demand`. */
export interface PoolDemand {
  pool: string;
  queued: number;
  wanted: number;
  min: number;
  max: number;
  /** Week 7, day 6: the slots whose workers are enabled now. */
  running?: number;
  /** What the queue asks for before any limit, at least `min`. */
  asked?: number;
  /** What every limit allows: the size the scaler aims for. */
  size?: number;
  /** Each limit that applies, as a number of instances. */
  limits?: Record<string, number>;
  /** The limit holding the pool below `asked`, if one does. */
  capped_by?: string;
  budget?: { hours_per_day: number; used_hours: number };
}

export interface Demand {
  groups: { task_type: string; requires: string[]; queued: number; claimed: number; pools: string[]; unmatched?: boolean }[];
  pools: PoolDemand[];
}

export type ClaimOutcome =
  | "claimed"
  | "in_progress"
  | "awaiting_approval"
  | "approved"
  | "rejected"
  | "applied"
  | "released"
  | "expired"
  | "cancelled";

export interface WorkerClaim {
  task: string;
  task_type: string;
  title: string;
  lease: string;
  worker_version?: string;
  claimed_at: string;
  ended_at?: string;
  decided_at?: string;
  outcome: ClaimOutcome;
  reason?: string;
}

export interface WorkerHistory {
  worker: string;
  current: WorkerClaim[];
  past: WorkerClaim[];
}

export interface WorkerDetail {
  worker: Worker;
  events: BoardEvent[];
  seen?: Seen;
}

/** A join code, shown once: the worker's machine trades it for a token of its own. */
export interface InviteAnswer {
  worker: Worker;
  code: string;
  expires_at: string;
  events?: BoardEvent[];
  ca_fingerprint?: string;
}

export interface NewWorker {
  kind: Worker["kind"];
  owner: string;
  capabilities: string[];
}

export interface Counts {
  submitted: number;
  approved: number;
  rejected: number;
  applied: number;
  resubmitted: number;
}

/** One row of the ladder: the counts sit beside the type, flat, as `board metrics --json` prints them. */
export interface MetricsRow extends Counts {
  task_type: string;
  worker_version: string | null;
  approval_rate: number | null;
  rework_rate: number | null;
}

export interface Metrics {
  by_type: MetricsRow[];
  by_version: MetricsRow[];
}

export interface PolicyDetail {
  policy: { task_type: string; revision: number } & Record<string, unknown>;
  events: BoardEvent[];
}

export interface NewType {
  type: string;
  description?: string;
  autonomy: Rung;
  input_schema?: unknown;
  reason: string;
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

  trace(id: string): Promise<TaskTrace> {
    return this.call("GET", `/tasks/${encodeURIComponent(id)}/trace`);
  }

  policies(): Promise<Policy[]> {
    return this.call("GET", "/policies");
  }

  /** Accept a result awaiting approval: the approval gate, as `board approve`. */
  approve(id: string): Promise<unknown> {
    return this.call("POST", `/tasks/${encodeURIComponent(id)}/approve`);
  }

  /** Send a result back to the queue with feedback, as `board reject`. */
  reject(id: string, feedback: string): Promise<unknown> {
    return this.call("POST", `/tasks/${encodeURIComponent(id)}/reject`, { feedback });
  }

  /** Where the task's copilot request stands; null when it has none. */
  async copilot(id: string): Promise<CopilotStatus | null> {
    const body = await this.call<{ copilot: CopilotStatus | null }>("GET", `/tasks/${encodeURIComponent(id)}/copilot`);
    return body.copilot;
  }

  /** Ask for a worker as copilot on a queued task: it stays held for you until one takes it. */
  requestCopilot(id: string): Promise<unknown> {
    return this.call("POST", `/tasks/${encodeURIComponent(id)}/copilot`);
  }

  /** Withdraw a copilot request that no worker took yet. */
  cancelCopilot(id: string): Promise<unknown> {
    return this.call("POST", `/tasks/${encodeURIComponent(id)}/copilot/cancel`, {});
  }

  /** A copilot chat after `after`; with nothing new, the board waits up to `wait` seconds. */
  async messages(lease: string, after: number, wait = 0): Promise<ChatMessage[]> {
    const body = await this.call<{ messages: ChatMessage[] }>(
      "GET",
      `/leases/${encodeURIComponent(lease)}/messages?after=${after}&wait=${wait}`,
    );
    return body.messages;
  }

  say(lease: string, body: string): Promise<ChatMessage> {
    return this.call("POST", `/leases/${encodeURIComponent(lease)}/messages`, { body });
  }

  /** Submit a copilot's proposal, with the chat attached as the claim's transcript. */
  submitChat(lease: string, result: unknown): Promise<unknown> {
    return this.call("POST", `/leases/${encodeURIComponent(lease)}/submit`, { result, chat: true });
  }

  /** End a copilot session: the task goes back to the queue. */
  release(lease: string): Promise<unknown> {
    return this.call("POST", `/leases/${encodeURIComponent(lease)}/release`);
  }

  ladder(): Promise<Metrics> {
    return this.call("GET", "/metrics/ladder");
  }

  policy(type: string): Promise<PolicyDetail> {
    return this.call("GET", `/policies/${encodeURIComponent(type)}`);
  }

  /** Move a type to another rung, only if nobody changed its policy since `expectedRevision`. */
  setRung(type: string, to: Rung, reason: string, expectedRevision: number): Promise<unknown> {
    return this.call("POST", `/policies/${encodeURIComponent(type)}/rung`, {
      to,
      reason,
      expected_revision: expectedRevision,
    });
  }

  createType(type: NewType): Promise<unknown> {
    return this.call("POST", "/policies", type);
  }

  workers(): Promise<WorkerItem[]> {
    return this.call("GET", "/workers");
  }

  worker(id: string): Promise<WorkerDetail> {
    return this.call("GET", `/workers/${encodeURIComponent(id)}`);
  }

  workerTasks(id: string): Promise<WorkerHistory> {
    return this.call("GET", `/workers/${encodeURIComponent(id)}/tasks`);
  }

  pools(): Promise<Pool[]> {
    return this.call("GET", "/pools");
  }

  demand(): Promise<Demand> {
    return this.call("GET", "/demand");
  }

  /** Change a pool's size; admin people only, recorded with the reason and the `ui` channel. */
  changePool(name: string, scale: { min: number; max: number }, reason: string, expectedRevision: number): Promise<unknown> {
    return this.call("PATCH", `/pools/${encodeURIComponent(name)}`, {
      changes: { scale },
      reason,
      expected_revision: expectedRevision,
    });
  }

  /** Disable a worker: its tokens stop working and its claims go back to the queue. */
  disableWorker(id: string, reason?: string): Promise<unknown> {
    return this.call("POST", `/workers/${encodeURIComponent(id)}/disable`, reason ? { reason } : {});
  }

  enableWorker(id: string): Promise<unknown> {
    return this.call("POST", `/workers/${encodeURIComponent(id)}/enable`);
  }

  /** Revoke the worker's token now; from the UI the board answers with a join code, never a token. */
  rotateWorker(id: string): Promise<InviteAnswer> {
    return this.call("POST", `/workers/${encodeURIComponent(id)}/rotate-token`);
  }

  /** A join code for a worker, registering it first when `register` describes a new one. */
  inviteWorker(id: string, register?: NewWorker): Promise<InviteAnswer> {
    return this.call("POST", `/workers/${encodeURIComponent(id)}/invite`, register);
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
