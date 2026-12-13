// One task: its inputs, its latest result and its history, every event of
// GET /tasks/{id}/events including refusals. Inputs and results are often
// written by someone else (an issue author, an agent), so they are shown as
// plain text, never as markup (design decision 13).
//
// A result awaiting approval gets Approve and Reject, through the routes
// `board approve` and `board reject` call, so the board's rules hold: only
// people, never their own result. A resubmitted result shows what changed
// since the submission before it.
//
// A queued task offers "Claim a worker as copilot" (week 7, day 7): the
// copilot panel in copilot.ts holds the request, then the chat.

import { ApiError, type Actor, type BoardEvent, type Task } from "../api";
import { diffStat, lineDiff } from "../diff";
import { h, replace } from "../dom";
import { actorLabel, ago, eventDetail, eventName, fullTime, pretty, resultText } from "../format";
import { href } from "../router";
import type { Ctx, View } from "./context";
import { copilotPanel } from "./copilot";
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

/** Every result submitted for the task, oldest first. */
export function submissions(events: readonly BoardEvent[]): { result: unknown; event: BoardEvent }[] {
  return events
    .filter((event) => event.kind.type === "result_submitted")
    .map((event) => ({ result: event.kind.result, event }));
}

/** Whether `actor` is the signed-in person, at the CLI, in the UI or through their copilot. */
export function isPerson(actor: Actor | undefined, person: string): boolean {
  return actor?.kind === "human" && actor.id === person;
}

/**
 * The trace viewer's page for a run's trace: Jaeger's `<viewer>/trace/<id>`.
 * Null without a viewer or a well-formed W3C trace id, so nothing else
 * ever lands in the link.
 */
export function traceHref(viewer: string | null | undefined, traceId: string | null | undefined): string | null {
  if (!viewer || !traceId || !/^[0-9a-f]{32}$/.test(traceId)) return null;
  if (!/^https?:\/\/[^/\s]/.test(viewer)) return null;
  return `${viewer.replace(/\/+$/, "")}/trace/${traceId}`;
}

type Tab = "result" | "changes";

/** Why an unmatched task waits, in a sentence; null when it does not. */
export function unmatchedNote(task: Pick<Task, "requires" | "unmatched">): string | null {
  if (!task.unmatched || !task.requires?.length) return null;
  return "No active worker can take this task: none is allowed to claim it with labels that meet these requirements. An admin can label a worker, or register one.";
}

export function taskView(ctx: Ctx, main: HTMLElement, id: string): View {
  const updated = updatedLabel();
  const head = h("header", { class: "task-header" });
  const left = h("div", { class: "stack" });
  const decision = h("div");
  const copilot = copilotPanel(ctx, () => refresh());
  const history = h("section", { class: "card", attrs: { "aria-labelledby": "history-title" } });
  replace(
    main,
    h("a", { class: "back", attrs: { href: href({ view: "inbox" }) } }, "← Inbox"),
    head,
    h("div", { class: "detail-grid" }, h("div", { class: "stack" }, left, copilot.el, decision), history),
    h("p", { class: "muted small" }, updated.el),
  );
  let tab: Tab | null = null;
  // The decision panel is redrawn only when the task changes, so feedback
  // being typed survives the refresh timer.
  let decidedFor = "";
  // A run's trace id never changes once it has one, so it is asked for
  // only until it comes, and only when the board names a trace viewer.
  let traceLink: string | null = null;

  async function findTrace(): Promise<void> {
    if (traceLink || !ctx.session.trace_ui) return;
    try {
      const trace = await ctx.api.trace(id);
      traceLink = traceHref(ctx.session.trace_ui, trace.trace_id);
    } catch {
      // No link is better than a broken page: the trace is optional.
    }
  }

  async function refresh(): Promise<void> {
    const [task, events] = await Promise.all([ctx.api.task(id), ctx.api.events(id), findTrace()]);
    drawHeader(task);
    drawLeft(task, events);
    await copilot.update(task);
    const key = `${task.id}@${task.version}`;
    if (key !== decidedFor) {
      decidedFor = key;
      drawDecision(task);
    }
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
        task.holder ? h("span", null, "held by ", h("a", { attrs: { href: href({ view: "workers", id: task.holder }) } }, task.holder)) : null,
        task.parent ? h("a", { attrs: { href: href({ view: "task", id: task.parent }) } }, "part of a run") : null,
        traceLink
          ? h(
              "a",
              { attrs: { href: traceLink, target: "_blank", rel: "noopener noreferrer", "data-testid": "trace-link" } },
              "Trace ↗",
            )
          : null,
        h("code", { class: "muted small" }, task.id),
      ),
    );
  }

  function drawLeft(task: Task, events: BoardEvent[]): void {
    const result = currentResult(events);
    const all = submissions(events);
    const by = task.submission ? actorLabel(task.submission.by) : null;
    const index = result ? all.findIndex((s) => s.event.id === result.event.id) : -1;
    const previous = index > 0 ? all[index - 1] : undefined;
    // A resubmitted result opens on what changed; the reader can switch back.
    if (tab === null || (tab === "changes" && !previous)) tab = previous ? "changes" : "result";
    replace(
      left,
      h(
        "section",
        { class: "card", attrs: { "aria-labelledby": "inputs-title" } },
        h("div", { class: "card-head" }, h("h2", { id: "inputs-title" }, "Inputs"), untrustedNote()),
        h("pre", { class: "text", attrs: { "data-testid": "inputs" } }, pretty(task.inputs)),
      ),
      task.requires?.length ? requirementsCard(task) : null,
      result ? resultCard(result, index + 1, previous, by) : null,
      task.feedback
        ? h(
            "section",
            { class: "card feedback", attrs: { "aria-labelledby": "feedback-title" } },
            h("h2", { id: "feedback-title" }, "Feedback from the last review"),
            h("p", { class: "text", attrs: { "data-testid": "feedback" } }, task.feedback),
          )
        : null,
    );
  }

  /** The task's requirements on the claiming worker's labels (design decision 18). */
  function requirementsCard(task: Task): HTMLElement {
    const note = unmatchedNote(task);
    return h(
      "section",
      { class: "card", attrs: { "aria-labelledby": "requires-title" } },
      h("h2", { id: "requires-title" }, "Requires of the worker"),
      h(
        "div",
        { class: "caps", attrs: { "data-testid": "requires" } },
        (task.requires ?? []).map((r) => h("code", { class: "cap label" }, r)),
      ),
      note ? h("p", { class: "callout unmatched", attrs: { "data-testid": "unmatched" } }, note) : null,
    );
  }

  function resultCard(
    result: { result: unknown; event: BoardEvent },
    number: number,
    previous: { result: unknown; event: BoardEvent } | undefined,
    by: string | null,
  ): HTMLElement {
    const tabButton = (which: Tab, label: string): HTMLElement =>
      h(
        "button",
        {
          class: "tab",
          id: `tab-${which}`,
          attrs: { type: "button", role: "tab", "aria-selected": String(tab === which), "aria-controls": "result-panel" },
          on: {
            click: () => {
              tab = which;
              refresh().catch(ctx.fail);
            },
          },
        },
        label,
      );
    let panel: HTMLElement;
    if (tab === "changes" && previous) {
      const lines = lineDiff(resultText(previous.result), resultText(result.result));
      const stat = diffStat(lines);
      panel = h(
        "div",
        { class: "diff-wrap" },
        h(
          "p",
          { class: "muted small" },
          `Submission ${number} against submission ${number - 1} · `,
          h("span", { class: "add" }, `+${stat.added}`),
          " ",
          h("span", { class: "del" }, `−${stat.removed}`),
        ),
        h(
          "pre",
          { class: "diff", attrs: { "data-testid": "diff" } },
          lines.map((line) =>
            h(
              "span",
              { class: `diff-line ${line.sign === "+" ? "add" : line.sign === "-" ? "del" : ""}` },
              h("span", { class: "diff-sign", attrs: { "aria-hidden": "true" } }, line.sign === "-" ? "−" : line.sign),
              h("span", { class: "sr-only" }, line.sign === "+" ? "added: " : line.sign === "-" ? "removed: " : ""),
              line.text || " ",
            ),
          ),
        ),
      );
    } else {
      panel = h("pre", { class: "text", attrs: { "data-testid": "result" } }, resultText(result.result));
    }
    return h(
      "section",
      { class: "card", attrs: { "aria-labelledby": "result-title" } },
      h(
        "div",
        { class: "card-head" },
        h("h2", { id: "result-title" }, number > 1 ? `Result · submission ${number}` : "Result"),
        h("span", { class: "muted small" }, by ? `submitted by ${by}` : actorLabel(result.event.actor)),
      ),
      previous
        ? h(
            "div",
            { class: "tabs", attrs: { role: "tablist", "aria-label": "Result" } },
            tabButton("result", "Result"),
            tabButton("changes", `Changes since submission ${number - 1}`),
          )
        : null,
      h("div", { id: "result-panel", attrs: { role: previous ? "tabpanel" : undefined } }, panel),
      untrustedNote(),
    );
  }

  function drawDecision(task: Task): void {
    if (task.state !== "awaiting_approval") {
      replace(decision);
      return;
    }
    if (isPerson(task.submission?.by, ctx.session.worker.owner)) {
      replace(
        decision,
        h(
          "p",
          { class: "callout", attrs: { "data-testid": "own-result" } },
          "You submitted this result, yourself or through your copilot, so another person approves it. The board refuses it anyway.",
        ),
      );
      return;
    }
    const feedback = h("textarea", {
      id: "feedback",
      attrs: { name: "feedback", rows: "3", placeholder: "What to change, for the next attempt" },
    });
    const error = h("p", { class: "form-error", attrs: { role: "alert" } });
    const approve = h("button", { class: "btn primary", attrs: { type: "button" } }, "Approve");
    const reject = h("button", { class: "btn danger", attrs: { type: "button" } }, "Reject");
    const act = (button: HTMLButtonElement, call: () => Promise<unknown>, done: string): void => {
      error.textContent = "";
      approve.disabled = true;
      reject.disabled = true;
      call()
        .then(() => {
          ctx.say(done);
          decidedFor = "";
          return refresh();
        })
        .catch((e: unknown) => {
          if (e instanceof ApiError && e.signedOut) {
            ctx.fail(e);
            return;
          }
          error.textContent = e instanceof ApiError ? `The board refused it: ${e.reason}` : "The board did not answer. Try again.";
        })
        .finally(() => {
          approve.disabled = false;
          reject.disabled = false;
          button.blur();
        });
    };
    approve.addEventListener("click", () => {
      act(approve, () => ctx.api.approve(task.id), "Approved. The board recorded result_approved.");
    });
    reject.addEventListener("click", () => {
      const text = feedback.value.trim();
      if (!text) {
        error.textContent = "Say what to change: a rejection needs feedback for the next attempt.";
        feedback.focus();
        return;
      }
      act(reject, () => ctx.api.reject(task.id, text), "Rejected. The task is back in the queue with your feedback.");
    });
    replace(
      decision,
      h(
        "section",
        { class: "card decide", attrs: { "aria-labelledby": "decide-title" } },
        h("h2", { id: "decide-title" }, "Your review"),
        h("label", { class: "field", attrs: { for: "feedback" } }, "Feedback for the worker"),
        feedback,
        error,
        h("div", { class: "decide-actions" }, reject, approve),
      ),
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

  return {
    refresh,
    dispose() {
      copilot.dispose();
    },
  };
}

function untrustedNote(): HTMLElement {
  return h("span", { class: "muted small" }, "Shown as plain text");
}
