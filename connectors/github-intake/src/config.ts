// The intake's configuration: the board's URL and a connector:github token,
// the repository, how to sign in to GitHub (a token, or a GitHub App's id
// and private key), and the webhook's port and secret.

import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { boardUrlProblem, tokenFrom, truthy } from "./board-url.js";
import { splitRepo, type GitHubAuth } from "./github.js";

export interface Config {
  boardUrl: string;
  boardToken: string;
  /** `owner/repo`. */
  repo: string;
  auth: GitHubAuth;
  githubApiUrl?: string;
  /** The `X-GitHub-Api-Version` to send, for a GitHub Enterprise Server. */
  githubApiVersion?: string;
  /** Overrides the bot account read from `GET /app`. */
  botLogin?: string;
  /** The poll cursor's file. */
  statePath: string;
  pollSeconds: number;
  once: boolean;
  /** The webhook receiver; absent when no port is set. */
  webhook?: { port: number; host: string; secret: string; deliveriesPath: string };
  /** Seconds between write-back passes; 0 turns the write-back off. */
  writeBackSeconds: number;
  /**
   * The base of task links in status comments, as BOARD_PUBLIC_URL gave it.
   * Absent, or a loopback address, the comments name the task id only.
   */
  boardPublicUrl?: string;
}

export const DEFAULT_POLL_SECONDS = 180;
export const DEFAULT_STATE = ".github-intake-state.json";
export const DEFAULT_DELIVERIES = ".github-intake-deliveries.json";
export const DEFAULT_WRITE_BACK_SECONDS = 30;
export const DEFAULT_WEBHOOK_HOST = "127.0.0.1";

export const USAGE = `Usage: github-intake [--once] [--poll-seconds N] [--webhook-port N] [--write-back-seconds N]
       github-intake --check

Turns labelled GitHub issues into board tasks, and writes each task's
status back to its issue. Each task type whose policy has an intake block
(intake: { github: { label: ... } }) takes the issues carrying that label.
Issues arrive through the poller, and through the webhook when a port is
set. Stop it with Ctrl-C.

Environment:
  BOARD_URL                    the board's base URL (required)
  BOARD_TOKEN                  a connector token, from board worker register --kind connector (required,
                               unless BOARD_TOKEN_FILE is set)
  BOARD_TOKEN_FILE             a file holding the token, as board worker join writes it
  BOARD_INSECURE               1: allow a plain http:// BOARD_URL that is not this machine
  BOARD_PUBLIC_URL             the base of task links in status comments (default: no link;
                               a loopback address such as 127.0.0.1 gives no link either)
  GITHUB_REPO                  owner/repo to read issues from (required)

  Sign in to GitHub with a token, or as a GitHub App (one of the two):
  GITHUB_TOKEN                 a fine-grained token for the repo with Issues: read and write
  GITHUB_APP_ID                the GitHub App's id
  GITHUB_APP_PRIVATE_KEY       the App's private key, PEM (or GITHUB_APP_PRIVATE_KEY_FILE)
  GITHUB_APP_PRIVATE_KEY_FILE  a file holding the App's private key
  GITHUB_INSTALLATION_ID       the App's installation on the repo (default: looked up)
  GITHUB_BOT_LOGIN             the App's bot account (default: <app slug>[bot])

  GITHUB_API_URL               default https://api.github.com
  GITHUB_API_VERSION           the REST API version to ask for (default 2026-03-10 on
                               github.com; on another GITHUB_API_URL, the server's default)
  INTAKE_STATE                 the poll cursor's file (default ${DEFAULT_STATE})
  WEBHOOK_PORT                 serve POST /github/webhook on this port (default: no webhook)
  WEBHOOK_HOST                 the address to listen on (default ${DEFAULT_WEBHOOK_HOST})
  WEBHOOK_SECRET               the webhook's secret (or WEBHOOK_SECRET_FILE); required with a port
  WEBHOOK_DELIVERIES           the delivery ids' file (default ${DEFAULT_DELIVERIES})
  OTEL_EXPORTER_OTLP_ENDPOINT  an OTLP collector, such as http://127.0.0.1:4318: each run the
                               intake creates is one trace, rooted in its span (off when unset)

Options:
  --check                 sign in to GitHub, print the account and what it may do,
                          read one page of issues and exit; writes nothing, needs no board
  --once                  poll once, write back once and exit
  --insecure              same as BOARD_INSECURE=1
  --poll-seconds N        seconds between polls (default ${DEFAULT_POLL_SECONDS})
  --webhook-port N        as WEBHOOK_PORT
  --write-back-seconds N  seconds between write-back passes (default ${DEFAULT_WRITE_BACK_SECONDS}; 0: off)`;

export class ConfigError extends Error {
  override readonly name = "ConfigError";
}

export function loadConfig(
  env: Record<string, string | undefined>,
  argv: readonly string[],
  cwd: string,
): Config {
  const required = (name: string): string => {
    const value = env[name]?.trim();
    if (!value) throw new ConfigError(`${name} is not set`);
    return value;
  };
  const boardUrl = required("BOARD_URL");
  const insecure = truthy(env.BOARD_INSECURE) || argv.includes("--insecure");
  const problem = boardUrlProblem(boardUrl, insecure);
  if (problem) throw new ConfigError(problem);
  let boardToken: string | undefined;
  try {
    boardToken = tokenFrom(env);
  } catch (err) {
    throw new ConfigError((err as Error).message);
  }
  if (!boardToken) throw new ConfigError("BOARD_TOKEN is not set (nor BOARD_TOKEN_FILE)");
  const github = loadGitHubConfig(env, cwd);
  const secret = secretFrom(env, cwd, "WEBHOOK_SECRET");

  const config: Config = {
    ...github,
    boardUrl,
    boardToken,
    statePath: resolve(cwd, env.INTAKE_STATE?.trim() || DEFAULT_STATE),
    pollSeconds: DEFAULT_POLL_SECONDS,
    once: false,
    writeBackSeconds: DEFAULT_WRITE_BACK_SECONDS,
  };
  const publicUrl = env.BOARD_PUBLIC_URL?.trim();
  if (publicUrl) {
    let parsed: URL;
    try {
      parsed = new URL(publicUrl);
    } catch {
      throw new ConfigError(`BOARD_PUBLIC_URL is not a URL: ${publicUrl}`);
    }
    if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
      throw new ConfigError(`BOARD_PUBLIC_URL must be http or https, got ${publicUrl}`);
    }
    // It is printed on public issues: no credentials, and only a base that
    // `/tasks/<id>` can follow.
    if (parsed.username !== "" || parsed.password !== "") {
      throw new ConfigError("BOARD_PUBLIC_URL must not carry a user name or password");
    }
    if (parsed.search !== "" || parsed.hash !== "") {
      throw new ConfigError("BOARD_PUBLIC_URL must not have a query or a fragment");
    }
    config.boardPublicUrl = publicUrl;
  }
  let port = env.WEBHOOK_PORT?.trim()
    ? portNumber(env.WEBHOOK_PORT.trim(), "WEBHOOK_PORT")
    : undefined;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--once") {
      config.once = true;
    } else if (arg === "--insecure") {
      // Read above, with BOARD_INSECURE.
    } else if (arg === "--poll-seconds") {
      const n = Number(argv[++i]);
      if (!Number.isInteger(n) || n < 10) {
        throw new ConfigError("--poll-seconds needs a whole number of at least 10");
      }
      config.pollSeconds = n;
    } else if (arg === "--webhook-port") {
      port = portNumber(argv[++i] ?? "", "--webhook-port");
    } else if (arg === "--write-back-seconds") {
      const n = Number(argv[++i]);
      if (!Number.isInteger(n) || n < 0 || (n > 0 && n < 5)) {
        throw new ConfigError("--write-back-seconds needs 0 (off) or a whole number of at least 5");
      }
      config.writeBackSeconds = n;
    } else {
      throw new ConfigError(`unknown argument ${String(arg)}`);
    }
  }
  if (port !== undefined) {
    if (secret === undefined) {
      throw new ConfigError("the webhook needs WEBHOOK_SECRET or WEBHOOK_SECRET_FILE");
    }
    if (secret.length < 16) throw new ConfigError("WEBHOOK_SECRET must be at least 16 characters");
    config.webhook = {
      port,
      host: env.WEBHOOK_HOST?.trim() || DEFAULT_WEBHOOK_HOST,
      secret,
      deliveriesPath: resolve(cwd, env.WEBHOOK_DELIVERIES?.trim() || DEFAULT_DELIVERIES),
    };
  }
  return config;
}

/** The GitHub settings alone, for `--check`: no board, no webhook. */
export function loadGitHubConfig(
  env: Record<string, string | undefined>,
  cwd: string,
): Pick<Config, "repo" | "auth" | "githubApiUrl" | "githubApiVersion" | "botLogin"> {
  const repo = env.GITHUB_REPO?.trim();
  if (!repo) throw new ConfigError("GITHUB_REPO is not set");
  try {
    splitRepo(repo);
  } catch {
    throw new ConfigError(`GITHUB_REPO must be owner/repo, got ${repo}`);
  }
  const config: Pick<Config, "repo" | "auth" | "githubApiUrl" | "githubApiVersion" | "botLogin"> = {
    repo,
    auth: githubAuth(env, cwd),
  };
  const api = env.GITHUB_API_URL?.trim();
  if (api) config.githubApiUrl = api;
  const version = env.GITHUB_API_VERSION?.trim();
  if (version) {
    if (!/^\d{4}-\d{2}-\d{2}$/.test(version)) {
      throw new ConfigError(`GITHUB_API_VERSION must be a date such as 2022-11-28, got ${version}`);
    }
    config.githubApiVersion = version;
  }
  const bot = env.GITHUB_BOT_LOGIN?.trim();
  if (bot) {
    if (config.auth.kind === "token") {
      // A token acts as a person: skipping their events would skip the
      // labels they set. Its own writes are told apart by their markers.
      throw new ConfigError("GITHUB_BOT_LOGIN goes with a GitHub App, not with GITHUB_TOKEN");
    }
    config.botLogin = bot;
  }
  return config;
}

/** A token, or a GitHub App's id and key: exactly one of the two. */
function githubAuth(env: Record<string, string | undefined>, cwd: string): GitHubAuth {
  const token = env.GITHUB_TOKEN?.trim();
  const appId = env.GITHUB_APP_ID?.trim();
  if (token && appId) throw new ConfigError("set GITHUB_TOKEN or GITHUB_APP_ID, not both");
  if (token) return { kind: "token", token };
  if (!appId) throw new ConfigError("GITHUB_TOKEN or GITHUB_APP_ID is not set");

  let privateKey = secretFrom(env, cwd, "GITHUB_APP_PRIVATE_KEY");
  if (!privateKey) {
    throw new ConfigError("GITHUB_APP_PRIVATE_KEY or GITHUB_APP_PRIVATE_KEY_FILE is not set");
  }
  // A key pasted into one line of an .env file keeps its newlines as \n.
  privateKey = privateKey.replace(/\\n/g, "\n");
  const auth: GitHubAuth = { kind: "app", appId, privateKey };
  const installation = env.GITHUB_INSTALLATION_ID?.trim();
  if (installation) {
    const id = Number(installation);
    if (!Number.isSafeInteger(id) || id < 1) {
      throw new ConfigError(`GITHUB_INSTALLATION_ID must be a number, got ${installation}`);
    }
    auth.installationId = id;
  }
  return auth;
}

/** NAME, or the contents of the file NAME_FILE names. */
function secretFrom(
  env: Record<string, string | undefined>,
  cwd: string,
  name: string,
): string | undefined {
  const value = env[name]?.trim();
  if (value) return value;
  const file = env[`${name}_FILE`]?.trim();
  if (!file) return undefined;
  try {
    return readFileSync(resolve(cwd, file), "utf8").trim() || undefined;
  } catch (error) {
    throw new ConfigError(`cannot read ${name}_FILE: ${String(error)}`);
  }
}

function portNumber(text: string, name: string): number {
  const n = Number(text);
  if (!Number.isInteger(n) || n < 1 || n > 65535)
    throw new ConfigError(`${name} must be a port number, got ${text}`);
  return n;
}
