// The intake's configuration: the board's URL and a connector:github token,
// the repository, and the GitHub App's id and private key.

import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { splitRepo } from "./github.js";

export interface Config {
  boardUrl: string;
  boardToken: string;
  /** `owner/repo`. */
  repo: string;
  appId: string;
  privateKey: string;
  installationId?: number;
  githubApiUrl?: string;
  /** Overrides the bot account read from `GET /app`. */
  botLogin?: string;
  /** The poll cursor's file. */
  statePath: string;
  pollSeconds: number;
  once: boolean;
}

export const DEFAULT_POLL_SECONDS = 180;
export const DEFAULT_STATE = ".github-intake-state.json";

export const USAGE = `Usage: github-intake [--once] [--poll-seconds N]

Turns labelled GitHub issues into board tasks. Each task type whose policy
has an intake block (intake: { github: { label: ... } }) takes the issues
carrying that label. Stop it with Ctrl-C.

Environment:
  BOARD_URL                    the board's base URL (required)
  BOARD_TOKEN                  a connector token, from board worker register --kind connector (required)
  GITHUB_REPO                  owner/repo to read issues from (required)
  GITHUB_APP_ID                the GitHub App's id (required)
  GITHUB_APP_PRIVATE_KEY       the App's private key, PEM (or GITHUB_APP_PRIVATE_KEY_FILE)
  GITHUB_APP_PRIVATE_KEY_FILE  a file holding the App's private key
  GITHUB_INSTALLATION_ID       the App's installation on the repo (default: looked up)
  GITHUB_API_URL               default https://api.github.com
  GITHUB_BOT_LOGIN             the App's bot account (default: <app slug>[bot])
  INTAKE_STATE                 the poll cursor's file (default ${DEFAULT_STATE})

Options:
  --once            poll once and exit
  --poll-seconds N  seconds between polls (default ${DEFAULT_POLL_SECONDS})`;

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
  try {
    new URL(boardUrl);
  } catch {
    throw new ConfigError(`BOARD_URL is not a URL: ${boardUrl}`);
  }
  const boardToken = required("BOARD_TOKEN");
  const repo = required("GITHUB_REPO");
  try {
    splitRepo(repo);
  } catch {
    throw new ConfigError(`GITHUB_REPO must be owner/repo, got ${repo}`);
  }
  const appId = required("GITHUB_APP_ID");

  let privateKey = env.GITHUB_APP_PRIVATE_KEY?.trim();
  const keyFile = env.GITHUB_APP_PRIVATE_KEY_FILE?.trim();
  if (!privateKey && keyFile) {
    try {
      privateKey = readFileSync(resolve(cwd, keyFile), "utf8").trim();
    } catch (error) {
      throw new ConfigError(`cannot read GITHUB_APP_PRIVATE_KEY_FILE: ${String(error)}`);
    }
  }
  if (!privateKey) {
    throw new ConfigError("GITHUB_APP_PRIVATE_KEY or GITHUB_APP_PRIVATE_KEY_FILE is not set");
  }
  // A key pasted into one line of an .env file keeps its newlines as \n.
  privateKey = privateKey.replace(/\\n/g, "\n");

  const config: Config = {
    boardUrl,
    boardToken,
    repo,
    appId,
    privateKey,
    statePath: resolve(cwd, env.INTAKE_STATE?.trim() || DEFAULT_STATE),
    pollSeconds: DEFAULT_POLL_SECONDS,
    once: false,
  };
  const installation = env.GITHUB_INSTALLATION_ID?.trim();
  if (installation) {
    const id = Number(installation);
    if (!Number.isSafeInteger(id) || id < 1) {
      throw new ConfigError(`GITHUB_INSTALLATION_ID must be a number, got ${installation}`);
    }
    config.installationId = id;
  }
  const api = env.GITHUB_API_URL?.trim();
  if (api) config.githubApiUrl = api;
  const bot = env.GITHUB_BOT_LOGIN?.trim();
  if (bot) config.botLogin = bot;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--once") {
      config.once = true;
    } else if (arg === "--poll-seconds") {
      const n = Number(argv[++i]);
      if (!Number.isInteger(n) || n < 10) {
        throw new ConfigError("--poll-seconds needs a whole number of at least 10");
      }
      config.pollSeconds = n;
    } else {
      throw new ConfigError(`unknown argument ${String(arg)}`);
    }
  }
  return config;
}
