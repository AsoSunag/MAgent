// Runs: every task that has children, as a tree. A release-notes.run's
// plan spawns its summaries, draft, translations and sign-off (week 3); a
// plan from Claude spawns chores (week 6). The tree is built from each
// task's `parent`, from one GET /tasks.

import type { Task } from "../api";
import { h, replace } from "../dom";
import { href } from "../router";
import type { Ctx, View } from "./context";
import { createdAgo, empty, pageHeader, stateChip, updatedLabel } from "./parts";

export interface RunNode {
  task: Task;
  children: RunNode[];
}

/** The runs on the board: each task with children and no parent, its descendants below it, newest run first. */
export function runTrees(tasks: readonly Task[]): RunNode[] {
  const byParent = new Map<string, Task[]>();
  for (const task of tasks) {
    if (!task.parent) continue;
    const siblings = byParent.get(task.parent) ?? [];
    siblings.push(task);
    byParent.set(task.parent, siblings);
  }
  const ids = new Set(tasks.map((t) => t.id));
  const build = (task: Task, seen: Set<string>): RunNode => {
    seen.add(task.id);
    const children = (byParent.get(task.id) ?? [])
      .filter((child) => !seen.has(child.id))
      // Oldest first: the order the plan wrote them in.
      .sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))
      .map((child) => build(child, seen));
    return { task, children };
  };
  return tasks
    .filter((t) => (!t.parent || !ids.has(t.parent)) && byParent.has(t.id))
    .sort((a, b) => (a.id < b.id ? 1 : a.id > b.id ? -1 : 0))
    .map((root) => build(root, new Set()));
}

/** How many of a run's descendants are done, of how many. */
export function progress(node: RunNode): { done: number; total: number } {
  let done = 0;
  let total = 0;
  const walk = (n: RunNode): void => {
    for (const child of n.children) {
      total++;
      if (child.task.state === "done") done++;
      walk(child);
    }
  };
  walk(node);
  return { done, total };
}

export function runsView(ctx: Ctx, main: HTMLElement): View {
  const updated = updatedLabel();
  const body = h("div", { class: "stack" });
  replace(
    main,
    pageHeader("Runs", "Tasks that split into child tasks, with each child's state.", updated.el),
    body,
  );

  async function refresh(): Promise<void> {
    const trees = runTrees(await ctx.api.tasks());
    replace(
      body,
      trees.length
        ? trees.map((tree) => {
            const { done, total } = progress(tree);
            return h(
              "section",
              { class: "card run", attrs: { "aria-label": tree.task.title, "data-run": tree.task.id } },
              h(
                "div",
                { class: "card-head" },
                h(
                  "h2",
                  { class: "run-title" },
                  h("a", { attrs: { href: href({ view: "task", id: tree.task.id }) } }, tree.task.title),
                  h("code", { class: "muted small" }, tree.task.task_type),
                  stateChip(tree.task),
                ),
                h("span", { class: "muted small" }, `${done} of ${total} done`),
              ),
              h("ul", { class: "tree", attrs: { role: "tree", "aria-label": tree.task.title } }, tree.children.map((c) => node(c, 1))),
            );
          })
        : empty("No run yet. A release-notes.run, or a plan sent from Claude, shows up here with its child tasks."),
    );
    updated.touch();
  }

  function node(n: RunNode, level: number): HTMLElement {
    return h(
      "li",
      { attrs: { role: "treeitem", "aria-level": String(level), "aria-expanded": n.children.length ? "true" : undefined, "data-task": n.task.id } },
      h(
        "a",
        { class: "tree-row", attrs: { href: href({ view: "task", id: n.task.id }) } },
        h("span", { class: `dot state-${n.task.state}`, attrs: { "aria-hidden": "true" } }),
        h("span", { class: "row-title" }, n.task.title),
        h("code", { class: "muted small" }, n.task.task_type),
        h("span", { class: "spacer" }),
        stateChip(n.task),
        createdAgo(n.task),
      ),
      n.children.length ? h("ul", { attrs: { role: "group" } }, n.children.map((c) => node(c, level + 1))) : null,
    );
  }

  return { refresh };
}
