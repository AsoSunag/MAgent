#!/usr/bin/env node
// release-notes-agent: MAgent's reference worker.

import { ClaudeDrafter } from "./claude-drafter.js";
import { BoardClient } from "./client.js";
import { type Config, ConfigError, USAGE, loadConfig } from "./config.js";
import { drafterRole, plannerRole, type Role, summariserRole, translatorRole } from "./roles.js";
import { ClaudeSummariser } from "./summariser.js";
import { ClaudeTranslator } from "./translator.js";
import { describe, run } from "./worker.js";

/** The role this process performs, with its model where it has one. */
function roleFor(config: Config): Role {
  const model = config.model === undefined ? {} : { model: config.model };
  switch (config.role) {
    case "planner":
      return plannerRole(config.repo);
    case "drafter":
      return drafterRole(new ClaudeDrafter({ repo: config.repo, ...model }));
    case "summariser":
      return summariserRole(new ClaudeSummariser({ repo: config.repo, ...model }));
    case "translator":
      return translatorRole(new ClaudeTranslator(model));
  }
}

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
    console.error(`release-notes-agent (${config.role}): ${line}`);
  };
  const role = roleFor(config);
  const client = new BoardClient({
    url: config.boardUrl,
    token: config.boardToken,
    version: role.version,
  });

  // Ctrl-C or SIGTERM: stop drafting, release the task in hand, exit.
  const stop = new AbortController();
  const onSignal = () => {
    log("stopping");
    stop.abort();
  };
  process.once("SIGINT", onSignal);
  process.once("SIGTERM", onSignal);

  log(
    `${config.role} (${role.taskType}) v${role.version}, ` +
      `model ${config.model ?? "none"}, repo ${config.repo}, board ${config.boardUrl}`,
  );
  try {
    await run({ client, role, log, pollMs: config.pollMs, once: config.once }, stop.signal);
  } catch (error) {
    log(describe(error));
    return 1;
  }
  return 0;
}

process.exitCode = await main();
