// The worker's configuration. It needs only the board's URL and its own
// token; the rest has defaults.

import { DEFAULT_MODEL } from "./claude-drafter.js";

export interface Config {
  boardUrl: string;
  boardToken: string;
  /** The Claude model that drafts the notes. */
  model: string;
  /** The git repository the notes are about. */
  repo: string;
  pollMs: number;
  once: boolean;
}

export const USAGE = `Usage: release-notes-agent [--once] [--poll-ms N] [--repo DIR]

Claims release-notes.draft tasks from the board, drafts them with Claude and
submits them for review. Stop it with Ctrl-C: a task in hand is released.

Environment:
  BOARD_URL            the board's base URL, such as http://127.0.0.1:7700 (required)
  BOARD_TOKEN          this worker's token, from board worker register (required)
  RELEASE_NOTES_MODEL  the Claude model (default ${DEFAULT_MODEL})
  RELEASE_NOTES_REPO   the git repository to read (default: the current directory)

Options:
  --once        work one task (or find none) and exit
  --poll-ms N   wait N ms between claims when nothing is queued (default 5000)
  --repo DIR    same as RELEASE_NOTES_REPO`;

export class ConfigError extends Error {
  override readonly name = "ConfigError";
}

export function loadConfig(
  env: Record<string, string | undefined>,
  argv: readonly string[],
  cwd: string,
): Config {
  const boardUrl = env.BOARD_URL?.trim();
  const boardToken = env.BOARD_TOKEN?.trim();
  if (!boardUrl) throw new ConfigError("BOARD_URL is not set");
  if (!boardToken) throw new ConfigError("BOARD_TOKEN is not set");
  try {
    new URL(boardUrl);
  } catch {
    throw new ConfigError(`BOARD_URL is not a URL: ${boardUrl}`);
  }

  const config: Config = {
    boardUrl,
    boardToken,
    model: env.RELEASE_NOTES_MODEL?.trim() || DEFAULT_MODEL,
    repo: env.RELEASE_NOTES_REPO?.trim() || cwd,
    pollMs: 5000,
    once: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const value = (): string => {
      const next = argv[++i];
      if (next === undefined) throw new ConfigError(`${String(arg)} needs a value`);
      return next;
    };
    switch (arg) {
      case "--once":
        config.once = true;
        break;
      case "--poll-ms": {
        const ms = Number(value());
        if (!Number.isInteger(ms) || ms < 1) throw new ConfigError("--poll-ms must be a positive integer");
        config.pollMs = ms;
        break;
      }
      case "--repo":
        config.repo = value();
        break;
      default:
        throw new ConfigError(`unknown argument: ${String(arg)}`);
    }
  }
  return config;
}
