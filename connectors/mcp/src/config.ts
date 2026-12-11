// The server's configuration: the board's URL, and how Claude reaches the
// server. Over stdio (the default) Claude Code or Claude Desktop starts it
// with a copilot worker's token in BOARD_TOKEN. With --http it serves
// Streamable HTTP, and each client sends its own copilot token in the
// Authorization header, so the server holds no token of its own.

import { boardUrlProblem, tokenFrom, truthy } from "./board-url.js";

export interface StdioConfig {
  transport: "stdio";
  boardUrl: string;
  boardToken: string;
  /** The session's claims are let go after this long without a tool call. */
  idleMs: number;
}

export interface HttpConfig {
  transport: "http";
  boardUrl: string;
  /** The address to listen on: 127.0.0.1 unless --host says otherwise. */
  host: string;
  port: number;
  /** Browser origins allowed to call the server; a request from any other is refused. */
  allowedOrigins: string[];
  /** A token's claims are let go after this long without a request from it. */
  idleMs: number;
}

export type Config = StdioConfig | HttpConfig;

export const DEFAULT_HOST = "127.0.0.1";
export const DEFAULT_PORT = 7800;
export const DEFAULT_IDLE_MINUTES = 60;

export const USAGE = `Usage: magent-mcp [--idle-minutes <n>] [--http [--host <address>] [--port <port>]
                   [--allow-origin <origin>]...]

An MCP server that lets Claude Code or Claude Desktop work a MAgent board as
your copilot worker.

By default it speaks stdio: Claude starts it, it reads requests on stdin,
answers on stdout and logs to stderr. With --http it serves Streamable HTTP
at http://<host>:<port>/mcp instead, for a board on your machine or local
network; each client sends its copilot token as "Authorization: Bearer <token>".

Environment:
  BOARD_URL    the board's base URL, such as http://127.0.0.1:7700 (required)
  BOARD_TOKEN  a copilot worker's token (required over stdio, refused with
               --http; or BOARD_TOKEN_FILE, a file holding it), from
               board worker register --id <you>-copilot --kind copilot --owner <you> --can <type>
  BOARD_INSECURE  1: allow a plain http:// BOARD_URL that is not this machine
  NODE_EXTRA_CA_CERTS  the board's certificate authority, as board worker join pinned it
  MAGENT_CLAIM_DIR  where a claim leaves .magent/claim.json for board transcript
               hook, over stdio (default: the directory Claude starts the server in)
  OTEL_EXPORTER_OTLP_ENDPOINT  an OTLP collector, such as http://127.0.0.1:4318: tools
               that create, claim, submit or release a task are spans in the
               run's trace (off when unset)

Options:
  --http                serve Streamable HTTP instead of stdio
  --host <address>      the address to listen on (default ${DEFAULT_HOST}; 0.0.0.0 in a container)
  --port <port>         the port to listen on (default ${DEFAULT_PORT})
  --allow-origin <o>    a browser origin allowed to call the server, such as
                        http://localhost:6274 for MCP Inspector; repeat for more.
                        Requests without an Origin header are always allowed.
  --insecure            same as BOARD_INSECURE=1
  --idle-minutes <n>    let the claims go after n minutes without a tool call:
                        over stdio the session's, over HTTP each token's
                        (default ${DEFAULT_IDLE_MINUTES}). Their heartbeats stop,
                        the leases expire and the tasks go back to the queue.
  --help                print this and exit`;

export class ConfigError extends Error {
  override readonly name = "ConfigError";
}

/** The config, or `"help"` for --help. */
export function loadConfig(env: Record<string, string | undefined>, argv: readonly string[]): Config | "help" {
  let http = false;
  let host: string | undefined;
  let port: number | undefined;
  let idleMinutes: number | undefined;
  let insecure = truthy(env.BOARD_INSECURE);
  const allowedOrigins: string[] = [];
  const httpOnly: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i] as string;
    const value = (): string => {
      const next = argv[i + 1];
      if (next === undefined || next.startsWith("--")) throw new ConfigError(`${arg} needs a value`);
      i++;
      return next;
    };
    switch (arg) {
      case "--help":
      case "-h":
        return "help";
      case "--http":
        http = true;
        break;
      case "--host":
        host = value();
        httpOnly.push(arg);
        break;
      case "--port":
        port = wholeNumber(arg, value(), 0, 65535);
        httpOnly.push(arg);
        break;
      case "--allow-origin":
        allowedOrigins.push(origin(value()));
        httpOnly.push(arg);
        break;
      case "--insecure":
        insecure = true;
        break;
      case "--idle-minutes":
        idleMinutes = wholeNumber(arg, value(), 1, 7 * 24 * 60);
        break;
      default:
        throw new ConfigError(`unknown argument ${arg}`);
    }
  }
  if (!http && httpOnly.length > 0) throw new ConfigError(`${httpOnly[0]} only goes with --http`);

  const boardUrl = boardUrlFrom(env, insecure);
  const idleMs = (idleMinutes ?? DEFAULT_IDLE_MINUTES) * 60_000;
  if (!http) {
    let boardToken: string | undefined;
    try {
      boardToken = tokenFrom(env);
    } catch (err) {
      throw new ConfigError((err as Error).message);
    }
    if (!boardToken) throw new ConfigError("BOARD_TOKEN is not set (nor BOARD_TOKEN_FILE)");
    return { transport: "stdio", boardUrl, boardToken, idleMs };
  }
  // One server, many clients: a token in its environment would let anyone
  // who reaches the port act as that copilot.
  if (env.BOARD_TOKEN?.trim() || env.BOARD_TOKEN_FILE?.trim()) {
    throw new ConfigError(
      "BOARD_TOKEN is for stdio only: over --http each client sends its own copilot token in the Authorization header",
    );
  }
  return {
    transport: "http",
    boardUrl,
    host: host ?? DEFAULT_HOST,
    port: port ?? DEFAULT_PORT,
    allowedOrigins,
    idleMs,
  };
}

function required(env: Record<string, string | undefined>, name: string): string {
  const value = env[name]?.trim();
  if (!value) throw new ConfigError(`${name} is not set`);
  return value;
}

function boardUrlFrom(env: Record<string, string | undefined>, insecure: boolean): string {
  const boardUrl = required(env, "BOARD_URL");
  let parsed: URL;
  try {
    parsed = new URL(boardUrl);
  } catch {
    throw new ConfigError("BOARD_URL is not a URL");
  }
  // Neither message echoes the value, nor its scheme: in `user:pw@host`
  // the scheme is the user name, and the rest may be a password.
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new ConfigError("BOARD_URL must be an http or https URL");
  }
  if (parsed.username !== "" || parsed.password !== "") {
    throw new ConfigError("BOARD_URL must not carry a user name or password: the token goes in BOARD_TOKEN");
  }
  const problem = boardUrlProblem(boardUrl, insecure);
  if (problem) throw new ConfigError(problem);
  return boardUrl;
}

function wholeNumber(flag: string, text: string, min: number, max: number): number {
  const n = /^\d+$/.test(text) ? Number(text) : Number.NaN;
  if (!Number.isSafeInteger(n) || n < min || n > max) {
    throw new ConfigError(`${flag} must be a whole number from ${min} to ${max}`);
  }
  return n;
}

/** An origin as browsers send it: scheme, host and port, nothing else. */
function origin(text: string): string {
  let parsed: URL;
  try {
    parsed = new URL(text);
  } catch {
    throw new ConfigError(`--allow-origin ${text} is not a URL`);
  }
  if (parsed.origin === "null" || parsed.origin !== text.replace(/\/$/, "")) {
    throw new ConfigError(`--allow-origin takes an origin such as http://localhost:6274, not ${text}`);
  }
  return parsed.origin;
}
