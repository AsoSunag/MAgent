#!/usr/bin/env node
// github-intake: turns labelled GitHub issues into board tasks, and writes
// each task's status back to its issue.

import { BoardClient } from "./board.js";
import { ConfigError, USAGE, loadConfig, loadGitHubConfig } from "./config.js";
import { GitHubRepo, missingPermissions } from "./github.js";
import { Intake } from "./intake.js";
import { Tracing } from "./otel.js";
import { FileCursor, Poller } from "./poller.js";
import { Serial } from "./serial.js";
import { FileDeliveries, WEBHOOK_PATH, Webhook, listen } from "./webhook.js";
import { WriteBack, isLoopback } from "./writeback.js";

async function main(): Promise<number> {
  const argv = process.argv.slice(2);
  if (argv.includes("--help") || argv.includes("-h")) {
    console.log(USAGE);
    return 0;
  }
  if (argv.includes("--check")) return check(argv);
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
    ...(config.githubApiVersion === undefined ? {} : { apiVersion: config.githubApiVersion }),
  });
  const botLogin = config.botLogin ?? (await github.botLogin());
  const board = new BoardClient({ url: config.boardUrl, token: config.boardToken });
  // Each run the intake starts is one trace, from the issue on, when
  // OTEL_EXPORTER_OTLP_ENDPOINT is set (week 6, design decision 14).
  const tracing = Tracing.fromEnv(process.env, "magent-github-intake");
  if (tracing.on) log("exporting traces over OTLP");
  const intake = new Intake({ board, repo: config.repo, botLogin, log, tracing });
  const poller = new Poller(github, intake, new FileCursor(config.statePath));
  const writeBack = new WriteBack({
    board,
    github,
    repo: config.repo,
    ...(config.boardPublicUrl === undefined ? {} : { linkBase: config.boardPublicUrl }),
    selfLogin: config.botLogin ?? (await github.selfLogin()),
    log,
  });
  // The poller, the webhook and the write-back (one issue at a time) take turns.
  const serial = new Serial();
  const writeBackOn = config.writeBackSeconds > 0;

  const who = botLogin ?? "a token";
  log(`${config.repo} as ${who}, board ${config.boardUrl}, cursor ${config.statePath}`);
  if (config.boardPublicUrl === undefined || isLoopback(config.boardPublicUrl)) {
    log(
      "status comments name the task id with no link (set BOARD_PUBLIC_URL to a URL others can open)",
    );
  }
  if (config.once) {
    const { handled, since } = await serial.run(() => poller.pollOnce());
    log(`polled ${handled.length} issue(s); cursor ${since ?? "unset"}`);
    if (writeBackOn) {
      const written = await writeBack.sync(serial);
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
    writeBack.sync(serial).catch((error: unknown) => {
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
  await tracing.shutdown();
  return 0;
}

/**
 * `--check`: sign in to GitHub as the settings say, print who the connector
 * is and what it may do, read one page of issues, and write nothing. Needs
 * no board. Exits 1 if the sign-in or the read fails, or the App lacks a
 * permission the intake needs.
 */
async function check(argv: readonly string[]): Promise<number> {
  const extra = argv.filter((a) => a !== "--check");
  if (extra.length > 0) {
    console.error(`github-intake: --check takes no other argument, got ${extra.join(" ")}`);
    return 2;
  }
  let config;
  try {
    config = loadGitHubConfig(process.env, process.cwd());
  } catch (error) {
    if (error instanceof ConfigError) {
      console.error(`github-intake: ${error.message}`);
      return 2;
    }
    throw error;
  }
  const github = new GitHubRepo(config.repo, {
    auth: config.auth,
    ...(config.githubApiUrl === undefined ? {} : { baseUrl: config.githubApiUrl }),
    ...(config.githubApiVersion === undefined ? {} : { apiVersion: config.githubApiVersion }),
  });
  const say = (line: string) => {
    console.log(line);
  };
  try {
    const found = await github.check();
    if (config.auth.kind === "token") {
      say(`signed in with a token as ${found.login}`);
      say("  its writes appear under that account; the App is the sign-in for a board others use");
    } else {
      say(`signed in as the GitHub App ${config.auth.appId}, writing as ${found.login}`);
      if (config.botLogin !== undefined && config.botLogin !== found.login) {
        say(`  GITHUB_BOT_LOGIN is ${config.botLogin}, but the App writes as ${found.login}`);
        return 1;
      }
    }
    const installation = found.installation;
    if (installation !== undefined) {
      const granted = Object.entries(installation.permissions)
        .map(([k, v]) => `${k}: ${v}`)
        .sort()
        .join(", ");
      say(`installation ${String(installation.id)} on ${config.repo}: ${granted}`);
      const missing = missingPermissions(installation.permissions);
      if (missing.length > 0) {
        for (const line of missing) say(`  missing: ${line}`);
        say("  change the App's permissions, then accept them on the installation's page");
        return 1;
      }
    }
    say(`read ${String(found.issuesRead)} issue(s) of ${config.repo}; wrote nothing`);
    say("ok");
    return 0;
  } catch (error) {
    say(`failed: ${error instanceof Error ? error.message : String(error)}`);
    if (config.auth.kind === "app") {
      say("  check GITHUB_APP_ID, the key file, and that the App is installed on the repository");
    }
    return 1;
  }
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
