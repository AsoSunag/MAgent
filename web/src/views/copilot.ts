// Copilot mode in the task view (week 7, day 7). On a queued task a person
// presses "Claim a worker as copilot": the task is held for them until a
// worker whose labels match takes the request, and the panel says where it
// stands. Once one has, the two chat here; the worker proposes a result, and
// only the person submits it, with the chat attached as the transcript.
//
// Messages and proposals are written by a worker (and so, through it, by
// whatever it read), so they are shown as plain text (design decision 13).

import { ApiError, type ChatMessage, type CopilotStatus, type Task } from "../api";
import { h, replace } from "../dom";
import { ago, fullTime, resultText } from "../format";
import type { Ctx } from "./context";

/** How long one read of the chat waits on the board for a new message. */
const WAIT_S = 20;

/** Where a waiting request stands, in a sentence. */
export function copilotWaitNote(status: Pick<CopilotStatus, "ahead" | "pools" | "capped_by" | "unmatched" | "workers">): string {
  if (status.unmatched) {
    return "No active worker and no pool can take this request: none has labels that meet the task's requirements. Cancel it, or ask an admin to label a worker.";
  }
  const place = status.ahead === 0 ? "you are next" : `${status.ahead} ahead of you`;
  const pool = status.pools[0];
  if (status.capped_by && pool) return `Waiting for a copilot: ${place}. The ${pool} pool is capped by ${status.capped_by}.`;
  if (status.workers.length === 0 && pool) return `Waiting for a copilot: ${place}. The ${pool} pool is starting one.`;
  return `Waiting for a copilot: ${place}.`;
}

/** The latest proposal in a chat, if the worker made one. */
export function latestProposal(messages: readonly ChatMessage[]): ChatMessage | null {
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i];
    if (message?.author === "worker" && message.proposal !== undefined) return message;
  }
  return null;
}

export interface CopilotPanel {
  el: HTMLElement;
  /** Redraw for the task as the view last read it. */
  update(task: Task): Promise<void>;
  dispose(): void;
}

export function copilotPanel(ctx: Ctx, refreshTask: () => Promise<void>): CopilotPanel {
  const el = h("div");
  const person = ctx.session.worker.owner;
  // The chat is drawn once per lease, so a message being typed survives
  // the refresh timer; messages are appended as they come.
  let chatFor: string | null = null;
  let disposed = false;
  let messages: ChatMessage[] = [];
  let list: HTMLElement | null = null;
  let proposalBox: HTMLElement | null = null;

  const refused = (error: HTMLElement) => (e: unknown) => {
    if (e instanceof ApiError && e.signedOut) {
      ctx.fail(e);
      return;
    }
    error.textContent = e instanceof ApiError ? `The board refused it: ${e.reason}` : "The board did not answer. Try again.";
  };

  function button(label: string, cls: string, onClick: (b: HTMLButtonElement) => void): HTMLButtonElement {
    const b = h("button", { class: `btn ${cls}`, attrs: { type: "button" } }, label);
    b.addEventListener("click", () => {
      onClick(b);
    });
    return b;
  }

  /** Run a call with `b` disabled, then reload the task. */
  function act(b: HTMLButtonElement, error: HTMLElement, call: () => Promise<unknown>, done: string): void {
    error.textContent = "";
    b.disabled = true;
    call()
      .then(() => {
        ctx.say(done);
        return refreshTask();
      })
      .catch(refused(error))
      .finally(() => {
        b.disabled = false;
      });
  }

  function card(...children: (Node | null)[]): HTMLElement {
    return h(
      "section",
      { class: "card copilot", attrs: { "aria-labelledby": "copilot-title", "data-testid": "copilot" } },
      h("h2", { id: "copilot-title" }, "Copilot"),
      ...children,
    );
  }

  function drawOffer(task: Task): void {
    const error = h("p", { class: "form-error", attrs: { role: "alert" } });
    const claim = button("Claim a worker as copilot", "primary", (b) => {
      act(b, error, () => ctx.api.requestCopilot(task.id), "Asked for a copilot. The task is held for you.");
    });
    replace(
      el,
      card(
        h("p", { class: "muted small" }, "Work this task with an agent whose labels meet its requirements: it chats with you here and proposes a result, and you submit it."),
        error,
        h("div", { class: "decide-actions" }, claim),
      ),
    );
  }

  function drawWaiting(task: Task, status: CopilotStatus): void {
    const mine = status.person === person;
    const error = h("p", { class: "form-error", attrs: { role: "alert" } });
    const cancel = mine
      ? button("Cancel request", "ghost", (b) => {
          act(b, error, () => ctx.api.cancelCopilot(task.id), "Copilot request cancelled.");
        })
      : null;
    replace(
      el,
      card(
        h(
          "p",
          { class: status.unmatched ? "callout unmatched" : "callout", attrs: { "data-testid": "copilot-waiting" } },
          mine ? copilotWaitNote(status) : `Held for ${status.person}, who asked for a copilot ${ago(status.requested_at)}.`,
        ),
        error,
        cancel ? h("div", { class: "decide-actions" }, cancel) : null,
      ),
    );
  }

  function drawChat(task: Task, status: CopilotStatus, lease: string): void {
    const mine = status.person === person;
    list = h(
      "ol",
      { class: "chat", attrs: { "aria-live": "polite", "data-testid": "chat" } },
      h("li", { class: "muted small" }, `No messages yet: ${status.worker ?? "the worker"} is getting started.`),
    );
    proposalBox = h("div");
    messages = [];
    const error = h("p", { class: "form-error", attrs: { role: "alert" } });
    const input = h("textarea", { id: "chat-input", attrs: { name: "message", rows: "2", placeholder: `Write to ${status.worker ?? "the worker"}` } });
    const send = button("Send", "primary", (b) => {
      const text = input.value.trim();
      if (!text) {
        input.focus();
        return;
      }
      error.textContent = "";
      b.disabled = true;
      ctx.api
        .say(lease, text)
        .then((message) => {
          input.value = "";
          add([message]);
        })
        .catch(refused(error))
        .finally(() => {
          b.disabled = false;
        });
    });
    const leave = button("Hand back to the queue", "ghost", (b) => {
      act(b, error, () => ctx.api.release(lease), "The copilot session ended. The task is back in the queue.");
    });
    replace(
      el,
      card(
        h("p", { class: "muted small" }, `${status.worker ?? "A worker"} is ${status.person}'s copilot on this task.`),
        list,
        proposalBox,
        mine ? h("label", { class: "field", attrs: { for: "chat-input" } }, "Message") : null,
        mine ? input : null,
        error,
        mine ? h("div", { class: "decide-actions" }, leave, send) : null,
      ),
    );
    void follow(task, lease, mine);
  }

  /** Append new messages, and show the latest proposal with its Submit button. */
  function add(fresh: readonly ChatMessage[]): void {
    const known = new Set(messages.map((m) => m.seq));
    const added = fresh.filter((m) => !known.has(m.seq));
    if (added.length === 0 || !list) return;
    messages = [...messages, ...added].sort((a, b) => a.seq - b.seq);
    replace(
      list,
      messages.map((m) =>
        h(
          "li",
          { class: `chat-msg ${m.author}`, attrs: { "data-author": m.author } },
          h("span", { class: "chat-who" }, m.name, " · ", h("time", { attrs: { datetime: m.at, title: fullTime(m.at) } }, ago(m.at))),
          h("p", { class: "text" }, m.body),
        ),
      ),
    );
  }

  function drawProposal(task: Task, lease: string, mine: boolean): void {
    const proposal = latestProposal(messages);
    if (!proposalBox) return;
    if (!proposal) {
      replace(proposalBox);
      return;
    }
    const error = h("p", { class: "form-error", attrs: { role: "alert" } });
    const submit = mine
      ? button("Submit this result", "primary", (b) => {
          act(b, error, () => ctx.api.submitChat(lease, proposal.proposal), "Submitted, with the chat as its transcript. Another person approves it.");
        })
      : null;
    replace(
      proposalBox,
      h(
        "div",
        { class: "proposal", attrs: { "data-testid": "proposal" } },
        h("h3", null, "Proposed result"),
        h("pre", { class: "text" }, resultText(proposal.proposal)),
        error,
        submit ? h("div", { class: "decide-actions" }, submit) : null,
      ),
    );
  }

  /** Read the chat until the lease ends or the view goes away. */
  async function follow(task: Task, lease: string, mine: boolean): Promise<void> {
    let shown: number | null = null;
    // A function, not the bare test: both change while a read waits.
    const live = (): boolean => !disposed && chatFor === lease;
    while (live()) {
      try {
        const after = messages.at(-1)?.seq ?? 0;
        const fresh = await ctx.api.messages(lease, after, shown === null ? 0 : WAIT_S);
        if (!live()) return;
        add(fresh);
        const latest = latestProposal(messages)?.seq ?? -1;
        if (latest !== shown) {
          shown = latest;
          drawProposal(task, lease, mine);
        }
      } catch (e) {
        if (e instanceof ApiError && e.signedOut) {
          ctx.fail(e);
          return;
        }
        // The session ended (submitted, released, cancelled, expired), or
        // the board did not answer: reload the task, which redraws.
        chatFor = null;
        await refreshTask().catch(ctx.fail);
        return;
      }
    }
  }

  async function update(task: Task): Promise<void> {
    if (task.state === "queued" && !task.copilot) {
      chatFor = null;
      drawOffer(task);
      return;
    }
    if (!task.copilot) {
      chatFor = null;
      replace(el);
      return;
    }
    const status = await ctx.api.copilot(task.id);
    if (!status) {
      chatFor = null;
      replace(el);
      return;
    }
    if (status.state === "waiting") {
      chatFor = null;
      drawWaiting(task, status);
      return;
    }
    if (!status.lease) {
      chatFor = null;
      replace(el, card(h("p", { class: "muted small" }, `${status.worker ?? "A worker"} is ${status.person}'s copilot on this task.`)));
      return;
    }
    if (chatFor === status.lease) return;
    chatFor = status.lease;
    drawChat(task, status, status.lease);
  }

  return {
    el,
    update,
    dispose() {
      disposed = true;
    },
  };
}
