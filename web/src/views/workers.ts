// Workers: who can take which tasks, where they run, and what they hold
// now (week 6, day 5). The list is GET /workers; a worker's detail adds its
// claims, current and past, from GET /workers/{id}/tasks. An admin person
// invites a worker, rotates its token and disables or enables it, through
// the registry routes. A token never reaches the page: an invite and a
// rotate answer with a one-time join code for the worker's machine.

import type { Demand, InviteAnswer, Pool, Seen, Task, Worker, WorkerClaim, WorkerHistory, WorkerItem } from "../api";
import { h, replace } from "../dom";
import { ago, fullTime } from "../format";
import { href } from "../router";
import type { Ctx, View } from "./context";
import { fieldBlock, openModal } from "./modal";
import { empty, pageHeader, updatedLabel } from "./parts";

/** Where a worker runs, from its last request since the board started. */
export function location(seen: Seen | undefined): string {
  if (!seen) return "not seen since the board started";
  const where = seen.local ? "this machine" : (seen.address ?? "another machine");
  return seen.tls ? `${where} · over TLS` : where;
}

/** When a worker was last heard from: "seen 5 min ago". */
export function lastSeen(seen: Seen | undefined, now: Date = new Date()): string {
  return seen ? `seen ${ago(seen.at, now)}` : "not seen yet";
}

export type WorkerState = "disabled" | "working" | "idle";

export function workerState(worker: Pick<Worker, "status">, current: number): WorkerState {
  if (worker.status === "disabled") return "disabled";
  return current > 0 ? "working" : "idle";
}

const OUTCOME_LABELS: Record<WorkerClaim["outcome"], string> = {
  claimed: "claimed",
  in_progress: "in progress",
  awaiting_approval: "awaiting approval",
  approved: "approved",
  rejected: "rejected",
  applied: "applied",
  released: "released",
  expired: "lease expired",
  cancelled: "cancelled",
};

export function outcomeLabel(outcome: WorkerClaim["outcome"]): string {
  return OUTCOME_LABELS[outcome];
}

/** How many tasks each worker holds now: claimed or in progress, by holder. */
export function holders(tasks: readonly Pick<Task, "state" | "holder">[]): Map<string, number> {
  const out = new Map<string, number>();
  for (const task of tasks) {
    if (!task.holder || (task.state !== "claimed" && task.state !== "in_progress")) continue;
    out.set(task.holder, (out.get(task.holder) ?? 0) + 1);
  }
  return out;
}

/** The command to run on the worker's machine. */
export function joinCommand(invite: Pick<InviteAnswer, "code" | "ca_fingerprint">, boardUrl: string): string {
  const parts = ["board worker join", `--url ${boardUrl.replace(/\/+$/, "")}`, `--code ${invite.code}`];
  if (invite.ca_fingerprint) parts.push(`--fingerprint ${invite.ca_fingerprint}`);
  return parts.join(" \\\n  ");
}

/** A worker's labels as `key=value`, in key order; none for a worker without. */
export function labelPairs(labels: Record<string, string> | undefined): string[] {
  return Object.entries(labels ?? {})
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    .map(([k, v]) => `${k}=${v}`);
}

/** How a limit reads after "capped by" (week 7, day 6). */
export function limitWords(limit: string): string {
  switch (limit) {
    case "max":
      return "the pool's max";
    case "max_concurrent":
      return "a task type's max_concurrent";
    case "provider":
      return "provider capacity";
    case "budget":
      return "the daily budget";
    case "board":
      return "the board's --max-scaled";
    default:
      return limit;
  }
}

/**
 * A pool's size in one line (week 7, design decision 19): its limits, what
 * the queue wants of it now, what runs, and since day 6 the limit that
 * holds it back, such as "3 wanted, 1 running, capped by provider capacity".
 */
export function poolSize(pool: Pool, demand: Demand | undefined): string {
  const { min, max } = pool.pool.scale;
  const limits = min === max ? `${max} instance${max === 1 ? "" : "s"}` : `${min} to ${max} instances`;
  const share = demand?.pools.find((p) => p.pool === pool.name);
  if (!share) return limits;
  if (share.asked === undefined) return `${limits} · ${share.queued} queued for it, wants ${share.wanted}`;
  let line = `${limits} · ${share.queued} queued for it, ${share.asked} wanted, ${share.running ?? 0} running`;
  if (share.capped_by) line += `, capped by ${limitWords(share.capped_by)} at ${share.size ?? 0}`;
  if (share.budget) {
    const used = Math.round(share.budget.used_hours * 10) / 10;
    line += ` · ${used} of ${share.budget.hours_per_day} worker-hours today`;
  }
  return line;
}

const WORKER_ID = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;

export function workersView(ctx: Ctx, main: HTMLElement, selected: string | undefined): View {
  const updated = updatedLabel();
  const admin = ctx.session.admin;
  const invite = h(
    "button",
    { class: "btn primary", attrs: { type: "button", hidden: admin ? undefined : "" }, on: { click: () => { openInvite(); } } },
    "Invite a worker",
  );
  const list = h("nav", { class: "worker-list", attrs: { "aria-label": "Workers" } });
  const detail = h("section", { class: "card worker-detail", attrs: { "aria-live": "polite" } });
  const poolsCard = h("section", { class: "card pools", attrs: { "aria-labelledby": "pools-title", "data-testid": "pools" } });
  replace(
    main,
    pageHeader("Workers", "Who can take which tasks, where they run, and what they are doing now.", updated.el, invite),
    h("div", { class: "workers-grid" }, list, detail),
    poolsCard,
  );

  let workers: WorkerItem[] = [];
  let history: WorkerHistory | null = null;
  /** How many tasks each worker holds now, from the tasks' holders. */
  let held = new Map<string, number>();

  async function refresh(): Promise<void> {
    const [list, tasks, pools, demand] = await Promise.all([ctx.api.workers(), ctx.api.tasks(), ctx.api.pools(), ctx.api.demand()]);
    workers = list.sort((a, b) => a.id.localeCompare(b.id));
    held = holders(tasks);
    const current = workers.find((w) => w.id === selected) ?? workers[0];
    history = current ? await ctx.api.workerTasks(current.id) : null;
    drawList(current?.id);
    drawDetail(current);
    drawPools(pools, demand);
    updated.touch();
  }

  /** The pools a scaler may start workers from; an admin person changes a pool's size. */
  function drawPools(pools: Pool[], demand: Demand): void {
    replace(
      poolsCard,
      h("h2", { id: "pools-title" }, `Pools · ${pools.length}`),
      h(
        "p",
        { class: "muted small" },
        "Kinds of agent worker the scaler may start when tasks wait. Every change is an event with who and why.",
      ),
      pools.length
        ? h(
            "ul",
            { class: "pool-list" },
            pools.map((p) =>
              h(
                "li",
                { class: "pool-row", attrs: { "data-pool": p.name } },
                h(
                  "div",
                  { class: "row-main" },
                  h("span", { class: "row-title mono" }, p.name, h("span", { class: "muted small" }, ` · ${p.pool.provider}`)),
                  h("span", { class: "row-meta", attrs: { "data-testid": "pool-size" } }, poolSize(p, demand)),
                  h(
                    "div",
                    { class: "caps" },
                    p.pool.worker.capabilities.map((c) => h("code", { class: "cap" }, c)),
                    labelPairs(p.pool.worker.labels).map((l) => h("code", { class: "cap label" }, l)),
                  ),
                ),
                admin
                  ? h("button", { class: "btn", attrs: { type: "button" }, on: { click: () => { openPool(p); } } }, "Change size")
                  : null,
              ),
            ),
          )
        : empty("No pool. Pools come from pools/*.yaml when the board starts."),
    );
  }

  function openPool(pool: Pool): void {
    const number = (id: string, value: number): HTMLInputElement =>
      h("input", { id, attrs: { type: "number", min: "0", max: "64", step: "1", inputmode: "numeric", value: String(value) } });
    const min = number("pool-min", pool.pool.scale.min);
    const max = number("pool-max", pool.pool.scale.max);
    const reason = h("textarea", { id: "pool-reason", attrs: { name: "reason", rows: "2", required: "" } });
    openModal(ctx, {
      id: "pool-modal",
      title: `Change ${pool.name}`,
      subtitle: "How many of its workers the scaler may run. The event keeps your reason.",
      body: [
        fieldBlock("pool-min", "Fewest instances", min, "Kept running even when nothing waits."),
        fieldBlock("pool-max", "Most instances", max),
        fieldBlock("pool-reason", "Reason, kept in the event", reason),
      ],
      submit: "Change pool",
      onSubmit: async () => {
        const why = reason.value.trim();
        if (!why) throw new Error("Give a reason: the event keeps it.");
        const scale = { min: Number(min.value), max: Number(max.value) };
        if (!Number.isInteger(scale.min) || !Number.isInteger(scale.max) || scale.min < 0 || scale.max < 0) {
          throw new Error("Give whole numbers of instances.");
        }
        if (scale.min > scale.max) throw new Error("The fewest cannot be more than the most.");
        await ctx.api.changePool(pool.name, scale, why, pool.revision);
        ctx.say(`${pool.name} may run ${scale.min} to ${scale.max} instances now.`);
        await refresh();
      },
    });
    max.focus();
  }

  function drawList(currentId: string | undefined): void {
    replace(
      list,
      workers.length
        ? workers.map((w) => {
            const state = workerState(w, held.get(w.id) ?? 0);
            return h(
              "a",
              {
                class: `worker-card${w.status === "disabled" ? " off" : ""}`,
                attrs: {
                  href: href({ view: "workers", id: w.id }),
                  "aria-current": w.id === currentId ? "true" : undefined,
                  "data-worker": w.id,
                },
              },
              h("span", { class: `dot worker-${state}`, attrs: { "aria-hidden": "true" } }),
              h(
                "span",
                { class: "row-main" },
                h("span", { class: "row-title mono" }, w.id),
                h("span", { class: "row-meta" }, w.status === "disabled" ? "disabled" : w.seen ? `${location(w.seen)} · ${lastSeen(w.seen)}` : location(w.seen)),
              ),
              h("span", { class: `chip kind-${w.kind}` }, w.kind),
            );
          })
        : empty("No worker yet."),
    );
  }

  function drawDetail(worker: WorkerItem | undefined): void {
    if (!worker || !history) {
      replace(detail, empty("Pick a worker."));
      return;
    }
    const state = workerState(worker, history.current.length);
    const self = worker.id === ctx.session.worker.id;
    const actions: HTMLElement[] = [];
    if (admin && worker.status === "active" && worker.kind !== "human") {
      actions.push(h("button", { class: "btn", attrs: { type: "button" }, on: { click: () => { openRotate(worker); } } }, "Rotate token"));
    }
    if (admin && worker.status === "active" && !self) {
      actions.push(h("button", { class: "btn danger", attrs: { type: "button" }, on: { click: () => { openDisable(worker); } } }, "Disable"));
    }
    if (admin && worker.status === "disabled") {
      actions.push(h("button", { class: "btn", attrs: { type: "button" }, on: { click: () => { enable(worker); } } }, "Enable"));
    }
    replace(
      detail,
      h(
        "header",
        { class: "worker-head" },
        h(
          "div",
          null,
          h(
            "h2",
            { class: "worker-name" },
            h("span", { class: "mono" }, worker.id),
            h("span", { class: `chip kind-${worker.kind}` }, worker.kind),
            h("span", { class: `chip worker-state worker-${state}`, attrs: { "data-testid": "worker-state" } }, state),
          ),
          h(
            "p",
            { class: "muted small", attrs: { "data-testid": "worker-where" } },
            `Owner ${worker.owner} · ${location(worker.seen)} · version ${worker.version}`,
            worker.seen
              ? [" · ", h("time", { attrs: { datetime: worker.seen.at, title: fullTime(worker.seen.at) } }, lastSeen(worker.seen))]
              : null,
          ),
        ),
        actions.length ? h("div", { class: "actions" }, actions) : null,
      ),
      h(
        "div",
        { class: "caps", attrs: { "aria-label": "Task types it may take" } },
        worker.capabilities.length
          ? worker.capabilities.map((c) => h("code", { class: "cap" }, c))
          : h("span", { class: "muted small" }, "No task type."),
      ),
      labelRow(worker),
      h("h3", { id: "now-title" }, `Now · ${history.current.length}`),
      history.current.length
        ? h("ul", { class: "claims", attrs: { "aria-labelledby": "now-title", "data-testid": "current-claims" } }, history.current.map((c) => claimRow(c, `claimed ${ago(c.claimed_at)}`)))
        : h("p", { class: "muted small", attrs: { "data-testid": "current-claims" } }, "No claim held."),
      h("h3", { id: "past-title" }, `History · ${history.past.length}`),
      history.past.length
        ? h(
            "ul",
            { class: "claims", attrs: { "aria-labelledby": "past-title" } },
            history.past.map((c) => claimRow(c, ago(c.decided_at ?? c.ended_at ?? c.claimed_at), c.outcome)),
          )
        : h("p", { class: "muted small" }, "No past claim."),
    );
  }

  /** The worker's labels, set by an admin; tasks will require them (design decision 18). */
  function labelRow(worker: WorkerItem): HTMLElement {
    const pairs = labelPairs(worker.labels);
    return h(
      "div",
      { class: "caps labels", attrs: { "aria-label": "Labels", "data-testid": "worker-labels" } },
      pairs.length
        ? pairs.map((p) => h("code", { class: "cap label" }, p))
        : h("span", { class: "muted small" }, "No label."),
    );
  }

  function claimRow(claim: WorkerClaim, when: string, outcome?: WorkerClaim["outcome"]): HTMLElement {
    return h(
      "li",
      null,
      h(
        "a",
        { class: "claim", attrs: { href: href({ view: "task", id: claim.task }), "data-task": claim.task } },
        h("span", { class: "row-title" }, claim.title),
        h("code", { class: "muted small" }, claim.task_type),
        h("span", { class: "spacer" }),
        outcome ? h("span", { class: `chip outcome-${outcome}`, attrs: { title: claim.reason } }, outcomeLabel(outcome)) : null,
        h("span", { class: "age" }, when),
      ),
    );
  }

  function showCode(title: string, what: string, answer: InviteAnswer): void {
    const until = new Date(answer.expires_at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    openModal(ctx, {
      id: "code-modal",
      title,
      subtitle: `Run this on the worker's machine. The code works once, until ${until}; the token goes straight to that machine and is never shown here.`,
      body: [
        h("pre", { class: "code-block", attrs: { "data-testid": "join-command" } }, joinCommand(answer, boardOrigin())),
        h("p", { class: "muted small" }, what),
        boardOrigin().startsWith("http://") && !/^http:\/\/(localhost|127\.|\[::1\])/.test(boardOrigin())
          ? h("p", { class: "callout" }, "This page is plain http://. A worker on another machine needs the board's https:// address in --url.")
          : null,
      ],
    });
  }

  function openInvite(): void {
    const id = h("input", { id: "invite-id", attrs: { name: "id", autocomplete: "off", spellcheck: "false" } });
    const kind = h(
      "select",
      { id: "invite-kind", attrs: { name: "kind" } },
      (["agent", "copilot", "connector", "human"] as const).map((k) => h("option", { attrs: { value: k } }, k)),
    );
    const owner = h("input", { id: "invite-owner", attrs: { name: "owner", autocomplete: "off" } });
    owner.value = ctx.session.worker.owner;
    const types = [...ctx.policies].map((p) => p.task_type).sort();
    const boxes = types.map((t) => h("input", { attrs: { type: "checkbox", name: "capabilities", value: t } }));
    openModal(ctx, {
      id: "invite-modal",
      title: "Invite a worker",
      subtitle: "Registers the worker and gives a one-time code for its machine. An existing worker gets a new code.",
      body: [
        fieldBlock("invite-id", "Worker id", id, "Letters, digits, '.', '_' and '-'."),
        fieldBlock("invite-kind", "Kind", kind),
        fieldBlock("invite-owner", "Owner", owner, "The person or team answerable for it."),
        h(
          "fieldset",
          { class: "caps-pick" },
          h("legend", { class: "field" }, "Task types it may take"),
          types.map((t, i) => h("label", { class: "check" }, boxes[i], h("code", null, t))),
        ),
      ],
      submit: "Invite",
      onSubmit: async () => {
        const name = id.value.trim();
        if (!WORKER_ID.test(name)) throw new Error("Name the worker with letters, digits, '.', '_' and '-'.");
        const existing = workers.find((w) => w.id === name);
        const capabilities = boxes.filter((b) => b.checked).map((b) => b.value);
        const answer = existing
          ? await ctx.api.inviteWorker(name)
          : await ctx.api.inviteWorker(name, {
              kind: kind.value as Worker["kind"],
              owner: owner.value.trim() || ctx.session.worker.owner,
              capabilities,
            });
        selected = name;
        ctx.navigate({ view: "workers", id: name });
        const w = answer.worker;
        showCode(
          `Join code for ${w.id}`,
          `${existing ? "Invites" : "Registers"} ${w.id} as ${w.kind === "agent" ? "an" : "a"} ${w.kind}${w.capabilities.length ? ` that may take ${w.capabilities.join(", ")}` : ""}, owned by ${w.owner}.`,
          answer,
        );
      },
    });
    id.focus();
  }

  function openRotate(worker: Worker): void {
    openModal(ctx, {
      id: "rotate-modal",
      title: `Rotate ${worker.id}'s token`,
      subtitle: "Its token stops working now, and so do its claims' heartbeats. Its machine joins again with a one-time code.",
      body: [],
      submit: "Rotate token",
      tone: "danger",
      onSubmit: async () => {
        const answer = await ctx.api.rotateWorker(worker.id);
        await refresh();
        showCode(`New code for ${worker.id}`, `The old token of ${worker.id} no longer works.`, answer);
      },
    });
  }

  function openDisable(worker: Worker): void {
    const reason = h("textarea", { id: "disable-reason", attrs: { name: "reason", rows: "2", placeholder: "A lost laptop, a retired agent…" } });
    openModal(ctx, {
      id: "disable-modal",
      title: `Disable ${worker.id}`,
      subtitle: "Its tokens stop working and every task it holds goes back to the queue. You can enable it again later.",
      body: [fieldBlock("disable-reason", h("span", null, "Reason", h("span", { class: "muted" }, " (optional)")), reason)],
      submit: "Disable",
      tone: "danger",
      onSubmit: async () => {
        await ctx.api.disableWorker(worker.id, reason.value.trim() || undefined);
        ctx.say(`Disabled ${worker.id}. Its claims are back in the queue.`);
        await refresh();
      },
    });
    reason.focus();
  }

  function enable(worker: Worker): void {
    ctx.api
      .enableWorker(worker.id)
      .then(() => {
        ctx.say(`Enabled ${worker.id}. Invite it or rotate its token to give its machine a new one.`);
        return refresh();
      })
      .catch(ctx.fail);
  }

  return { refresh };
}

/** The board's address as this page reaches it. */
function boardOrigin(): string {
  return window.location.origin;
}
