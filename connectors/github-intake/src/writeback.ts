// The write-back (T5.2): each issue that started a task gets one status
// comment, edited in place as the task and its children move, a
// `magent:<state>` label, and is closed once the sign-off is approved with
// `decision: ship`.
//
// It reads the board only: the task snapshot for states, and a done
// sign-off's events (GET /tasks/{id}/events) for its decision. Every write
// is safe to repeat. The comment is written last, so a crash between the
// label or close and the comment redoes them on the next pass, and a pass
// that finds the comment already as wanted changes nothing: a person who
// reopens the issue or moves the label after that is left alone.

import type { BoardClient } from "./board.js";
import type { IssueComment, IssueWriter } from "./github.js";
import type { Serial } from "./serial.js";
import { SOURCE_SYSTEM, WRITE_BACK_PREFIX } from "./mapping.js";
import type { Task, TaskState } from "./schemas.js";

/** The first line of every status comment; how the connector finds its own. */
export const STATUS_MARKER = "<!-- magent:status";

/** Every label the write-back sets starts with this. */
export const LABEL_PREFIX = WRITE_BACK_PREFIX;

/** The task type whose approval closes the issue. */
export const SIGN_OFF = "sign-off";

/** At most this many children are listed in a comment. */
const MAX_ROWS = 60;

/** What one sign-off decided, once approved. */
type Decision = "ship" | "hold" | "unknown";

/** Where a task and its children stand, as one state. */
export function treeState(run: Task, children: readonly Task[]): TaskState {
  if (run.state !== "done" || children.length === 0) return run.state;
  const states = children.map((c) => c.state);
  if (states.includes("awaiting_approval")) return "awaiting_approval";
  if (states.some((s) => s !== "done" && s !== "cancelled")) return "in_progress";
  if (states.every((s) => s === "done")) return "done";
  return "cancelled";
}

/** Every task under `root`, parents before children, oldest first. */
export function descendants(root: Task, tasks: readonly Task[]): Task[] {
  const byParent = new Map<string, Task[]>();
  for (const task of tasks) {
    if (task.parent === null) continue;
    const list = byParent.get(task.parent) ?? [];
    list.push(task);
    byParent.set(task.parent, list);
  }
  const out: Task[] = [];
  const seen = new Set([root.id]);
  const queue = [root.id];
  while (queue.length > 0) {
    const id = queue.shift() ?? "";
    const kids = (byParent.get(id) ?? []).sort((a, b) => (a.id < b.id ? -1 : 1));
    for (const kid of kids) {
      if (seen.has(kid.id)) continue;
      seen.add(kid.id);
      out.push(kid);
      queue.push(kid.id);
    }
  }
  return out;
}

/** What an issue's status should be. */
export interface Status {
  state: TaskState;
  label: string;
  body: string;
  close: boolean;
}

export interface StatusInput {
  run: Task;
  children: readonly Task[];
  /** Each done sign-off's decision, by task id. */
  decisions: ReadonlyMap<string, Decision>;
  /** The task's page on a board others can reach; absent, the comment names the id only. */
  link?: string;
}

export function status({ run, children, decisions, link }: StatusInput): Status {
  const state = treeState(run, children);
  const signOffs = children.filter((c) => c.task_type === SIGN_OFF);
  const signed = signOffs.filter((c) => c.state === "done").map((c) => decisions.get(c.id));
  const close =
    state === "done" &&
    signOffs.length > 0 &&
    signed.length === signOffs.length &&
    signed.every((d) => d === "ship");

  const id = link === undefined ? `\`${run.id}\`` : `[\`${run.id}\`](${link})`;
  const lines = [
    `${STATUS_MARKER} task=${run.id} -->`,
    `**MAgent** task ${id} (\`${run.task_type}\`) is **${words(state)}**.`,
  ];
  if (children.length > 0) {
    lines.push("", "| Step | Type | State |", "|---|---|---|");
    for (const child of children.slice(0, MAX_ROWS)) {
      lines.push(`| ${cell(child.title)} | \`${child.task_type}\` | ${words(child.state)} |`);
    }
    if (children.length > MAX_ROWS) lines.push(`| and ${children.length - MAX_ROWS} more | | |`);
  }
  if (close) {
    lines.push("", "Signed off to ship, so the issue is closed.");
  } else if (signed.includes("hold")) {
    lines.push("", "Signed off to hold: the issue stays open.");
  }
  lines.push(
    "",
    "_Kept up to date by the MAgent GitHub intake; edits to this comment are overwritten at the next update._",
  );
  return { state, label: `${LABEL_PREFIX}${state}`, body: lines.join("\n"), close };
}

/**
 * The task's page under `base`, or undefined when there is no base or it is
 * a loopback address: a link to 127.0.0.1 on an issue opens on the reader's
 * own machine, not the board's.
 */
export function taskLink(base: string | undefined, id: string): string | undefined {
  if (base === undefined || isLoopback(base)) return undefined;
  return `${base.replace(/\/+$/, "")}/tasks/${encodeURIComponent(id)}`;
}

/** Whether `url` names this machine: localhost, 127.0.0.0/8, ::1 or 0.0.0.0. */
export function isLoopback(url: string): boolean {
  let host: string;
  try {
    // `localhost.` is the same name, fully qualified.
    host = new URL(url).hostname.toLowerCase().replace(/\.$/, "");
  } catch {
    return false;
  }
  return (
    host === "localhost" ||
    host.endsWith(".localhost") ||
    /^127(\.\d{1,3}){3}$/.test(host) ||
    host === "[::1]" ||
    // An IPv4-mapped loopback, which the URL parser writes in hex.
    /^\[::ffff:(7f[0-9a-f]{2}:[0-9a-f]{1,4}|0:0)\]$/.test(host) ||
    host === "0.0.0.0" ||
    host === "[::]"
  );
}

function words(state: TaskState): string {
  return state.replace("_", " ");
}

/**
 * A child's title in a table cell. Titles come from workers, which may
 * copy PR titles: no line breaks or pipes that break the table, no
 * mentions that ping people or `#123` cross-links (a zero-width space
 * follows each `@` and `#`), no HTML or entities such as `&#64;`. The run's id and type need none of
 * this: the board makes the id (a ULID), and the type is a policy's name.
 */
export function cell(text: string): string {
  const flat = text.replace(/\s+/g, " ").trim();
  const short = flat.length > 100 ? `${flat.slice(0, 99)}…` : flat;
  return short
    .replace(/&/g, "&amp;")
    .replace(/[\\|`*_[\]<>]/g, (c) => `\\${c}`)
    .replace(/[@#]/g, (c) => `${c}\u200b`);
}

/** What one pass did for one issue, for the log and the tests. */
export interface WriteResult {
  issue: number;
  task: string;
  state: TaskState;
  wrote: ("comment" | "label" | "close")[];
}

export interface WriteBackOptions {
  board: BoardClient;
  github: IssueWriter;
  /** `owner/repo`. */
  repo: string;
  /**
   * The base of task links in the comment (BOARD_PUBLIC_URL). Absent, or a
   * loopback address nobody else can open, the comment names the task id
   * and carries no link.
   */
  linkBase?: string;
  /**
   * The account the connector writes as (the token's user, or the App's
   * bot): only a comment by it is taken as the status comment.
   */
  selfLogin: string;
  log?: (line: string) => void;
}

export class WriteBack {
  private readonly options: WriteBackOptions;
  private readonly log: (line: string) => void;
  /** Each issue's comment body as last written or found, so an unchanged issue costs no GitHub call. */
  private readonly written = new Map<number, string>();
  /** Each approved sign-off's decision; an approved result never changes. */
  private readonly decisions = new Map<string, Decision>();

  constructor(options: WriteBackOptions) {
    this.options = options;
    this.log = options.log ?? (() => undefined);
  }

  /**
   * One pass over every issue that started a task. With `serial`, each
   * issue takes its own turn, so a webhook delivery waits for one issue's
   * writes at most, not for the whole pass.
   */
  async sync(serial?: Serial): Promise<WriteResult[]> {
    const turn = <T>(work: () => Promise<T>) => (serial === undefined ? work() : serial.run(work));
    const tasks = await turn(() => this.options.board.tasks());
    const results: WriteResult[] = [];
    for (const [number, run] of this.issueTasks(tasks)) {
      try {
        const result = await turn(() => this.syncIssue(number, run, tasks));
        if (result !== undefined) results.push(result);
      } catch (error) {
        // One issue GitHub refuses (locked, a 5xx, a rate limit) must not
        // hold up the others; it is tried again on the next pass.
        const message = error instanceof Error ? error.message : String(error);
        this.log(`#${number}: write-back failed: ${message}`);
      }
    }
    return results;
  }

  private async syncIssue(
    number: number,
    run: Task,
    tasks: readonly Task[],
  ): Promise<WriteResult | undefined> {
    const children = descendants(run, tasks);
    const decisions = new Map<string, Decision>();
    for (const child of children) {
      if (child.task_type === SIGN_OFF && child.state === "done") {
        decisions.set(child.id, await this.decision(child.id));
      }
    }
    const link = taskLink(this.options.linkBase, run.id);
    const want = status(
      link === undefined ? { run, children, decisions } : { run, children, decisions, link },
    );
    if (this.written.get(number) === want.body) return undefined;

    const { github } = this.options;
    const comment = this.statusComment(await github.comments(number));
    const result: WriteResult = { issue: number, task: run.id, state: want.state, wrote: [] };
    if (comment?.body === want.body) {
      this.written.set(number, want.body);
      return result;
    }

    const issue = await github.issue(number);
    if (issue === null) {
      // Deleted or transferred: nothing to write on.
      this.written.set(number, want.body);
      return result;
    }
    for (const label of issue.labels) {
      if (label.startsWith(LABEL_PREFIX) && label !== want.label)
        await github.removeLabel(number, label);
    }
    if (!issue.labels.includes(want.label)) {
      await github.addLabel(number, want.label);
      result.wrote.push("label");
    }
    if (want.close && issue.state === "open") {
      await github.close(number);
      result.wrote.push("close");
    }
    if (comment === undefined) {
      await github.createComment(number, want.body);
    } else {
      await github.updateComment(comment.id, want.body);
    }
    result.wrote.push("comment");
    this.written.set(number, want.body);
    this.log(`#${number}: wrote ${result.wrote.join(", ")} (${want.state})`);
    return result;
  }

  /** The connector's status comment on the issue, if it wrote one. */
  private statusComment(comments: readonly IssueComment[]): IssueComment | undefined {
    const self = this.options.selfLogin;
    return comments.find((c) => c.author === self && c.body.startsWith(STATUS_MARKER));
  }

  /**
   * The approved result's `decision`, read from the sign-off's events: the
   * result submitted before `result_approved`, or "unknown" without one. A
   * done task's events never change, so the answer is kept whatever it is.
   */
  private async decision(id: string): Promise<Decision> {
    const known = this.decisions.get(id);
    if (known !== undefined) return known;
    const events = await this.options.board.events(id);
    // Only a person's approval counts: a sign-off applied without review
    // (not possible with the shipped L0 policy) never closes the issue.
    const finished = events.findLastIndex((e) => e.kind.type === "result_approved");
    const submitted = events
      .slice(0, finished === -1 ? 0 : finished)
      .findLast((e) => e.kind.type === "result_submitted");
    const result = submitted?.kind.result;
    const value =
      typeof result === "object" && result !== null && "decision" in result
        ? result.decision
        : undefined;
    const decision: Decision = value === "ship" || value === "hold" ? value : "unknown";
    this.decisions.set(id, decision);
    return decision;
  }

  /** Each issue of this repo with its newest task (task ids are ULIDs). */
  private issueTasks(tasks: readonly Task[]): Map<number, Task> {
    const prefix = `${this.options.repo}#`;
    const newest = new Map<number, Task>();
    for (const task of tasks) {
      const id = task.source.external_id;
      if (task.source.system !== SOURCE_SYSTEM || id === undefined || !id.startsWith(prefix))
        continue;
      const number = Number(id.slice(prefix.length));
      if (!Number.isSafeInteger(number) || number < 1) continue;
      const seen = newest.get(number);
      if (seen === undefined || seen.id < task.id) newest.set(number, task);
    }
    return newest;
  }
}
