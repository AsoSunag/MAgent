#!/usr/bin/env node
// magent-mcp: the board's MCP server over stdio. Claude Code or Claude
// Desktop starts it with BOARD_URL and BOARD_TOKEN set. Stdout carries the
// protocol, so everything else goes to stderr.

import { serveStdio } from "@modelcontextprotocol/server/stdio";

import { BoardClient } from "./board.js";
import { ConfigError, USAGE, loadConfig } from "./config.js";
import { createServer } from "./server.js";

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
  const board = new BoardClient({ url: config.boardUrl, token: config.boardToken });
  const log = (line: string): void => {
    console.error(`magent-mcp: ${line}`);
  };
  // Claude Code starts the server in the session's directory: claims leave
  // their context there for `board transcript hook`.
  const claimDir = process.env.MAGENT_CLAIM_DIR?.trim() || process.cwd();
  serveStdio(() => createServer(board, { log, claimDir }), {
    onerror: (error) => {
      console.error(`magent-mcp: ${error.message}`);
    },
  });
  console.error(`magent-mcp: serving ${board.base} over stdio`);
}

main();
