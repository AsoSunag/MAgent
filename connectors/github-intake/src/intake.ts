// What the intake does about one issue: create, update, cancel or comment on
// the issue's task, so the board matches what the issue asks for. Every step
// is safe to repeat: the create has an idempotency key, the update and the
// cancel happen only when the task differs from the issue, and a comment
// carries a marker the intake looks for before writing it again. The poller
// and the webhook may therefore see the same issue any number of
// times.

import { BoardError, type BoardClient } from "./board.js";
import { attr, Tracing } from "./otel.js";
import type { Issue } from "./github.js";
import {
  SOURCE_SYSTEM,
  externalId,
  idempotencyKey,
  labelMap,
  marker,
  stableJson,
  wanted,
} from "./mapping.js";
import type { PolicyInfo, Task, TaskState } from "./schemas.js";
import { throwIfGivenUp } from "./turn.js";

/** What handling one issue did, for the log and the tests. */
export type Action =
  | { kind: "skipped"; reason: string }
  | { kind: "unchanged"; task?: string }
  | { kind: "created"; task: string; existing: boolean }
  | { kind: "updated"; task: string }
  | { kind: "cancelled"; task: string; reason: string }
  | { kind: "commented"; task: string; marker: string }
  | { kind: "refused"; rule: string; reason: string };

export interface IntakeOptions {
  board: BoardClient;
  /** `owner/repo`. */
  repo: string;
  /** The App's own account, whose issues are skipped; null with a token. */
  botLogin: string | null;
  log?: (line: string) => void;
  /**
   * The intake's spans (week 6, design decision 14): a create is the root
   * of its run's trace, and the board's create continues it. Off when left out.
   */
  tracing?: Tracing;
}

/** Tasks a create or update may sit in; the board refuses an update elsewhere. */
const EDITABLE: readonly TaskState[] = ["blocked", "queued"];

/** Every cancel reason the intake writes starts with this. */
const CANCEL_PREFIX = "github: ";

/** A 409: the task is not in the state or version the command expected. */
function isConflict(error: unknown): boolean {
  return error instanceof BoardError && error.status === 409;
}

/** Whether `retire` would cancel `task`, as far as the snapshot shows. */
function wouldCancel(task: Task, tasks: Map<string, Task>): boolean {
  if (EDITABLE.includes(task.state)) return true;
  if (task.state !== "done") return false;
  return [...tasks.values()].some(
    (t) => t.parent === task.id && !["done", "cancelled"].includes(t.state),
  );
}

export class Intake {
  private readonly board: BoardClient;
  private readonly repo: string;
  private readonly botLogin: string | null;
  private readonly log: (line: string) => void;
  private readonly tracing: Tracing;
  private labels = new Map<string, PolicyInfo>();
  /** Every task on the board, by id, as of the last refresh and the intake's own commands. */
  private tasks = new Map<string, Task>();
  /** Whose cancel ended each cancelled task, by id; a cancel is final, so it never goes stale. */
  private cancels = new Map<string, boolean>();

  constructor(options: IntakeOptions) {
    this.board = options.board;
    this.repo = options.repo;
    this.botLogin = options.botLogin;
    this.log = options.log ?? (() => undefined);
    this.tracing = options.tracing ?? Tracing.off;
  }

  /** Read the label mapping and the board's tasks; once per poll. */
  async refresh(): Promise<void> {
    const labels = labelMap(await this.board.policies());
    const tasks = await this.board.tasks();
    throwIfGivenUp();
    this.labels = labels;
    this.tasks = new Map(tasks.map((t) => [t.id, t]));
  }

  /** The intake labels the board knows. */
  get intakeLabels(): string[] {
    return [...this.labels.keys()];
  }

  /** Bring the issue's task in line with the issue. */
  async handle(issue: Issue): Promise<Action> {
    const action = await this.act(issue).catch((error: unknown) => {
      // A refusal the board will repeat is logged and passed over; anything
      // else (the board down, a 5xx) stops the poll so the cursor stays.
      if (error instanceof BoardError && error.permanent) {
        return { kind: "refused", rule: error.rule, reason: error.reason } as const;
      }
      throw error;
    });
    if (action.kind !== "unchanged" && action.kind !== "skipped") {
      this.log(`#${issue.number}: ${describe(action)}`);
    }
    return action;
  }

  private async act(issue: Issue): Promise<Action> {
    if (this.botLogin !== null && issue.author === this.botLogin) {
      return { kind: "skipped", reason: "opened by the intake's own bot account" };
    }
    const want = wanted(issue, this.labels);
    const earlier = this.issueTasks(issue.number);
    const last = earlier.at(-1);
    const live = last?.state === "cancelled" ? undefined : last;

    if (want.kind === "none") {
      if (live === undefined) return { kind: "unchanged" };
      return this.retire(issue, live, want.reason);
    }

    // A task cancelled by anyone but the intake stays cancelled: only a cancel
    // the intake made itself (the label went, the issue closed) lets the
    // issue start a new task. Otherwise the next poll, which sees the
    // newest issue again, would undo that cancel.
    if (last !== undefined && live === undefined && !(await this.cancelledByIntake(last))) {
      return { kind: "unchanged", task: last.id };
    }

    if (live !== undefined && live.task_type !== want.policy.task_type) {
      const retired = await this.retire(
        issue,
        live,
        `intake label changed to ${want.policy.intake.github?.label ?? want.policy.task_type}`,
      );
      // A finished task of the old type is left as it is, and the new type
      // still gets its task; one that is being worked only gets a comment.
      const settled = retired.kind === "unchanged" && this.tasks.get(live.id)?.state === "done";
      if (retired.kind !== "cancelled" && !settled) return retired;
    } else if (live !== undefined) {
      return this.edit(issue, live, want.title, want.inputs);
    }

    const span = this.tracing.start("intake.issue", {
      attributes: { [attr.TASK_TYPE]: want.policy.task_type, [attr.ISSUE]: issue.number },
    });
    let created;
    try {
      created = await this.board.create(
        {
          task_type: want.policy.task_type,
          title: want.title,
          inputs: want.inputs,
          source: {
            system: SOURCE_SYSTEM,
            external_id: externalId(this.repo, issue.number),
            url: issue.url,
          },
          idempotency_key: idempotencyKey(this.repo, issue.number, earlier.length),
        },
        span.traceparent,
      );
    } catch (error) {
      span.end("refused", error instanceof BoardError ? { rule: error.rule } : {});
      throw error;
    }
    const task = this.remember(created.task);
    const existing = created.events.length === 0;
    span.set({ [attr.TASK_ID]: task.id });
    span.end(existing ? "existing" : "created");
    return { kind: "created", task: task.id, existing };
  }

  /** The issue was edited: update the task while it waits, or note it once. */
  private async edit(
    issue: Issue,
    task: Task,
    title: string,
    inputs: Record<string, unknown>,
    retried = false,
  ): Promise<Action> {
    const sameTitle = task.title === title;
    const sameInputs = stableJson(task.inputs) === stableJson(inputs);
    if (sameTitle && sameInputs) return { kind: "unchanged", task: task.id };
    if (task.state === "done") return { kind: "unchanged", task: task.id };

    if (EDITABLE.includes(task.state)) {
      const patch = {
        ...(sameTitle ? {} : { title }),
        ...(sameInputs ? {} : { inputs }),
      };
      try {
        this.remember((await this.board.update(task.id, task.version, patch)).task);
      } catch (error) {
        // The task moved since the refresh: a comment changed its version,
        // or a worker claimed it. Read it again and decide once more, so a
        // claimed task gets its comment instead of the edit being dropped.
        if (retried || !isConflict(error)) throw error;
        const fresh = this.remember(await this.board.task(task.id));
        return this.edit(issue, fresh, title, inputs, true);
      }
      return { kind: "updated", task: task.id };
    }

    const tag = marker("edit", task.id, title, inputs);
    return this.commentOnce(
      task,
      tag,
      `GitHub issue ${externalId(this.repo, issue.number)} was edited after this task was ` +
        `${task.state.replace("_", " ")}, so the new title and inputs were not applied. ${tag}`,
    );
  }

  /**
   * The issue no longer wants this task: cancel it while nobody works it
   * (a done run with open children too, which cancels them), or note once
   * that it was left as it is.
   */
  private async retire(issue: Issue, task: Task, reason: string, retried = false): Promise<Action> {
    if (!retried && wouldCancel(task, this.tasks)) {
      // The refresh may be minutes old and a cancel also ends a claim, so
      // read the task again first: a worker that claimed it since gets a
      // comment, not a cancelled lease.
      task = this.remember(await this.board.task(task.id));
    }
    if (wouldCancel(task, this.tasks)) {
      const why = `${CANCEL_PREFIX}${reason}`;
      try {
        // The cancel names the version just read, so the board refuses it
        // (409) if a worker claimed the task, or anything else moved it,
        // in between, rather than ending a claim the intake never saw.
        this.remember((await this.board.cancel(task.id, task.version, why)).task);
      } catch (error) {
        // It moved between the read and the cancel (claimed, submitted,
        // approved, commented on): read it again and decide once more, so a
        // claimed task gets a comment instead of a cancel.
        if (retried || !isConflict(error)) throw error;
        const fresh = this.remember(await this.board.task(task.id));
        return this.retire(issue, fresh, reason, true);
      }
      return { kind: "cancelled", task: task.id, reason: why };
    }
    if (task.state === "done") return { kind: "unchanged", task: task.id };

    const tag = marker("retire", task.id, reason);
    return this.commentOnce(
      task,
      tag,
      `GitHub issue ${externalId(this.repo, issue.number)}: ${reason}, but this task is ` +
        `${task.state.replace("_", " ")}, so the intake left it. Cancel it on the board if ` +
        `it should stop. ${tag}`,
    );
  }

  /**
   * Whether the task's cancel was the intake's own, not anyone else's (a
   * person, a pipeline, the system). Cached per task: a cancelled task
   * stays cancelled, so the answer cannot change.
   */
  private async cancelledByIntake(task: Task): Promise<boolean> {
    const known = this.cancels.get(task.id);
    if (known !== undefined) return known;
    const cancel = (await this.board.events(task.id))
      .filter((e) => e.kind.type === "task_cancelled")
      .at(-1);
    if (cancel === undefined) return false;
    const reason = cancel.kind.reason;
    const own =
      cancel.actor?.kind === "connector" &&
      typeof reason === "string" &&
      reason.startsWith(CANCEL_PREFIX);
    this.cancels.set(task.id, own);
    return own;
  }

  /** Comment unless a comment with the same marker is already on the task. */
  private async commentOnce(task: Task, tag: string, body: string): Promise<Action> {
    const events = await this.board.events(task.id);
    const noted = events.some(
      (e) => e.kind.type === "comment_added" && String(e.kind.body).includes(tag),
    );
    if (noted) return { kind: "unchanged", task: task.id };
    this.remember((await this.board.comment(task.id, body)).task);
    return { kind: "commented", task: task.id, marker: tag };
  }

  /** The issue's tasks, oldest first (task ids are ULIDs). */
  private issueTasks(number: number): Task[] {
    const id = externalId(this.repo, number);
    return [...this.tasks.values()]
      .filter((t) => t.source.system === SOURCE_SYSTEM && t.source.external_id === id)
      .sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  }

  private remember(task: Task | null): Task {
    if (task === null) throw new Error("the board answered a task command without the task");
    // A turn given up at its deadline leaves the snapshot to the next one.
    throwIfGivenUp();
    this.tasks.set(task.id, task);
    return task;
  }
}

export function describe(action: Action): string {
  switch (action.kind) {
    case "skipped":
      return `skipped: ${action.reason}`;
    case "unchanged":
      return "unchanged";
    case "created":
      return action.existing ? `task ${action.task} already exists` : `created task ${action.task}`;
    case "updated":
      return `updated task ${action.task}`;
    case "cancelled":
      return `cancelled task ${action.task} (${action.reason})`;
    case "commented":
      return `commented on task ${action.task}`;
    case "refused":
      return `the board refused: ${action.rule}: ${action.reason}`;
  }
}
