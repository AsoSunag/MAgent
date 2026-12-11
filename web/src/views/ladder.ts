// The autonomy ladder: each task type's rung beside its approval and
// rework rates from GET /metrics/ladder, the numbers `board metrics`
// prints (design decision 13). An admin person moves a type to another
// rung, with a reason the event keeps beside the rates at that moment, and
// creates a type from the chore template (design decision 16). Recent
// changes come from each type's policy events.

import type { BoardEvent, Metrics, MetricsRow, Policy, Rung } from "../api";
import { h, replace } from "../dom";
import { actorLabel, ago, fullTime, percent } from "../format";
import type { Ctx, View } from "./context";
import { fieldBlock, openModal } from "./modal";
import { empty, pageHeader, updatedLabel } from "./parts";

export const RUNGS: readonly Rung[] = ["L0", "L1", "L2", "L3", "L4"];

/** What a rung does with a result, in one line. */
export function rungEffect(rung: Rung): string {
  switch (rung) {
    case "L0":
    case "L1":
    case "L2":
      return "Every result waits for a person.";
    case "L3":
      return "Results apply on submit, except a sample that waits for a person.";
    case "L4":
      return "Results apply on submit. Only failures reach a person.";
  }
}

/** A policy change, as the Recent changes list shows it. */
export interface Change {
  type: string;
  what: string;
  why?: string | undefined;
  event: BoardEvent;
}

/** The policy events of every type, newest first, as changes: who did what and why. */
export function changes(events: readonly BoardEvent[], type: string): Change[] {
  const out: Change[] = [];
  for (const event of events) {
    const k = event.kind as { type: string; from?: string; to?: string; reason?: string | null; channel?: string | null; policy?: { autonomy?: string } };
    const via = k.channel ? ` · ${k.channel}` : "";
    if (k.type === "autonomy_changed") {
      out.push({ type, what: `${type} moved from ${k.from ?? "?"} to ${k.to ?? "?"}${via}`, why: k.reason ?? undefined, event });
    } else if (k.type === "policy_created" && event.actor.kind !== "system") {
      // The seeds from policies/ at a board's first start are not news.
      out.push({ type, what: `${type} created at ${k.policy?.autonomy ?? "L0"}${via}`, why: k.reason ?? undefined, event });
    }
  }
  return out;
}

/** The task type name rules the board checks. */
export const TYPE_NAME = /^[a-z0-9][a-z0-9._-]{0,63}$/;

export function validTypeName(name: string): boolean {
  return TYPE_NAME.test(name) && !name.includes("..");
}

/** An input schema from field names, one per line: each a text field, none required. */
export function schemaFromFields(text: string): unknown {
  const names = text
    .split(/\r?\n/)
    .map((n) => n.trim())
    .filter(Boolean);
  if (!names.length) return undefined;
  const properties: Record<string, { type: string }> = {};
  for (const name of names) {
    if (!/^[A-Za-z_][A-Za-z0-9_-]{0,63}$/.test(name)) throw new Error(`“${name}” is not a field name: letters, digits, '_' and '-'.`);
    properties[name] = { type: "string" };
  }
  return { type: "object", properties };
}

export function ladderView(ctx: Ctx, main: HTMLElement, reloadPolicies: () => Promise<void>): View {
  const updated = updatedLabel();
  const admin = ctx.session.admin;
  const newType = h(
    "button",
    { class: "btn primary", attrs: { type: "button", hidden: admin ? undefined : "" }, on: { click: () => { openNewType(); } } },
    "New type",
  );
  const table = h("div", { class: "table-wrap" });
  const recent = h("section", { class: "card", attrs: { "aria-labelledby": "recent-title" } });
  replace(
    main,
    pageHeader(
      "Task types and the ladder",
      admin
        ? "Pick a rung to move a type. Every change is an event with your reason and the rates at the time."
        : "Each type's rung and its rates. An admin person moves a type to another rung.",
      updated.el,
      newType,
    ),
    h("div", { class: "ladder-grid" }, table, recent),
    h("p", { class: "muted small" }, "Approval and rework count results people reviewed. A dash means no person has reviewed a result of the type yet."),
  );

  let metrics: Metrics = { by_type: [], by_version: [] };

  async function refresh(): Promise<void> {
    const [ladder, details] = await Promise.all([
      ctx.api.ladder(),
      Promise.all(ctx.policies.map((p) => ctx.api.policy(p.task_type).then((d) => ({ type: p.task_type, d })))),
    ]);
    metrics = ladder;
    drawTable();
    const all = details
      .flatMap(({ type, d }) => changes(d.events, type))
      .sort((a, b) => (a.event.at < b.event.at ? 1 : a.event.at > b.event.at ? -1 : 0))
      .slice(0, 12);
    replace(
      recent,
      h("h2", { id: "recent-title" }, "Recent changes"),
      all.length
        ? h(
            "ol",
            { class: "changes" },
            all.map((c) =>
              h(
                "li",
                { attrs: { "data-change": c.event.kind.type } },
                h("span", { class: "change-what" }, c.what),
                c.why ? h("span", { class: "change-why text" }, `“${c.why}”`) : null,
                h(
                  "span",
                  { class: "muted small" },
                  `${actorLabel(c.event.actor)} · `,
                  h("time", { attrs: { datetime: c.event.at, title: fullTime(c.event.at) } }, ago(c.event.at)),
                ),
              ),
            ),
          )
        : empty("No change since the board started from its policy files."),
    );
    updated.touch();
  }

  function rowFor(type: string): MetricsRow | undefined {
    return metrics.by_type.find((r) => r.task_type === type);
  }

  function drawTable(): void {
    const policies = [...ctx.policies].sort((a, b) => a.task_type.localeCompare(b.task_type));
    replace(
      table,
      h(
        "table",
        { class: "tasks ladder" },
        h(
          "thead",
          null,
          h("tr", null, ["Task type", "Rung", "Approval", "Rework", "Reviewed"].map((c) => h("th", { attrs: { scope: "col" } }, c))),
        ),
        h(
          "tbody",
          null,
          policies.map((p) => {
            const row = rowFor(p.task_type);
            const reviewed = row ? row.approved + row.rejected : 0;
            return h(
              "tr",
              { attrs: { "data-type": p.task_type } },
              h("th", { attrs: { scope: "row" } }, h("code", null, p.task_type)),
              h(
                "td",
                null,
                h(
                  "div",
                  { class: "rungs", attrs: { role: "group", "aria-label": `${p.task_type} rung` } },
                  RUNGS.map((rung) => {
                    const current = rung === p.autonomy;
                    const below = RUNGS.indexOf(rung) < RUNGS.indexOf(p.autonomy);
                    return h(
                      "button",
                      {
                        class: `rung${current ? " current" : below ? " below" : ""}`,
                        attrs: {
                          type: "button",
                          "aria-label": `${p.task_type} to ${rung}`,
                          "aria-pressed": String(current),
                          disabled: current || !admin ? "" : undefined,
                        },
                        on: { click: () => { openRung(p, rung, row); } },
                      },
                      rung,
                    );
                  }),
                ),
              ),
              h("td", null, percent(row?.approval_rate)),
              h("td", null, percent(row?.rework_rate)),
              h("td", null, String(reviewed)),
            );
          }),
        ),
      ),
    );
  }

  function openRung(p: Policy, to: Rung, row: MetricsRow | undefined): void {
    const reason = h("textarea", { id: "rung-reason", attrs: { name: "reason", rows: "3", required: "" } });
    const reviewed = row ? row.approved + row.rejected : 0;
    const up = RUNGS.indexOf(to) > RUNGS.indexOf(p.autonomy);
    openModal(ctx, {
      id: "rung-modal",
      title: `Move ${p.task_type}`,
      subtitle: `from ${p.autonomy} to ${to}`,
      body: [
        h(
          "dl",
          { class: "stats" },
          h("div", null, h("dt", null, "Approval"), h("dd", null, percent(row?.approval_rate))),
          h("div", null, h("dt", null, "Rework"), h("dd", null, percent(row?.rework_rate))),
          h("div", null, h("dt", null, "Reviewed"), h("dd", null, String(reviewed))),
        ),
        h("p", { class: "callout" }, rungEffect(to)),
        up && RUNGS.indexOf(to) > 2 && !p.output_schema
          ? h("p", { class: "muted small" }, "Above L2 a result applies without a person, so the type needs an output schema. The board refuses the move without one.")
          : null,
        fieldBlock("rung-reason", "Reason, kept in the event", reason),
      ],
      submit: "Change rung",
      onSubmit: async () => {
        const why = reason.value.trim();
        if (!why) throw new Error("Give a reason: the event keeps it beside the rates.");
        await ctx.api.setRung(p.task_type, to, why, p.revision);
        await reloadPolicies();
        ctx.say(`${p.task_type} is at ${to} now.`);
        await refresh();
      },
    });
    reason.focus();
  }

  function openNewType(): void {
    const name = h("input", { id: "type-name", attrs: { name: "type", autocomplete: "off", spellcheck: "false" } });
    const description = h("textarea", { id: "type-description", attrs: { name: "description", rows: "2" } });
    const fields = h("textarea", { id: "type-fields", attrs: { name: "fields", rows: "3", placeholder: "description" } });
    const reason = h("textarea", { id: "type-reason", attrs: { name: "reason", rows: "2" } });
    let rung: Rung = "L0";
    const rungGroup = h("div", { class: "type-cards", attrs: { role: "radiogroup", "aria-label": "Starting rung" } });
    const drawRungs = (): void => {
      replace(
        rungGroup,
        (["L0", "L1", "L2"] as const).map((r) =>
          h(
            "button",
            {
              class: "type-card",
              attrs: { type: "button", role: "radio", "aria-checked": String(r === rung) },
              on: { click: () => { rung = r; drawRungs(); } },
            },
            h("span", { class: "type-card-name" }, h("span", { class: "chip rung" }, r)),
            h("span", { class: "muted small" }, rungEffect(r)),
          ),
        ),
      );
    };
    drawRungs();
    openModal(ctx, {
      id: "type-modal",
      title: "New task type",
      subtitle: "Starts from the chore template: people create it, a person or their copilot does it, and another person approves each result.",
      body: [
        fieldBlock("type-name", "Name", name, "Lowercase letters, digits, '-', '_' and '.'."),
        fieldBlock("type-description", h("span", null, "What it is for", h("span", { class: "muted" }, " (optional)")), description),
        fieldBlock(
          "type-fields",
          h("span", null, "Input fields", h("span", { class: "muted" }, " (optional)")),
          fields,
          "One name per line, each a text field. Left empty, the chore template's description field.",
        ),
        h("span", { class: "field" }, "Starting rung"),
        rungGroup,
        h("p", { class: "muted small" }, "A type above L2 needs an output schema: create it at L2 or below, or with board policy create."),
        fieldBlock("type-reason", "Reason, kept in the event", reason),
      ],
      submit: "Create type",
      onSubmit: async () => {
        const type = name.value.trim();
        if (!validTypeName(type)) throw new Error("Name it with lowercase letters, digits, '-', '_' and '.', starting with a letter or a digit.");
        if (ctx.policies.some((p) => p.task_type === type)) throw new Error(`There is already a type named ${type}.`);
        const why = reason.value.trim();
        if (!why) throw new Error("Give a reason: the event keeps it.");
        const schema = schemaFromFields(fields.value);
        await ctx.api.createType({
          type,
          autonomy: rung,
          reason: why,
          ...(description.value.trim() ? { description: description.value.trim() } : {}),
          ...(schema ? { input_schema: schema } : {}),
        });
        await reloadPolicies();
        ctx.say(`Created ${type} at ${rung}.`);
        await refresh();
      },
    });
    name.focus();
  }

  return { refresh };
}
