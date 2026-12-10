// magent-mcp --http: the same tools over Streamable HTTP (design decision
// 12, point 6), for a board on this machine or the local network, such as
// the Compose Quickstart's.
//
// The server holds no token of its own. Each client sends its copilot
// worker's token as `Authorization: Bearer <token>`, and every board call
// for that request goes out with it, so the board's rules apply to each
// person as they do over stdio.
//
// The SDK builds a fresh McpServer for every HTTP request, so what must
// outlive one (the copilot check, and the claims with their heartbeats)
// lives in a Session per token. A token that sends nothing for --idle-minutes
// has its heartbeats stopped: its leases expire on the board and the sweeper
// puts the tasks back, as when a stdio session ends.

import { createHash } from "node:crypto";
import { createServer as createHttpServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import type { ReadableStream as NodeReadableStream } from "node:stream/web";

import { createMcpHandler } from "@modelcontextprotocol/server";

import { BoardClient } from "./board.js";
import type { HttpConfig } from "./config.js";
import { Session, serverFor } from "./server.js";

/** The MCP endpoint's path. */
export const MCP_PATH = "/mcp";
/** A liveness check for Compose and load balancers: no token, no board call. */
export const HEALTH_PATH = "/health";
/** At most this many tokens hold a session at once; a new one beyond it gets 503. */
export const MAX_SESSIONS = 256;

interface Entry {
  session: Session;
  /** A short, non-secret name for the token in logs: its hash's first characters. */
  name: string;
  lastUsed: number;
}

export interface HttpServerHandle {
  /** The MCP endpoint, such as http://127.0.0.1:7800/mcp. */
  url: string;
  /** Stop listening, end the requests in flight, and stop every heartbeat. */
  close(): Promise<void>;
}

export interface HttpOptions {
  log?: (line: string) => void;
  /** For tests: what "now" is when sweeping idle sessions. */
  now?: () => number;
  /** For tests: the board client for a token. */
  boardFor?: (token: string) => BoardClient;
}

/** Serve the tools over Streamable HTTP until `close()`. */
export async function serveHttp(config: HttpConfig, options: HttpOptions = {}): Promise<HttpServerHandle> {
  const log = options.log ?? (() => undefined);
  const now = options.now ?? Date.now;
  const boardFor = options.boardFor ?? ((token: string) => new BoardClient({ url: config.boardUrl, token }));
  const sessions = new Map<string, Entry>();
  const allowed = new Set(config.allowedOrigins);

  const handler = createMcpHandler(
    (ctx) => {
      // fetch() below passes the token only after finding its session.
      const entry = sessions.get(keyOf(ctx.authInfo?.token ?? ""));
      if (entry === undefined) throw new Error("no session for this request's token");
      return serverFor(entry.session, { log });
    },
    {
      onerror: (error) => {
        log(`request failed: ${error.message}`);
      },
    },
  );

  /** The token's session, made on its first request; undefined when there is no room. */
  function sessionOf(token: string): Entry | undefined {
    const key = keyOf(token);
    let entry = sessions.get(key);
    if (entry === undefined) {
      if (sessions.size >= MAX_SESSIONS) return undefined;
      const name = key.slice(0, 8);
      entry = {
        session: new Session(boardFor(token), (line) => {
          log(`[${name}] ${line}`);
        }),
        name,
        lastUsed: now(),
      };
      sessions.set(key, entry);
    }
    entry.lastUsed = now();
    return entry;
  }

  async function sweep(): Promise<void> {
    const cutoff = now() - config.idleMs;
    for (const [key, entry] of sessions) {
      if (entry.lastUsed > cutoff) continue;
      sessions.delete(key);
      const claims = entry.session.leases.list().length;
      if (claims > 0) log(`[${entry.name}] idle: stopped the heartbeats of ${claims} claim(s); the leases will expire`);
      await entry.session.close();
    }
  }
  const sweeper = setInterval(
    () => {
      void sweep();
    },
    Math.min(60_000, Math.max(1_000, Math.floor(config.idleMs / 4))),
  );
  sweeper.unref();

  async function serve(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const path = new URL(req.url ?? "/", "http://localhost").pathname;
    if (path === HEALTH_PATH && (req.method === "GET" || req.method === "HEAD")) {
      reply(res, 200, { status: "ok" });
      return;
    }
    if (path !== MCP_PATH) {
      reply(res, 404, { error: `not found: the MCP endpoint is ${MCP_PATH}` });
      return;
    }

    // A browser page must not drive the server on its user's behalf (DNS
    // rebinding included): only the origins --allow-origin names may call.
    const origin = req.headers.origin;
    if (origin !== undefined && !allowed.has(origin)) {
      reply(res, 403, { error: "this origin is not allowed: start magent-mcp with --allow-origin <origin>" });
      return;
    }
    const token = bearer(req.headers.authorization);
    if (token === undefined) {
      res.setHeader("WWW-Authenticate", 'Bearer realm="magent-mcp"');
      reply(res, 401, { error: "send your copilot worker's token as Authorization: Bearer <token>" });
      return;
    }
    const entry = sessionOf(token);
    if (entry === undefined) {
      res.setHeader("Retry-After", "60");
      reply(res, 503, { error: "too many tokens hold a session on this server; try again later" });
      return;
    }

    // A client that goes away aborts its request, and any stream with it.
    const abort = new AbortController();
    res.on("close", () => {
      if (!res.writableFinished) abort.abort();
    });
    const response = await handler.fetch(toRequest(req, abort.signal), {
      authInfo: { token, clientId: "magent-copilot", scopes: [] },
    });
    entry.lastUsed = now();
    await send(res, response);
  }

  const http = createHttpServer((req, res) => {
    serve(req, res).catch((error: unknown) => {
      log(`request failed: ${String(error)}`);
      if (!res.headersSent) reply(res, 500, { error: "internal error" });
      else res.destroy();
    });
  });
  await new Promise<void>((resolve, reject) => {
    http.once("error", reject);
    http.listen(config.port, config.host, () => {
      http.off("error", reject);
      resolve();
    });
  });
  const address = http.address() as AddressInfo;
  const host = address.family === "IPv6" ? `[${address.address}]` : address.address;

  return {
    url: `http://${host}:${address.port}${MCP_PATH}`,
    async close() {
      clearInterval(sweeper);
      const closed = new Promise<void>((resolve) => {
        http.close(() => {
          resolve();
        });
      });
      http.closeAllConnections();
      await handler.close();
      await Promise.all([...sessions.values()].map((e) => e.session.close()));
      sessions.clear();
      await closed;
    },
  };
}

/** Sessions are found by the token's hash, so the map holds no token as a key. */
function keyOf(token: string): string {
  return createHash("sha256").update(token).digest("hex");
}

/** The token from `Authorization: Bearer <token>`, if that is what was sent. */
export function bearer(header: string | undefined): string | undefined {
  const match = /^Bearer[ \t]+([^\s]+)[ \t]*$/i.exec(header ?? "");
  return match?.[1];
}

function reply(res: ServerResponse, status: number, body: Record<string, unknown>): void {
  res.writeHead(status, { "Content-Type": "application/json" });
  res.end(JSON.stringify(body));
}

/** A Node request as the web-standard Request the SDK's handler takes. */
function toRequest(req: IncomingMessage, signal: AbortSignal): Request {
  const headers = new Headers();
  for (const [name, value] of Object.entries(req.headers)) {
    if (value === undefined) continue;
    for (const v of Array.isArray(value) ? value : [value]) headers.append(name, v);
  }
  const init: RequestInit & { duplex?: "half" } = { method: req.method ?? "GET", headers, signal };
  if (req.method !== "GET" && req.method !== "HEAD") {
    init.body = Readable.toWeb(req) as ReadableStream<Uint8Array>;
    init.duplex = "half";
  }
  // The path is all the handler needs; a Host header is the client's to choose.
  return new Request(new URL(req.url ?? "/", "http://localhost"), init);
}

/** Write the SDK's Response back, streaming an SSE body as it comes. */
async function send(res: ServerResponse, response: Response): Promise<void> {
  const headers: Record<string, string> = {};
  response.headers.forEach((value, name) => {
    headers[name] = value;
  });
  res.writeHead(response.status, headers);
  if (response.body === null) {
    res.end();
    return;
  }
  res.flushHeaders();
  try {
    await pipeline(Readable.fromWeb(response.body as NodeReadableStream<Uint8Array>), res);
  } catch (error) {
    // The client went away mid-stream: nothing left to answer.
    if (!res.destroyed) throw error;
  }
}
