#!/usr/bin/env node
// github-intake: turns labelled GitHub issues into board tasks.

import { BoardClient } from "./board.js";
import { ConfigError, USAGE, loadConfig } from "./config.js";
import { GitHubAppSource } from "./github.js";
import { Intake } from "./intake.js";
import { FileCursor, Poller } from "./poller.js";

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
      console.error(`github-intake: ${error.message}\n\n${USAGE}`);
      return 2;
    }
    throw error;
  }
  const log = (line: string) => {
    console.error(`github-intake: ${line}`);
  };

  const source = new GitHubAppSource(config.repo, {
    appId: config.appId,
    privateKey: config.privateKey,
    ...(config.installationId === undefined ? {} : { installationId: config.installationId }),
    ...(config.githubApiUrl === undefined ? {} : { baseUrl: config.githubApiUrl }),
  });
  const botLogin = config.botLogin ?? (await source.botLogin());
  const board = new BoardClient({ url: config.boardUrl, token: config.boardToken });
  const intake = new Intake({ board, repo: config.repo, botLogin, log });
  const poller = new Poller(source, intake, new FileCursor(config.statePath));

  log(`${config.repo} as ${botLogin}, board ${config.boardUrl}, cursor ${config.statePath}`);
  if (config.once) {
    const { handled, since } = await poller.pollOnce();
    log(`polled ${handled.length} issue(s); cursor ${since ?? "unset"}`);
    return 0;
  }

  const stop = new AbortController();
  const onSignal = () => {
    log("stopping");
    stop.abort();
  };
  process.once("SIGINT", onSignal);
  process.once("SIGTERM", onSignal);
  await poller.run(config.pollSeconds * 1000, stop.signal, log);
  return 0;
}

process.exitCode = await main();
