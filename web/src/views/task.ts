// One task: its inputs, its latest result and its history, every event of
// GET /tasks/{id}/events including refusals. Inputs and results are often
// written by someone else (an issue author, an agent), so they are shown as
// plain text, never as markup (design decision 13).

import type { BoardEvent, Task } from "../api";
import { h, replace } from "../dom";
import { actorLabel, ago, eventDetail, eventName, fullTime, pretty } from "../format";
import { href } from "../router";
import type { Ctx, View } from "./context";
import { createdAgo, stateChip, typeChip, updatedLabel } from "./parts";

/** The result the task holds now: the latest submit's, unless a reject sent it back. */
export function currentResult(events: readonly BoardEvent[]): { result: unknown; event: BoardEvent } | null {
  for (let i = events.length - 1; i >= 0; i--) {
    const event = events[i];
    if (!event) continue;
    if (event.kind.type === "result_rejected") return null;
    if (event.kind.type === "result_submitted") return { result: event.kind.result, event };
  }
  return null;
}

export function taskView(ctx: Ctx, main: HTMLElement, id: string): View {
  const updated = updatedLabel();
  const head = h("header", { class: "task-header" });
  const left = h("div", { class: "stack" });
  const history = h("section", { class: "card", attrs: { "aria-labelledby": "history-title" } });
  replace(
    main,
    h("a", { class: "back", attrs: { href: href({ view: "inbox" }) } }, "← Inbox"),
    head,
    h("div", { class: "detail-grid" }, left, history),
    h("p", { class: "muted small" }, updated.el),
  );

  async function refresh(): Promise<void> {
    const [task, events] = await Promise.all([ctx.api.task(id), ctx.api.events(id)]);
    drawHeader(task);
    drawLeft(task, events);
    drawHistory(events);
    updated.touch();
  }

  function drawHeader(task: Task): void {
    document.title = `${task.title} · MAgent`;
    replace(
      head,
      h("h1", null, task.title),
      h(
        "div",
        { class: "meta-line" },
        stateChip(task),
        typeChip(task.task_type),
        h("span", null, `from ${actorLabel(task.created_by)}`),
        createdAgo(task),
        task.holder ? h("span", null, `held by ${task.holder}`) : null,
        h("code", { class: "muted small" }, task.id),
      ),
    );
  }

  function drawLeft(task: Task, events: BoardEvent[]): void {
    const result = currentResult(events);
    const by = task.submission ? actorLabel(task.submission.by) : null;
    replace(
      left,
      h(
        "section",
        { class: "card", attrs: { "aria-labelledby": "inputs-title" } },
        h("div", { class: "card-head" }, h("h2", { id: "inputs-title" }, "Inputs"), untrustedNote()),
        h("pre", { class: "text", attrs: { "data-testid": "inputs" } }, pretty(task.inputs)),
      ),
      result
        ? h(
            "section",
            { class: "card", attrs: { "aria-labelledby": "result-title" } },
            h(
              "div",
              { class: "card-head" },
              h("h2", { id: "result-title" }, "Result"),
              h("span", { class: "muted small" }, by ? `submitted by ${by}` : actorLabel(result.event.actor)),
            ),
            h("pre", { class: "text", attrs: { "data-testid": "result" } }, pretty(result.result)),
          )
        : null,
      task.feedback
        ? h(
            "section",
            { class: "card feedback", attrs: { "aria-labelledby": "feedback-title" } },
            h("h2", { id: "feedback-title" }, "Feedback from the last review"),
            h("p", { class: "text" }, task.feedback),
          )
        : null,
      task.state === "awaiting_approval"
        ? h(
            "p",
            { class: "callout" },
            "This result waits for a person. Approve or reject it with ",
            h("code", null, `board approve ${task.id}`),
            " or ",
            h("code", null, "board reject"),
            "; the buttons come to this page next.",
          )
        : null,
    );
  }

  function drawHistory(events: BoardEvent[]): void {
    replace(
      history,
      h("h2", { id: "history-title" }, `History · ${events.length}`),
      h(
        "ol",
        { class: "timeline" },
        events.map((event) => {
          const detail = eventDetail(event);
          const refused = event.kind.type === "command_rejected";
          return h(
            "li",
            { class: refused ? "refused" : undefined, attrs: { "data-event": event.kind.type } },
            h("span", { class: "tl-dot", attrs: { "aria-hidden": "true" } }),
            h(
              "div",
              null,
              h("span", { class: "tl-name" }, eventName(event)),
              detail ? h("span", { class: "tl-detail text" }, detail) : null,
              h(
                "span",
                { class: "tl-who" },
                `${actorLabel(event.actor)} · `,
                h("time", { attrs: { datetime: event.at, title: fullTime(event.at) } }, ago(event.at)),
              ),
            ),
          );
        }),
      ),
    );
  }

  return { refresh };
}

function untrustedNote(): HTMLElement {
  return h("span", { class: "muted small" }, "Shown as plain text");
}
