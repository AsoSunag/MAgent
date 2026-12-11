// Week 6, design decision 17: how a worker reaches a board on another
// machine. Kept the same in each TypeScript package (the release-notes
// worker, the GitHub intake and the MCP server), like the board CLI's
// crates/magent-cli/src/net.rs.
//
// A board URL must be https://, or http:// on this machine. Plain HTTP to
// anywhere else would carry the token in the clear, so it is refused
// unless --insecure or BOARD_INSECURE=1 says the network is private (a
// Docker Compose network on one machine is). A board behind a TLS proxy
// with its own certificate authority (Caddy on a LAN) is trusted with
// NODE_EXTRA_CA_CERTS, pointed at the file `board worker join` pinned.

import { readFileSync } from "node:fs";

/** `1`, `true`, `yes` or `on`, in any case. */
export function truthy(value: string | undefined): boolean {
  return ["1", "true", "yes", "on"].includes((value ?? "").trim().toLowerCase());
}

/** Whether a URL's host is this machine: localhost, *.localhost, or a loopback address. */
export function isLoopback(url: URL): boolean {
  const host = url.hostname.replace(/^\[|\]$/g, "").replace(/\.$/, "").toLowerCase();
  if (host === "localhost" || host.endsWith(".localhost")) return true;
  if (/^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(host)) return true;
  return host === "::1" || host === "0:0:0:0:0:0:0:1";
}

/**
 * Check a board URL, returning an error message for one that is not a URL,
 * not http(s), or plain http to another machine without `insecure`.
 */
export function boardUrlProblem(raw: string, insecure: boolean): string | undefined {
  let url: URL;
  // No message echoes the whole value: in `user:pw@host` the scheme is
  // the user name, and the rest may be a password.
  try {
    url = new URL(raw);
  } catch {
    return "BOARD_URL is not a URL";
  }
  if (url.protocol === "https:") return undefined;
  if (url.protocol !== "http:") return "BOARD_URL must be an http or https URL";
  if (insecure || isLoopback(url)) return undefined;
  return (
    `refusing plain http:// to ${url.hostname}: it is not this machine, and the token would cross the ` +
    `network in the clear. Use the board's https:// address, or set BOARD_INSECURE=1 ` +
    `(--insecure) if this network is private to you`
  );
}

/**
 * The worker's token: BOARD_TOKEN, or else the contents of BOARD_TOKEN_FILE
 * (the file `board worker join` wrote). Undefined if neither is set; throws
 * if the file cannot be read or is empty.
 */
export function tokenFrom(
  env: Record<string, string | undefined>,
  read: (path: string) => string = (path) => readFileSync(path, "utf8"),
): string | undefined {
  const token = env.BOARD_TOKEN?.trim();
  if (token) return token;
  const file = env.BOARD_TOKEN_FILE?.trim();
  if (!file) return undefined;
  let text: string;
  try {
    text = read(file);
  } catch (err) {
    throw new Error(`could not read BOARD_TOKEN_FILE ${file}: ${(err as Error).message}`, {
      cause: err,
    });
  }
  const fromFile = text.trim();
  if (!fromFile) throw new Error(`BOARD_TOKEN_FILE ${file} is empty`);
  return fromFile;
}
