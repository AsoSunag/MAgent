#!/usr/bin/env node
// release-notes-agent: MAgent's reference worker.

import { ClaudeDrafter } from "./claude-drafter.js";
import { BoardClient } from "./client.js";
import { ConfigError, USAGE, loadConfig } from "./config.js";
import { VERSION } from "./version.js";
import { describe, run } from "./worker.js";

async function main(): Promise<number> {
  const argv = process.argv.slice(2);
  if (argv.includes("--help") || argv.includes("-h")) {
    console.log(USAGE);
    return 0;
  }
  let config;
  try {
    config = loadConfig(process.env, argv, process.cwd());
  } catch (error) {
    if (error instanceof ConfigError) {
      console.error(`release-notes-agent: ${error.message}\n\n${USAGE}`);
      return 2;
    }
    throw error;
  }

  const log = (line: string) => {
    console.error(`release-notes-agent: ${line}`);
  };
  const client = new BoardClient({ url: config.boardUrl, token: config.boardToken, version: VERSION });
  const drafter = new ClaudeDrafter({ repo: config.repo, model: config.model });

  // Ctrl-C or SIGTERM: stop drafting, release the task in hand, exit.
  const stop = new AbortController();
  const onSignal = () => {
    log("stopping");
    stop.abort();
  };
  process.once("SIGINT", onSignal);
  process.once("SIGTERM", onSignal);

  log(`v${VERSION}, model ${config.model}, repo ${config.repo}, board ${config.boardUrl}`);
  try {
    await run({ client, drafter, log, pollMs: config.pollMs, once: config.once }, stop.signal);
  } catch (error) {
    log(describe(error));
    return 1;
  }
  return 0;
}

process.exitCode = await main();
