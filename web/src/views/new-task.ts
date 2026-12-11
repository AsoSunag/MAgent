// The New task form: only the types this person may create (`can_create`
// on GET /policies), with fields built from the type's input schema. It
// posts to POST /tasks, the CLI's route, with an idempotency key made when
// the form opens, so a double click or a retry creates one task.

import { ApiError, type Policy, type Task } from "../api";
import { h, replace } from "../dom";
import { collect, fieldsFor, type Field, type RawValue } from "../schema-form";
import type { Ctx } from "./context";

/** A fresh idempotency key. getRandomValues works on plain-HTTP LAN pages too, where randomUUID does not. */
export function newKey(): string {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return `web-${Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("")}`;
}

export function openNewTask(ctx: Ctx, onCreated: (task: Task) => void, preferred?: string): void {
  const creatable = ctx.policies.filter((p) => p.can_create).sort((a, b) => a.task_type.localeCompare(b.task_type));
  let selected: Policy | undefined =
    creatable.find((p) => p.task_type === preferred) ?? creatable.find((p) => p.task_type === "chore") ?? creatable[0];
  let key = newKey();
  let fields: Field[] = [];
  const controls = new Map<string, HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement>();
  const errors = new Map<string, HTMLElement>();

  const dialog = h("dialog", { class: "modal", attrs: { "aria-labelledby": "new-task-title" } });
  const formError = h("p", { class: "form-error", attrs: { role: "alert" } });
  const typeGroup = h("div", { class: "type-cards", attrs: { role: "radiogroup", "aria-label": "Task type" } });
  const title = h("input", { id: "new-title", attrs: { name: "title", required: "", autocomplete: "off" } });
  const titleError = h("span", { class: "field-error", attrs: { id: "new-title-error" } });
  const inputs = h("div", { class: "stack" });
  const submit = h("button", { class: "btn primary", attrs: { type: "submit" } }, "Create task");
  const close = (): void => {
    dialog.close();
  };

  const form = h(
    "form",
    { attrs: { method: "dialog", novalidate: "" }, on: { submit: (e) => { e.preventDefault(); send(); } } },
    h(
      "div",
      { class: "modal-head" },
      h(
        "div",
        null,
        h("h2", { id: "new-task-title" }, "New task"),
        h("p", { class: "muted small" }, "Only the types you may create are listed. The board checks the inputs again."),
      ),
      h("button", { class: "icon-btn", attrs: { type: "button", "aria-label": "Close" }, on: { click: close } }, "×"),
    ),
    typeGroup,
    h("label", { class: "field", attrs: { for: "new-title" } }, "Title"),
    title,
    titleError,
    inputs,
    formError,
    h(
      "div",
      { class: "modal-actions" },
      h("button", { class: "btn ghost", attrs: { type: "button" }, on: { click: close } }, "Cancel"),
      submit,
    ),
  );
  dialog.append(form);
  dialog.addEventListener("close", () => {
    dialog.remove();
  });
  document.body.append(dialog);

  if (!selected) {
    replace(
      form,
      h("h2", { id: "new-task-title" }, "New task"),
      h("p", null, "You may not create a task of any type. A board admin decides who creates which type."),
      h("div", { class: "modal-actions" }, h("button", { class: "btn", attrs: { type: "button" }, on: { click: close } }, "Close")),
    );
    dialog.showModal();
    return;
  }

  function drawTypes(): void {
    replace(
      typeGroup,
      creatable.map((p) =>
        h(
          "button",
          {
            class: "type-card",
            attrs: { type: "button", role: "radio", "aria-checked": String(p === selected), "data-type": p.task_type },
            on: {
              click: () => {
                if (p === selected) return;
                selected = p;
                key = newKey();
                drawTypes();
                drawInputs();
              },
            },
          },
          h("span", { class: "type-card-name" }, h("code", null, p.task_type), h("span", { class: "chip rung" }, p.autonomy)),
          h("span", { class: "muted small" }, rungBlurb(p)),
        ),
      ),
    );
  }

  function drawInputs(): void {
    fields = fieldsFor(selected?.input_schema);
    controls.clear();
    errors.clear();
    replace(inputs, fields.map(fieldControl));
  }

  function fieldControl(field: Field): HTMLElement {
    const id = `input-${field.name}`;
    const error = h("span", { class: "field-error", attrs: { id: `${id}-error` } });
    errors.set(field.name, error);
    const described = [field.description ? `${id}-help` : undefined, `${id}-error`].filter(Boolean).join(" ");
    const common = { id, attrs: { name: field.name, "aria-describedby": described, required: field.required ? "" : undefined } };
    let control: HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement;
    switch (field.kind) {
      case "textarea":
      case "json":
      case "list":
        control = h("textarea", { ...common, attrs: { ...common.attrs, rows: field.kind === "textarea" ? "4" : "3" } });
        break;
      case "select":
        control = h(
          "select",
          common,
          field.required ? null : h("option", { attrs: { value: "" } }, "—"),
          (field.options ?? []).map((o) => h("option", { attrs: { value: o } }, o)),
        );
        break;
      case "boolean":
        control = h("input", { ...common, attrs: { ...common.attrs, type: "checkbox" } });
        break;
      case "number":
      case "integer":
        control = h("input", { ...common, attrs: { ...common.attrs, type: "text", inputmode: field.kind === "integer" ? "numeric" : "decimal" } });
        break;
      case "text":
        control = h("input", { ...common, attrs: { ...common.attrs, type: "text", autocomplete: "off" } });
        break;
    }
    controls.set(field.name, control);
    const hint =
      field.kind === "list" ? "One per line." : field.kind === "json" ? "JSON." : field.pattern ? `Matches ${field.pattern}` : undefined;
    const help = [field.description, hint].filter(Boolean).join(" ");
    if (field.kind === "boolean") {
      return h("div", { class: "field-block" }, h("label", { class: "check" }, control, field.label), help ? h("span", { class: "muted small", id: `${id}-help` }, help) : null, error);
    }
    return h(
      "div",
      { class: "field-block" },
      h("label", { class: "field", attrs: { for: id } }, h("span", null, field.label, field.required ? null : h("span", { class: "muted" }, " (optional)"))),
      control,
      help ? h("span", { class: "muted small", attrs: { id: `${id}-help` } }, help) : null,
      error,
    );
  }

  function send(): void {
    if (!selected) return;
    formError.textContent = "";
    titleError.textContent = "";
    for (const el of errors.values()) el.textContent = "";
    const raw: Record<string, RawValue> = {};
    for (const [name, control] of controls) {
      raw[name] = control instanceof HTMLInputElement && control.type === "checkbox" ? control.checked : control.value;
    }
    const collected = collect(fields, raw);
    let ok = true;
    if (!title.value.trim()) {
      titleError.textContent = "A title is required";
      ok = false;
    }
    if (!collected.ok) {
      for (const [name, message] of Object.entries(collected.errors)) {
        const el = errors.get(name);
        if (el) el.textContent = message;
      }
      ok = false;
    }
    if (!ok || !collected.ok) return;
    submit.disabled = true;
    ctx.api
      .createTask({ task_type: selected.task_type, title: title.value.trim(), inputs: collected.inputs, idempotency_key: key })
      .then((task) => {
        dialog.close();
        onCreated(task);
      })
      .catch((e: unknown) => {
        if (e instanceof ApiError && e.signedOut) {
          dialog.close();
          ctx.fail(e);
          return;
        }
        formError.textContent = e instanceof ApiError ? `The board refused it: ${e.reason}` : "The board did not answer. Try again.";
      })
      .finally(() => {
        submit.disabled = false;
      });
  }

  drawTypes();
  drawInputs();
  dialog.showModal();
  title.focus();
}

function rungBlurb(p: Policy): string {
  switch (p.autonomy) {
    case "L0":
      return "A person does it; a person approves it.";
    case "L1":
      return "A person does it from an agent's draft.";
    case "L2":
      return "An agent does it; a person approves each result.";
    case "L3":
      return "Applied on submit; a sample waits for a person.";
    case "L4":
      return "Applied on submit, without review.";
  }
}
