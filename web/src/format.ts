// Words for what the API returns: actors, states, times and events.

import type { Actor, BoardEvent, TaskState } from "./api";

export function actorLabel(actor: Actor): string {
  switch (actor.kind) {
    case "human":
      return actor.worker && actor.worker !== actor.id ? `${actor.id} (via ${actor.worker})` : actor.id;
    case "agent":
      return `${actor.worker} ${actor.version}`;
    case "connector":
      return `connector ${actor.name}`;
    case "scaler":
      return `scaler ${actor.name}`;
    case "pipeline":
      return `pipeline ${actor.task}`;
    case "system":
      return "the board";
  }
}

const STATE_LABELS: Record<TaskState, string> = {
  blocked: "Blocked",
  queued: "Queued",
  claimed: "Claimed",
  in_progress: "In progress",
  awaiting_approval: "Awaiting approval",
  done: "Done",
  cancelled: "Cancelled",
};

export function stateLabel(state: TaskState): string {
  return STATE_LABELS[state];
}

const CROCKFORD = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/** When a task was created: a ULID's first ten characters are its milliseconds. */
export function ulidTime(id: string): Date | null {
  if (id.length < 10) return null;
  let ms = 0;
  for (const c of id.slice(0, 10).toUpperCase()) {
    const digit = CROCKFORD.indexOf(c);
    if (digit < 0) return null;
    ms = ms * 32 + digit;
  }
  return new Date(ms);
}

/** "just now", "5 min ago", "3 h ago", "2 d ago". */
export function ago(when: Date | string | null, now: Date = new Date()): string {
  if (when === null) return "";
  const date = typeof when === "string" ? new Date(when) : when;
  const seconds = Math.max(0, Math.round((now.getTime() - date.getTime()) / 1000));
  if (seconds < 45) return "just now";
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 36) return `${hours} h ago`;
  return `${Math.round(hours / 24)} d ago`;
}

/** An absolute time for a tooltip, in the reader's locale and zone. */
export function fullTime(when: Date | string): string {
  const date = typeof when === "string" ? new Date(when) : when;
  return date.toLocaleString();
}

/** The event's type as words: `result_submitted` → `Result submitted`. */
export function eventName(event: BoardEvent): string {
  const words = event.kind.type.replace(/_/g, " ");
  return words.charAt(0).toUpperCase() + words.slice(1);
}

function str(value: unknown): string | undefined {
  return typeof value === "string" ? value : undefined;
}

/** One line on what the event did, when there is more to say than its name. */
export function eventDetail(event: BoardEvent): string | undefined {
  const k = event.kind;
  switch (k.type) {
    case "task_created":
      return str(k.state) === "blocked" ? "blocked on its deps" : undefined;
    case "task_claimed":
      return str(k.worker) ? `by ${String(k.worker)}` : undefined;
    case "task_cancelled":
    case "lease_released":
      return str(k.reason);
    case "result_submitted": {
      const autonomy = str(k.autonomy);
      return autonomy ? `at ${autonomy}${k.review === true ? ", sampled for review" : ""}` : undefined;
    }
    case "result_rejected":
      return str(k.feedback);
    case "comment_added":
      return str(k.body);
    case "command_rejected":
      return [str(k.rule), str(k.reason)].filter(Boolean).join(": ");
    default:
      return undefined;
  }
}

/** A value as indented JSON text, for inputs and results. */
export function pretty(value: unknown): string {
  if (typeof value === "string") return value;
  return JSON.stringify(value, null, 2);
}

/**
 * A result as text a person reads and a diff compares line by line: a
 * string as it is; an object of strings (a release-notes draft's
 * `markdown`) as each field under its name, its newlines kept; anything
 * else as indented JSON.
 */
export function resultText(value: unknown): string {
  if (typeof value === "string") return value;
  if (value && typeof value === "object" && !Array.isArray(value)) {
    const entries = Object.entries(value as Record<string, unknown>);
    if (entries.length > 0 && entries.every(([, v]) => typeof v === "string")) {
      if (entries.length === 1) return String(entries[0]?.[1]);
      return entries.map(([k, v]) => `${k}:\n${String(v)}`).join("\n\n");
    }
  }
  return pretty(value);
}

/** A rate as a whole percentage, or a dash when nothing was reviewed. */
export function percent(rate: number | null | undefined): string {
  return rate === null || rate === undefined ? "–" : `${Math.round(rate * 100)}%`;
}
