// The inbox: what GET /inbox returns for this person, the same lists
// `board inbox` prints. Results they may review, then queued tasks they may
// claim. A row opens the task, where a person approves or rejects; claiming
// stays with the CLI and Claude, which do the work.

import { h, replace } from "../dom";
import type { Ctx, View } from "./context";
import { empty, pageHeader, taskRow, updatedLabel } from "./parts";

export function inboxView(ctx: Ctx, main: HTMLElement, onCounts: (review: number) => void): View {
  const updated = updatedLabel();
  const refreshButton = h("button", { class: "btn ghost", attrs: { type: "button" } }, "Refresh");
  const review = h("section", { class: "list", attrs: { "aria-labelledby": "review-title" } });
  const claim = h("section", { class: "list", attrs: { "aria-labelledby": "claim-title" } });
  replace(
    main,
    pageHeader(
      "Inbox",
      "What you may review or claim next, by the same rules the board enforces.",
      updated.el,
      refreshButton,
    ),
    review,
    claim,
  );

  async function refresh(): Promise<void> {
    const inbox = await ctx.api.inbox();
    onCounts(inbox.review.length);
    replace(
      review,
      h("h2", { id: "review-title" }, `To review · ${inbox.review.length}`),
      inbox.review.length
        ? inbox.review.map((task) => taskRow(task))
        : empty("Nothing waits for your review."),
    );
    replace(
      claim,
      h("h2", { id: "claim-title" }, `To claim · ${inbox.claim.length}`),
      inbox.claim.length
        ? inbox.claim.map((task) => taskRow(task, "Claim it from the CLI or Claude Code"))
        : empty("No queued task of a type you may claim."),
    );
    updated.touch();
  }

  refreshButton.addEventListener("click", () => {
    refresh().catch(ctx.fail);
  });
  return { refresh };
}
