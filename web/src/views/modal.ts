// A dialog with a title, a body and actions, as the New task form has. The
// form's submit runs `onSubmit`; while it runs, the submit button is off,
// so a double click sends one request.

import { ApiError } from "../api";
import { h, type Child } from "../dom";
import type { Ctx } from "./context";

export interface ModalOptions {
  id: string;
  title: string;
  subtitle?: Child;
  body: Child[];
  /** The submit button's label; no submit button when absent. */
  submit?: string;
  /** "danger" for a submit that takes something away. */
  tone?: "danger";
  cancel?: string;
  /** Run on submit. Resolve to close; throw to keep the dialog open with the error shown. */
  onSubmit?: () => Promise<void>;
}

export interface Modal {
  dialog: HTMLDialogElement;
  error: HTMLElement;
  close(): void;
}

export function openModal(ctx: Ctx, options: ModalOptions): Modal {
  const titleId = `${options.id}-title`;
  const dialog = h("dialog", { class: "modal", id: options.id, attrs: { "aria-labelledby": titleId } });
  const error = h("p", { class: "form-error", attrs: { role: "alert" } });
  const close = (): void => {
    dialog.close();
  };
  const submit = options.submit
    ? h("button", { class: `btn ${options.tone === "danger" ? "danger" : "primary"}`, attrs: { type: "submit" } }, options.submit)
    : null;
  const form = h(
    "form",
    {
      attrs: { method: "dialog", novalidate: "" },
      on: {
        submit: (e) => {
          e.preventDefault();
          if (!options.onSubmit || !submit || submit.disabled) return;
          error.textContent = "";
          submit.disabled = true;
          options
            .onSubmit()
            .then(close)
            .catch((err: unknown) => {
              if (err instanceof ApiError && err.signedOut) {
                close();
                ctx.fail(err);
                return;
              }
              error.textContent =
                err instanceof ApiError
                  ? `The board refused it: ${err.reason}`
                  : err instanceof Error && err.message
                    ? err.message
                    : "The board did not answer. Try again.";
            })
            .finally(() => {
              submit.disabled = false;
            });
        },
      },
    },
    h(
      "div",
      { class: "modal-head" },
      h(
        "div",
        null,
        h("h2", { id: titleId }, options.title),
        options.subtitle ? h("p", { class: "muted small" }, options.subtitle) : null,
      ),
      h("button", { class: "icon-btn", attrs: { type: "button", "aria-label": "Close" }, on: { click: close } }, "×"),
    ),
    ...options.body,
    error,
    h(
      "div",
      { class: "modal-actions" },
      h("button", { class: "btn ghost", attrs: { type: "button" }, on: { click: close } }, options.cancel ?? (submit ? "Cancel" : "Done")),
      submit,
    ),
  );
  dialog.append(form);
  dialog.addEventListener("close", () => {
    dialog.remove();
  });
  document.body.append(dialog);
  dialog.showModal();
  return { dialog, error, close };
}

/** A labelled field: the label, the control and an optional hint. */
export function fieldBlock(id: string, label: Child, control: HTMLElement, hint?: Child): HTMLElement {
  return h(
    "div",
    { class: "field-block" },
    h("label", { class: "field", attrs: { for: id } }, label),
    control,
    hint ? h("span", { class: "muted small" }, hint) : null,
  );
}
