// The worker's configuration. It needs only the board's URL and its own
// token; the rest has defaults.

import { DEFAULT_CLASSIFY_MODEL, DEFAULT_THRESHOLD } from "./classifier.js";
import { DEFAULT_SUMMARY_MODEL } from "./claude.js";
import { DEFAULT_MODEL } from "./claude-drafter.js";
import { fakeModelsOn } from "./fakes.js";
import { boardUrlProblem, tokenFrom, truthy } from "./board-url.js";
import { ROLE_NAMES, type RoleName } from "./roles.js";

export interface Config {
  boardUrl: string;
  boardToken: string;
  /** Which task type this process works; each role is its own worker. */
  role: RoleName;
  /** The role's Claude model; the planner, which is code, has none, nor has a fake. */
  model?: string;
  /** MAGENT_FAKE_MODELS=1: answer with the fakes, report `<version>+fake`, call no model. */
  fakeModels: boolean;
  /** The git repository the notes are about. */
  repo: string;
  pollMs: number;
  once: boolean;
  /** The classifier's threshold: below it, a step stays a chore. */
  threshold: number;
  /** --copilot: take people's copilot requests first (week 7, day 7). */
  copilot: boolean;
  /** How long a copilot waits on a quiet person before it asks, then leaves. */
  copilotIdleMs: number;
}

export const USAGE = `Usage: release-notes-agent [--role ROLE] [--once] [--poll-ms N] [--repo DIR] [--copilot]

Claims tasks of one type from the board, works them and submits the results.
Stop it with Ctrl-C: a task in hand is released. Roles:

  drafter     release-notes.draft: the notes, with Claude (the default)
  planner     release-notes.run: lists the merged PRs and returns the plan (no model)
  summariser  summarise-pr: one PR's summary, with Claude
  translator  translate: the draft in one language, with Claude
  classifier  classify-task: the type a plan step should be, with Claude; a chore
              when it is unsure
  plan        plan: returns a plan made with Claude as its steps (no model)

Run each role as its own registered worker, with its own token.

Environment:
  BOARD_URL            the board's base URL, such as http://127.0.0.1:7700 (required)
  BOARD_TOKEN          this worker's token, from board worker register (required,
                       unless BOARD_TOKEN_FILE is set)
  BOARD_TOKEN_FILE     a file holding the token, as board worker join writes it
  BOARD_INSECURE       1: allow a plain http:// BOARD_URL that is not this machine
  NODE_EXTRA_CA_CERTS  the board's certificate authority, as board worker join pinned it
  RELEASE_NOTES_MODEL  the drafter's model (default ${DEFAULT_MODEL})
  SUMMARY_MODEL        the summariser's model (default ${DEFAULT_SUMMARY_MODEL})
  TRANSLATION_MODEL    the translator's model (default: the drafter's)
  CLASSIFY_MODEL       the classifier's model (default ${DEFAULT_CLASSIFY_MODEL})
  MAGENT_CLASSIFY_THRESHOLD  below this confidence, from 0 to 1, a step stays a
                       chore (default ${DEFAULT_THRESHOLD})
  RELEASE_NOTES_REPO   the git repository to read (default: the current directory)
  MAGENT_FAKE_MODELS   1: answer with fakes instead of Claude, as version <version>+fake
  OTEL_EXPORTER_OTLP_ENDPOINT  an OTLP collector, such as http://127.0.0.1:4318: each
                       claim's work is a span in its run's trace (off when unset)

Options:
  --role ROLE   drafter, planner, summariser, translator, classifier or plan (default drafter)
  --once        work one task (or find none) and exit
  --insecure    same as BOARD_INSECURE=1
  --poll-ms N   wait N ms between claims when nothing is queued (default 5000)
  --repo DIR    same as RELEASE_NOTES_REPO
  --copilot     also take people's copilot requests, before queued tasks: chat with the
                person in the task view, propose the role's result, and let them submit it
  --copilot-idle-s N  ask a quiet person once after N seconds, then hand the task back
                after N more; match the pool's scale.idle_seconds (default 300)`;

export class ConfigError extends Error {
  override readonly name = "ConfigError";
}

export function loadConfig(
  env: Record<string, string | undefined>,
  argv: readonly string[],
  cwd: string,
): Config {
  const boardUrl = env.BOARD_URL?.trim();
  if (!boardUrl) throw new ConfigError("BOARD_URL is not set");
  let boardToken: string | undefined;
  try {
    boardToken = tokenFrom(env);
  } catch (err) {
    throw new ConfigError((err as Error).message);
  }
  if (!boardToken) throw new ConfigError("BOARD_TOKEN is not set (nor BOARD_TOKEN_FILE)");
  const insecure = truthy(env.BOARD_INSECURE) || argv.includes("--insecure");
  const problem = boardUrlProblem(boardUrl, insecure);
  if (problem) throw new ConfigError(problem);

  const config: Config = {
    boardUrl,
    boardToken,
    role: "drafter",
    repo: env.RELEASE_NOTES_REPO?.trim() || cwd,
    pollMs: 5000,
    once: false,
    fakeModels: fakeModelsOn(env),
    threshold: thresholdFrom(env),
    copilot: false,
    copilotIdleMs: 300_000,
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
      case "--insecure":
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
      case "--copilot":
        config.copilot = true;
        break;
      case "--copilot-idle-s": {
        const s = Number(value());
        if (!Number.isInteger(s) || s < 1) throw new ConfigError("--copilot-idle-s must be a positive integer");
        config.copilotIdleMs = s * 1000;
        break;
      }
      case "--role": {
        const role = value();
        if (!isRoleName(role)) {
          throw new ConfigError(`--role must be one of ${ROLE_NAMES.join(", ")}`);
        }
        config.role = role;
        break;
      }
      default:
        throw new ConfigError(`unknown argument: ${String(arg)}`);
    }
  }
  const model = config.fakeModels ? undefined : modelFor(config.role, env);
  if (model !== undefined) config.model = model;
  return config;
}

function isRoleName(name: string): name is RoleName {
  return (ROLE_NAMES as readonly string[]).includes(name);
}

/** One model variable per role (decision of 8 December). */
function modelFor(role: RoleName, env: Record<string, string | undefined>): string | undefined {
  const drafter = env.RELEASE_NOTES_MODEL?.trim() || DEFAULT_MODEL;
  switch (role) {
    case "planner":
    case "plan":
      return undefined;
    case "drafter":
      return drafter;
    case "summariser":
      return env.SUMMARY_MODEL?.trim() || DEFAULT_SUMMARY_MODEL;
    case "translator":
      return env.TRANSLATION_MODEL?.trim() || drafter;
    case "classifier":
      return env.CLASSIFY_MODEL?.trim() || DEFAULT_CLASSIFY_MODEL;
  }
}

/** MAGENT_CLASSIFY_THRESHOLD, a number from 0 to 1. */
function thresholdFrom(env: Record<string, string | undefined>): number {
  const raw = env.MAGENT_CLASSIFY_THRESHOLD?.trim();
  if (!raw) return DEFAULT_THRESHOLD;
  const n = Number(raw);
  if (!Number.isFinite(n) || n < 0 || n > 1) {
    throw new ConfigError("MAGENT_CLASSIFY_THRESHOLD must be a number from 0 to 1");
  }
  return n;
}
