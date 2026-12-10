// The server's configuration: the board's URL and a copilot worker's token,
// from the environment Claude Code or Claude Desktop starts it with.

export interface Config {
  boardUrl: string;
  boardToken: string;
}

export const USAGE = `Usage: magent-mcp

An MCP server over stdio that lets Claude Code or Claude Desktop work a
MAgent board as your copilot worker. Claude starts it; it reads requests on
stdin, answers on stdout and logs to stderr.

Environment:
  BOARD_URL    the board's base URL, such as http://127.0.0.1:7700 (required)
  BOARD_TOKEN  a copilot worker's token (required), from
               board worker register --id <you>-copilot --kind copilot --owner <you> --can <type>
  MAGENT_CLAIM_DIR  where a claim leaves .magent/claim.json for board transcript
               hook (default: the directory Claude starts the server in)

Options:
  --help       print this and exit`;

export class ConfigError extends Error {
  override readonly name = "ConfigError";
}

/** The config, or `"help"` for --help. */
export function loadConfig(
  env: Record<string, string | undefined>,
  argv: readonly string[],
): Config | "help" {
  for (const arg of argv) {
    if (arg === "--help" || arg === "-h") return "help";
    throw new ConfigError(`unknown argument ${arg}`);
  }
  const required = (name: string): string => {
    const value = env[name]?.trim();
    if (!value) throw new ConfigError(`${name} is not set`);
    return value;
  };
  const boardUrl = required("BOARD_URL");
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
  return { boardUrl, boardToken: required("BOARD_TOKEN") };
}
