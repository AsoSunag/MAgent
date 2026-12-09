// What the intake does about one issue: create, update, cancel or comment on
// the issue's task, so the board matches what the issue asks for. Every step
// is safe to repeat: the create has an idempotency key, the update and the
// cancel happen only when the task differs from the issue, and a comment
// carries a marker the intake looks for before writing it again. The poller
// (and Day 5's webhook) may therefore see the same issue any number of
// times.

import { BoardError, type BoardClient } from "./board.js";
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
  /** The App's own account: issues it opened are skipped. */
  botLogin: string;
  log?: (line: string) => void;
}

/** Tasks a create or update may sit in; the board refuses an update elsewhere. */
const EDITABLE: readonly TaskState[] = ["blocked", "queued"];

export class Intake {
  private readonly board: BoardClient;
  private readonly repo: string;
  private readonly botLogin: string;
  private readonly log: (line: string) => void;
  private labels = new Map<string, PolicyInfo>();
  /** Every task on the board, by id, as of the last refresh and the intake's own commands. */
  private tasks = new Map<string, Task>();

  constructor(options: IntakeOptions) {
    this.board = options.board;
    this.repo = options.repo;
    this.botLogin = options.botLogin;
    this.log = options.log ?? (() => undefined);
  }

  /** Read the label mapping and the board's tasks; once per poll. */
  async refresh(): Promise<void> {
    this.labels = labelMap(await this.board.policies());
    this.tasks = new Map((await this.board.tasks()).map((t) => [t.id, t]));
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
    if (issue.author !== null && issue.author === this.botLogin) {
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

    if (live !== undefined && live.task_type !== want.policy.task_type) {
      const retired = await this.retire(
        issue,
        live,
        `intake label changed to ${want.policy.intake.github?.label ?? want.policy.task_type}`,
      );
      if (retired.kind !== "cancelled") return retired;
    } else if (live !== undefined) {
      return this.edit(issue, live, want.title, want.inputs);
    }

    const created = await this.board.create({
      task_type: want.policy.task_type,
      title: want.title,
      inputs: want.inputs,
      source: {
        system: SOURCE_SYSTEM,
        external_id: externalId(this.repo, issue.number),
        url: issue.url,
      },
      idempotency_key: idempotencyKey(this.repo, issue.number, earlier.length),
    });
    const task = this.remember(created.task);
    return { kind: "created", task: task.id, existing: created.events.length === 0 };
  }

  /** The issue was edited: update the task while it waits, or note it once. */
  private async edit(
    issue: Issue,
    task: Task,
    title: string,
    inputs: Record<string, unknown>,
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
        // A comment or another change moved the version since the refresh:
        // read the task again and try once more.
        if (!(error instanceof BoardError && error.rule === "version_conflict")) throw error;
        const fresh = this.remember(await this.board.task(task.id));
        if (!EDITABLE.includes(fresh.state)) return this.edit(issue, fresh, title, inputs);
        this.remember((await this.board.update(fresh.id, fresh.version, patch)).task);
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
  private async retire(issue: Issue, task: Task, reason: string): Promise<Action> {
    const openChildren = [...this.tasks.values()].some(
      (t) => t.parent === task.id && !["done", "cancelled"].includes(t.state),
    );
    const cancellable =
      EDITABLE.includes(task.state) || (task.state === "done" && openChildren);
    if (cancellable) {
      const why = `github: ${reason}`;
      this.remember((await this.board.cancel(task.id, why)).task);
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
