// Pieces several views share.

import type { Task } from "../api";
import { h, type Child } from "../dom";
import { actorLabel, ago, fullTime, stateLabel, ulidTime } from "../format";
import { href } from "../router";

export function stateChip(task: Pick<Task, "state">): HTMLElement {
  return h("span", { class: `chip state-${task.state}` }, stateLabel(task.state));
}

export function typeChip(type: string): HTMLElement {
  return h("span", { class: "chip type" }, type);
}

/** When the task was created, as "5 min ago" with the full time on hover. */
export function createdAgo(task: Pick<Task, "id">): HTMLElement {
  const when = ulidTime(task.id);
  return h("span", { class: "age", attrs: { title: when ? fullTime(when) : undefined } }, ago(when));
}

/** A task as one row that opens its detail. */
export function taskRow(task: Task, note?: Child): HTMLElement {
  return h(
    "a",
    { class: "row", attrs: { href: href({ view: "task", id: task.id }), "data-task": task.id } },
    h("span", { class: `dot state-${task.state}`, attrs: { "aria-hidden": "true" } }),
    h(
      "span",
      { class: "row-main" },
      h("span", { class: "row-title" }, task.title),
      h("span", { class: "row-meta" }, `${task.task_type} · from ${actorLabel(task.created_by)}`),
    ),
    note ? h("span", { class: "row-note" }, note) : null,
    stateChip(task),
    createdAgo(task),
  );
}

export function pageHeader(title: string, subtitle: Child, ...actions: Child[]): HTMLElement {
  return h(
    "header",
    { class: "page-header" },
    h("div", null, h("h1", null, title), h("p", { class: "muted" }, subtitle)),
    actions.length ? h("div", { class: "actions" }, ...actions) : null,
  );
}

export function empty(text: Child): HTMLElement {
  return h("p", { class: "empty" }, text);
}

/** "Updated just now", kept fresh between refreshes. */
export function updatedLabel(): { el: HTMLElement; touch(): void } {
  const el = h("span", { class: "muted small", attrs: { "aria-live": "polite" } }, "Loading…");
  return {
    el,
    touch() {
      el.textContent = `Updated ${new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })}`;
    },
  };
}
