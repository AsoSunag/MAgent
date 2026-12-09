// The webhook receiver (T5.1): POST /github/webhook. It checks
// X-Hub-Signature-256 over the raw body before parsing anything, refuses a
// missing or bad signature with 401, keeps each delivery id for 7 days and
// answers a repeat without acting on it.
//
// An `issues` delivery only says which issue changed. The receiver reads
// the issue again from GitHub and hands it to the same intake the poller
// uses, so deliveries that arrive late or out of order cannot undo a newer
// change, and the mapping is the poller's.

import { createHmac, timingSafeEqual } from "node:crypto";
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { createServer, type IncomingMessage, type Server } from "node:http";
import { dirname } from "node:path";

import type { Issue } from "./github.js";
import { toIssue, type RestIssue } from "./github.js";
import type { Action } from "./intake.js";
import { Serial } from "./serial.js";
import { LABEL_PREFIX, STATUS_MARKER } from "./writeback.js";

export const WEBHOOK_PATH = "/github/webhook";

/** How long a delivery id is kept. */
export const DELIVERY_TTL_MS = 7 * 24 * 60 * 60 * 1000;

/**
 * The most a delivery may send. An issue event is a few kB (an issue body is
 * at most 64 kB); this is read before the signature can be checked, so it
 * stays small.
 */
export const MAX_BODY_BYTES = 1024 * 1024;

/** How long one request may take to arrive, headers and body. */
export const REQUEST_TIMEOUT_MS = 10_000;

/** Whether `header` is `sha256=<hex HMAC of raw under secret>`, compared in constant time. */
export function signatureMatches(secret: string, raw: Buffer, header: string | undefined): boolean {
  if (header === undefined || !header.startsWith("sha256=")) return false;
  const given = Buffer.from(header.slice("sha256=".length), "hex");
  const expected = createHmac("sha256", secret).update(raw).digest();
  return given.length === expected.length && timingSafeEqual(given, expected);
}

/** The delivery ids already handled. */
export interface DeliveryStore {
  has(id: string): Promise<boolean>;
  add(id: string): Promise<void>;
}

/** Delivery ids with the time they were handled, dropped after `ttlMs`. */
export class MemoryDeliveries implements DeliveryStore {
  protected ids = new Map<string, number>();

  constructor(
    protected readonly now: () => number = Date.now,
    protected readonly ttlMs = DELIVERY_TTL_MS,
  ) {}

  has(id: string): Promise<boolean> {
    this.prune();
    return Promise.resolve(this.ids.has(id));
  }

  add(id: string): Promise<void> {
    this.prune();
    this.ids.set(id, this.now());
    return Promise.resolve();
  }

  protected prune(): void {
    const oldest = this.now() - this.ttlMs;
    for (const [id, at] of this.ids) if (at < oldest) this.ids.delete(id);
  }
}

/** The same, kept in a JSON file replaced atomically, so a restart still drops repeats. */
export class FileDeliveries extends MemoryDeliveries {
  private loaded = false;

  constructor(
    private readonly path: string,
    now: () => number = Date.now,
    ttlMs = DELIVERY_TTL_MS,
    private readonly onCorrupt: (path: string) => void = () => undefined,
  ) {
    super(now, ttlMs);
  }

  override async has(id: string): Promise<boolean> {
    await this.load();
    return super.has(id);
  }

  override async add(id: string): Promise<void> {
    await this.load();
    await super.add(id);
    try {
      await mkdir(dirname(this.path), { recursive: true });
      const temp = `${this.path}.tmp`;
      await writeFile(temp, `${JSON.stringify(Object.fromEntries(this.ids))}\n`);
      await rename(temp, this.path);
    } catch (error) {
      // Kept in memory, so a repeat is still dropped until a restart.
      throw new Error(`could not write ${this.path}: ${reason(error)}`, { cause: error });
    }
  }

  private async load(): Promise<void> {
    if (this.loaded) return;
    let text;
    try {
      text = await readFile(this.path, "utf8");
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT")
        throw new Error(`could not read ${this.path}: ${reason(error)}`, { cause: error });
      text = "{}";
    }
    let value: unknown;
    try {
      value = JSON.parse(text);
    } catch {
      // Truncated (a full disk) or edited by hand: start empty rather than
      // fail every delivery. A repeat in the next 7 days is then handled
      // again, which the intake makes a no-op.
      this.onCorrupt(this.path);
      value = {};
    }
    if (typeof value === "object" && value !== null) {
      for (const [id, at] of Object.entries(value))
        if (typeof at === "number") this.ids.set(id, at);
    }
    this.loaded = true;
  }
}

/** What one delivery came to. */
export type Outcome =
  | { kind: "handled"; issue: number; action: Action }
  | { kind: "duplicate" }
  | { kind: "ignored"; reason: string }
  | { kind: "skipped"; reason: string };

export interface Reply {
  status: number;
  body: { ok: true; outcome: Outcome } | { ok: false; error: string };
}

export interface WebhookOptions {
  secret: string;
  /** `owner/repo`: deliveries for any other repository are ignored. */
  repo: string;
  /** The App's bot account, whose events are skipped; null with a token. */
  botLogin: string | null;
  deliveries: DeliveryStore;
  /** The issue as GitHub has it now, or null if it is gone. */
  readIssue: (number: number) => Promise<Issue | null>;
  /** Hand the issue to the intake; shares `serial` with the poller. */
  handle: (issue: Issue) => Promise<Action>;
  serial: Serial;
  log?: (line: string) => void;
}

interface Payload {
  action?: string;
  repository?: { full_name?: string };
  sender?: { login?: string };
  issue?: RestIssue & { pull_request?: unknown };
  label?: { name?: string };
  comment?: { body?: string | null };
}

export class Webhook {
  private readonly log: (line: string) => void;

  constructor(private readonly options: WebhookOptions) {
    this.log = options.log ?? (() => undefined);
  }

  /** One delivery: its headers (lower case) and raw body. */
  async receive(headers: Record<string, string | undefined>, raw: Buffer): Promise<Reply> {
    if (!signatureMatches(this.options.secret, raw, headers["x-hub-signature-256"])) {
      return { status: 401, body: { ok: false, error: "missing or bad X-Hub-Signature-256" } };
    }
    const delivery = headers["x-github-delivery"];
    const event = headers["x-github-event"];
    if (delivery === undefined || delivery === "" || event === undefined) {
      return {
        status: 400,
        body: { ok: false, error: "X-GitHub-Delivery and X-GitHub-Event are required" },
      };
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw.toString("utf8"));
    } catch {
      return { status: 400, body: { ok: false, error: "the body is not JSON" } };
    }
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
      return { status: 400, body: { ok: false, error: "the body is not a JSON object" } };
    }
    const payload = parsed as Payload;

    // In line with the poller, so the duplicate check and the handling of
    // one delivery cannot interleave with another's.
    return this.options.serial.run(async (): Promise<Reply> => {
      let seen: boolean;
      try {
        seen = await this.options.deliveries.has(delivery);
      } catch (error) {
        // Nothing was handled: a redelivery once the file is readable is safe.
        this.log(
          `delivery ${delivery} (${event}) not handled: the delivery ids could not be read ` +
            `(${reason(error)}); fix the file or WEBHOOK_DELIVERIES, then redeliver it`,
        );
        return {
          status: 500,
          body: { ok: false, error: "the delivery ids could not be read; redeliver to retry" },
        };
      }
      if (seen) {
        return { status: 200, body: { ok: true, outcome: { kind: "duplicate" } } };
      }
      let outcome: Outcome;
      try {
        outcome = await this.dispatch(event, payload);
      } catch (error) {
        // Not recorded: GitHub (or a person, from the webhook's page) can redeliver it.
        this.log(`delivery ${delivery} (${event}) failed: ${reason(error)}`);
        return {
          status: 500,
          body: { ok: false, error: "handling failed; redeliver to retry" },
        };
      }
      try {
        await this.options.deliveries.add(delivery);
      } catch (error) {
        // The delivery was handled, so GitHub gets its 200: asking for a
        // redelivery would only repeat work. The id is missing from the file,
        // so after a restart a redelivery of it is handled again, which the
        // intake's idempotency key turns into a no-op.
        this.log(
          `delivery ${delivery} (${event}) was handled, but its id was not saved ` +
            `(${reason(error)}). A redelivery of it after a restart is handled again, ` +
            `which changes nothing; check the disk and WEBHOOK_DELIVERIES`,
        );
      }
      if (outcome.kind === "handled")
        this.log(`delivery ${delivery}: #${outcome.issue} ${outcome.action.kind}`);
      return { status: 200, body: { ok: true, outcome } };
    });
  }

  private async dispatch(event: string, payload: Payload): Promise<Outcome> {
    if (event === "ping") return { kind: "ignored", reason: "ping" };
    if (event !== "issues" && event !== "issue_comment")
      return { kind: "ignored", reason: `event ${event}` };
    const repo = payload.repository?.full_name;
    if (repo?.toLowerCase() !== this.options.repo.toLowerCase()) {
      return { kind: "ignored", reason: `repository ${repo ?? "missing"}` };
    }
    const bot = this.options.botLogin;
    if (bot !== null && payload.sender?.login === bot) {
      return { kind: "skipped", reason: "sent by the intake's own bot account" };
    }
    if (event === "issue_comment") {
      if (payload.comment?.body?.startsWith(STATUS_MARKER)) {
        return { kind: "skipped", reason: "the intake's own status comment" };
      }
      return { kind: "ignored", reason: "comments do not change a task" };
    }
    // The write-back's own label changes.
    const label = payload.label?.name;
    if (
      (payload.action === "labeled" || payload.action === "unlabeled") &&
      label?.startsWith(LABEL_PREFIX)
    ) {
      return { kind: "skipped", reason: `the write-back's own label ${label}` };
    }
    const issue = payload.issue;
    if (issue === undefined || typeof issue.number !== "number") {
      return { kind: "ignored", reason: "no issue in the payload" };
    }
    if (issue.pull_request !== undefined) return { kind: "ignored", reason: "a pull request" };

    // The payload is GitHub's (the signature says so) but may be stale;
    // the issue as it is now decides. A deleted issue wants no task.
    const now = await this.options.readIssue(issue.number);
    const current = now ?? { ...toIssue(issue), state: "closed" as const };
    return { kind: "handled", issue: issue.number, action: await this.options.handle(current) };
  }
}

/** Serve `webhook` at POST /github/webhook; resolves once listening. */
export async function listen(webhook: Webhook, port: number, host: string): Promise<Server> {
  const server = createServer((request, response) => {
    const send = (status: number, body: unknown) => {
      response.writeHead(status, { "content-type": "application/json" });
      response.end(JSON.stringify(body));
    };
    // Answer 413, then drop the rest of the upload once the answer is out.
    const tooLarge = () => {
      response.setHeader("connection", "close");
      response.once("finish", () => request.destroy());
      send(413, { ok: false, error: `body over ${MAX_BODY_BYTES} bytes` });
    };
    const path = (request.url ?? "").split("?")[0];
    if (path !== WEBHOOK_PATH) {
      send(404, { ok: false, error: "not found" });
      return;
    }
    if (request.method !== "POST") {
      response.setHeader("allow", "POST");
      send(405, { ok: false, error: "POST only" });
      return;
    }
    // Over the limit by its own account: refuse before reading any of it.
    if (Number(request.headers["content-length"] ?? 0) > MAX_BODY_BYTES) {
      tooLarge();
      return;
    }
    readBody(request)
      .then(async (raw) => {
        if (raw === null) {
          tooLarge();
          return;
        }
        const headers: Record<string, string | undefined> = {};
        for (const [name, value] of Object.entries(request.headers)) {
          headers[name] = Array.isArray(value) ? value[0] : value;
        }
        const reply = await webhook.receive(headers, raw);
        send(reply.status, reply.body);
      })
      .catch(() => {
        if (!response.headersSent) send(500, { ok: false, error: "internal error" });
      });
  });
  // A slow sender cannot hold a socket open for long before it is checked.
  server.requestTimeout = REQUEST_TIMEOUT_MS;
  server.headersTimeout = REQUEST_TIMEOUT_MS;
  await new Promise<void>((done, fail) => {
    server.once("error", fail);
    server.listen(port, host, () => {
      server.off("error", fail);
      done();
    });
  });
  return server;
}

/** The raw body, or null as soon as it passes MAX_BODY_BYTES (the rest is not read). */
function readBody(request: IncomingMessage): Promise<Buffer | null> {
  return new Promise((done, fail) => {
    const chunks: Buffer[] = [];
    let size = 0;
    const onData = (chunk: Buffer) => {
      size += chunk.length;
      if (size > MAX_BODY_BYTES) {
        request.off("data", onData);
        request.pause();
        done(null);
        return;
      }
      chunks.push(chunk);
    };
    request.on("data", onData);
    request.on("end", () => {
      done(Buffer.concat(chunks));
    });
    request.on("error", fail);
  });
}

function reason(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
