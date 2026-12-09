// The poller (T4.3): every few minutes, list the issues updated since the
// cursor and hand each to the intake. The cursor is the newest `updated_at`
// handled, saved after each issue; GitHub's `since` is inclusive, so the
// newest issue is seen again on the next poll, which the intake makes a
// no-op. An error the board may not repeat (it is down, a 5xx) stops the
// poll with the cursor where it was, so the next poll retries the issue.

import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { dirname } from "node:path";

import type { IssueSource } from "./github.js";
import { type Action, type Intake } from "./intake.js";
import { Serial } from "./serial.js";
import { throwIfGivenUp } from "./turn.js";

/** Where the poll cursor is kept between runs. */
export interface CursorStore {
  load(): Promise<string | undefined>;
  save(since: string): Promise<void>;
}

/** The cursor in a small JSON file, replaced atomically. */
export class FileCursor implements CursorStore {
  constructor(private readonly path: string) {}

  async load(): Promise<string | undefined> {
    let text;
    try {
      text = await readFile(this.path, "utf8");
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === "ENOENT") return undefined;
      throw error;
    }
    const since = (JSON.parse(text) as { since?: unknown }).since;
    return typeof since === "string" ? since : undefined;
  }

  async save(since: string): Promise<void> {
    await mkdir(dirname(this.path), { recursive: true });
    const temp = `${this.path}.tmp`;
    await writeFile(temp, `${JSON.stringify({ since })}\n`);
    await rename(temp, this.path);
  }
}

/** The cursor in memory, for tests and `--once` without a file. */
export class MemoryCursor implements CursorStore {
  constructor(public since?: string) {}

  load(): Promise<string | undefined> {
    return Promise.resolve(this.since);
  }

  save(since: string): Promise<void> {
    this.since = since;
    return Promise.resolve();
  }
}

export interface PollResult {
  /** Each issue seen, with what the intake did. */
  handled: { issue: number; action: Action }[];
  since: string | undefined;
}

export class Poller {
  constructor(
    private readonly source: IssueSource,
    private readonly intake: Intake,
    private readonly cursor: CursorStore,
  ) {}

  /** One poll: every issue updated since the cursor. */
  async pollOnce(): Promise<PollResult> {
    await this.intake.refresh();
    let since = await this.cursor.load();
    const handled: PollResult["handled"] = [];
    // Without an intake label on the board there is nothing to map; the
    // cursor stays, so the issues are seen once a policy names a label.
    if (this.intake.intakeLabels.length === 0) return { handled, since };
    for await (const issue of this.source.issuesSince(since)) {
      const action = await this.intake.handle(issue);
      handled.push({ issue: issue.number, action });
      if (since === undefined || Date.parse(issue.updatedAt) > Date.parse(since)) {
        since = issue.updatedAt;
        // A poll given up at its deadline leaves the cursor to the next one.
        throwIfGivenUp();
        await this.cursor.save(since);
      }
    }
    return { handled, since };
  }

  /**
   * Poll every `intervalMs` until `signal` aborts. A failed poll is logged
   * and retried at the next interval. Each poll runs in `serial`, which the
   * webhook and the write-back share.
   */
  async run(
    intervalMs: number,
    signal: AbortSignal,
    log: (line: string) => void,
    serial = new Serial(),
  ): Promise<void> {
    while (!signal.aborted) {
      try {
        const { handled } = await serial.run(() => this.pollOnce());
        const changed = handled.filter((h) => !["unchanged", "skipped"].includes(h.action.kind));
        log(`polled ${handled.length} issue(s), ${changed.length} changed`);
      } catch (error) {
        log(`poll failed: ${error instanceof Error ? error.message : String(error)}`);
      }
      await sleep(intervalMs, signal);
    }
  }
}

function sleep(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((done) => {
    if (signal.aborted) {
      done();
      return;
    }
    const timer = setTimeout(finish, ms);
    signal.addEventListener("abort", finish, { once: true });
    function finish() {
      clearTimeout(timer);
      signal.removeEventListener("abort", finish);
      done();
    }
  });
}
