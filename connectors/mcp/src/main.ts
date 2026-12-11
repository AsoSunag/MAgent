#!/usr/bin/env node
// magent-mcp: the board's MCP server. Over stdio (the default), Claude Code
// or Claude Desktop starts it with BOARD_URL and BOARD_TOKEN set; stdout
// carries the protocol, so everything else goes to stderr. With --http it
// serves Streamable HTTP, and each client sends its own copilot token
// (http.ts).

import { serveStdio } from "@modelcontextprotocol/server/stdio";

import { BoardClient } from "./board.js";
import { ConfigError, USAGE, loadConfig, type HttpConfig, type StdioConfig } from "./config.js";
import { serveHttp } from "./http.js";
import { Tracing } from "./otel.js";
import { createServer } from "./server.js";

const log = (line: string): void => {
  console.error(`magent-mcp: ${line}`);
};

/** Tool spans join their runs' traces when OTEL_EXPORTER_OTLP_ENDPOINT is set (week 6). */
const tracing = Tracing.fromEnv(process.env, "magent-mcp");
if (tracing.on) {
  log("exporting traces over OTLP");
  // Send the last batch once nothing else is left to do.
  process.once("beforeExit", () => {
    void tracing.shutdown();
  });
}

function stdio(config: StdioConfig): void {
  const board = new BoardClient({ url: config.boardUrl, token: config.boardToken });
  // Claude Code starts the server in the session's directory: claims leave
  // their context there for `board transcript hook`.
  const claimDir = process.env.MAGENT_CLAIM_DIR?.trim() || process.cwd();
  serveStdio(() => createServer(board, { log, claimDir, idleMs: config.idleMs, tracing }), {
    onerror: (error) => {
      log(error.message);
    },
  });
  log(`serving ${board.base} over stdio`);
}

async function http(config: HttpConfig): Promise<void> {
  // No claim context over HTTP: the server may run in a container or on
  // another machine, far from the session's directory.
  const server = await serveHttp(config, { log, tracing });
  log(`serving ${new URL(config.boardUrl).origin} over Streamable HTTP at ${server.url}`);
  let stopping = false;
  const stop = (): void => {
    if (stopping) return;
    stopping = true;
    log("stopping: the claims' heartbeats stop and their leases will expire");
    void server
      .close()
      .then(() => tracing.shutdown())
      .then(() => process.exit(0));
  };
  process.on("SIGINT", stop);
  process.on("SIGTERM", stop);
}

function main(): void {
  let config;
  try {
    config = loadConfig(process.env, process.argv.slice(2));
  } catch (error) {
    if (error instanceof ConfigError) {
      console.error(`magent-mcp: ${error.message}\n\n${USAGE}`);
      process.exit(2);
    }
    throw error;
  }
  if (config === "help") {
    console.error(USAGE);
    return;
  }
  if (config.transport === "stdio") {
    stdio(config);
    return;
  }
  http(config).catch((error: unknown) => {
    log(`could not serve over HTTP: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  });
}

main();
