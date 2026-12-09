#!/usr/bin/env node
// github-intake: turns labelled GitHub issues into board tasks, and writes
// each task's status back to its issue.

import { BoardClient } from "./board.js";
import { ConfigError, USAGE, loadConfig } from "./config.js";
import { GitHubRepo } from "./github.js";
import { Intake } from "./intake.js";
import { FileCursor, Poller } from "./poller.js";
import { Serial } from "./serial.js";
import { FileDeliveries, WEBHOOK_PATH, Webhook, listen } from "./webhook.js";
import { WriteBack } from "./writeback.js";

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

  const github = new GitHubRepo(config.repo, {
    auth: config.auth,
    ...(config.githubApiUrl === undefined ? {} : { baseUrl: config.githubApiUrl }),
  });
  const botLogin = config.botLogin ?? (await github.botLogin());
  const board = new BoardClient({ url: config.boardUrl, token: config.boardToken });
  const intake = new Intake({ board, repo: config.repo, botLogin, log });
  const poller = new Poller(github, intake, new FileCursor(config.statePath));
  const writeBack = new WriteBack({
    board,
    github,
    repo: config.repo,
    linkBase: config.boardPublicUrl,
    selfLogin: config.botLogin ?? (await github.selfLogin()),
    log,
  });
  // The poller, the webhook and the write-back take turns.
  const serial = new Serial();
  const writeBackOn = config.writeBackSeconds > 0;

  const who = botLogin ?? "a token";
  log(`${config.repo} as ${who}, board ${config.boardUrl}, cursor ${config.statePath}`);
  if (config.once) {
    const { handled, since } = await serial.run(() => poller.pollOnce());
    log(`polled ${handled.length} issue(s); cursor ${since ?? "unset"}`);
    if (writeBackOn) {
      const written = await serial.run(() => writeBack.sync());
      log(`wrote back to ${written.length} issue(s)`);
    }
    return 0;
  }

  const stop = new AbortController();
  const onSignal = () => {
    log("stopping");
    stop.abort();
  };
  process.once("SIGINT", onSignal);
  process.once("SIGTERM", onSignal);

  const syncNow = () =>
    serial
      .run(() => writeBack.sync())
      .catch((error: unknown) => {
        log(`write-back failed: ${error instanceof Error ? error.message : String(error)}`);
      });

  if (config.webhook !== undefined) {
    const { port, host, secret, deliveriesPath } = config.webhook;
    const webhook = new Webhook({
      secret,
      repo: config.repo,
      botLogin,
      deliveries: new FileDeliveries(deliveriesPath, Date.now, undefined, (path) => {
        log(`${path} could not be read as JSON; starting with no delivery ids`);
      }),
      readIssue: (number) => github.issue(number),
      handle: async (issue) => {
        await intake.refresh();
        return intake.handle(issue);
      },
      serial,
      log,
    });
    const server = await listen(webhook, port, host);
    log(`webhook on http://${host}:${port}${WEBHOOK_PATH}, delivery ids in ${deliveriesPath}`);
    stop.signal.addEventListener("abort", () => server.close(), { once: true });
  }

  const loops = [poller.run(config.pollSeconds * 1000, stop.signal, log, serial)];
  if (writeBackOn) loops.push(every(config.writeBackSeconds * 1000, stop.signal, syncNow));
  await Promise.all(loops);
  return 0;
}

/** Run `work` now and every `ms` until `signal` aborts. */
async function every(ms: number, signal: AbortSignal, work: () => Promise<unknown>): Promise<void> {
  while (!signal.aborted) {
    await work();
    await new Promise<void>((done) => {
      const timer = setTimeout(finish, ms);
      signal.addEventListener("abort", finish, { once: true });
      function finish() {
        clearTimeout(timer);
        signal.removeEventListener("abort", finish);
        done();
      }
    });
  }
}

process.exitCode = await main();
