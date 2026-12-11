// Every task on the board, filtered by state and type through GET /tasks,
// and by words in the title or id in the page.

import { TASK_STATES, type Task, type TaskState } from "../api";
import { h, replace } from "../dom";
import { stateLabel } from "../format";
import { href, type Route } from "../router";
import type { Ctx, View } from "./context";
import { createdAgo, empty, pageHeader, stateChip, updatedLabel } from "./parts";

type TasksRoute = Extract<Route, { view: "tasks" }>;

/** Whether a task matches the search words: every word in its title, id or type. */
export function matches(task: Pick<Task, "id" | "title" | "task_type">, q: string): boolean {
  const haystack = `${task.title} ${task.id} ${task.task_type}`.toLowerCase();
  return q
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean)
    .every((word) => haystack.includes(word));
}

export function tasksView(ctx: Ctx, main: HTMLElement, route: TasksRoute): View {
  const updated = updatedLabel();
  let tasks: Task[] = [];
  let q = route.q ?? "";

  const stateSelect = h(
    "select",
    { id: "filter-state", attrs: { name: "state" } },
    h("option", { attrs: { value: "" } }, "Any state"),
    TASK_STATES.map((s) => h("option", { attrs: { value: s } }, stateLabel(s))),
  );
  stateSelect.value = route.state ?? "";
  const types = [...new Set(ctx.policies.map((p) => p.task_type))].sort();
  if (route.type && !types.includes(route.type)) types.push(route.type);
  const typeSelect = h(
    "select",
    { id: "filter-type", attrs: { name: "type" } },
    h("option", { attrs: { value: "" } }, "Any type"),
    types.map((t) => h("option", { attrs: { value: t } }, t)),
  );
  typeSelect.value = route.type ?? "";
  const search = h("input", {
    id: "filter-q",
    attrs: { type: "search", name: "q", placeholder: "Words in the title or id", autocomplete: "off" },
  });
  search.value = q;

  const go = (): void => {
    const next: TasksRoute = { view: "tasks" };
    if (stateSelect.value) next.state = stateSelect.value as TaskState;
    if (typeSelect.value) next.type = typeSelect.value;
    if (q) next.q = q;
    ctx.navigate(next);
  };
  stateSelect.addEventListener("change", go);
  typeSelect.addEventListener("change", go);
  search.addEventListener("input", () => {
    q = search.value.trim();
    // Filter in place and keep the link current, without reloading the view.
    const next: TasksRoute = { ...route, view: "tasks" };
    if (q) next.q = q;
    else delete next.q;
    history.replaceState(null, "", href(next));
    draw();
  });

  const count = h("p", { class: "muted small", attrs: { "aria-live": "polite" } });
  const body = h("div", { class: "table-wrap" });
  replace(
    main,
    pageHeader("Tasks", "Every task on the board. Open one to see its inputs, result and history.", updated.el),
    h(
      "form",
      { class: "filters", attrs: { role: "search", "aria-label": "Filter tasks" }, on: { submit: (e) => { e.preventDefault(); } } },
      h("label", { class: "field" }, "State", stateSelect),
      h("label", { class: "field" }, "Type", typeSelect),
      h("label", { class: "field grow" }, "Search", search),
    ),
    count,
    body,
  );

  function draw(): void {
    const shown = q ? tasks.filter((t) => matches(t, q)) : tasks;
    count.textContent = `${shown.length} of ${tasks.length} task${tasks.length === 1 ? "" : "s"}`;
    if (!shown.length) {
      replace(body, empty(tasks.length ? "No task matches these words." : "No task matches these filters."));
      return;
    }
    replace(
      body,
      h(
        "table",
        { class: "tasks" },
        h(
          "thead",
          null,
          h("tr", null, ["Title", "Type", "State", "Holder", "Created"].map((c) => h("th", { attrs: { scope: "col" } }, c))),
        ),
        h(
          "tbody",
          null,
          shown.map((task) =>
            h(
              "tr",
              { attrs: { "data-task": task.id } },
              h("td", null, h("a", { attrs: { href: href({ view: "task", id: task.id }) } }, task.title)),
              h("td", null, h("code", null, task.task_type)),
              h("td", null, stateChip(task)),
              h("td", null, task.holder ?? "—"),
              h("td", null, createdAgo(task)),
            ),
          ),
        ),
      ),
    );
  }

  async function refresh(): Promise<void> {
    const list = await ctx.api.tasks({ state: route.state, type: route.type });
    // Newest first: task ids are ULIDs.
    tasks = list.sort((a, b) => (a.id < b.id ? 1 : a.id > b.id ? -1 : 0));
    draw();
    updated.touch();
  }

  return { refresh };
}
