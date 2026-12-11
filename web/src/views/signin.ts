// The sign-in page (design decision 13): a person pastes their human worker's
// token once. The board swaps it for a session cookie the page cannot read,
// and the field is cleared, so the token is kept nowhere in the page.

import { ApiError, type Api, type Session } from "../api";
import { h } from "../dom";

export function signInView(api: Api, onSignedIn: (session: Session) => void): HTMLElement {
  const error = h("p", { class: "form-error", attrs: { role: "alert" } });
  const input = h("input", {
    id: "token",
    attrs: {
      type: "password",
      name: "token",
      autocomplete: "off",
      spellcheck: "false",
      required: "",
      placeholder: "mgt_…",
      "aria-describedby": "token-help",
    },
  });
  const button = h("button", { class: "btn primary", attrs: { type: "submit" } }, "Sign in");
  const form = h(
    "form",
    {
      class: "signin-card",
      attrs: { "aria-labelledby": "signin-title" },
      on: {
        submit: (event) => {
          event.preventDefault();
          const token = input.value.trim();
          if (!token) return;
          button.disabled = true;
          error.textContent = "";
          api
            .signIn(token)
            .then((session) => {
              input.value = "";
              onSignedIn(session);
            })
            .catch((e: unknown) => {
              error.textContent = signInError(e);
              input.select();
            })
            .finally(() => {
              button.disabled = false;
            });
        },
      },
    },
    h("div", { class: "brand brand-dark" }, logo(), h("span", null, "MAgent")),
    h("h1", { id: "signin-title" }, "Sign in to the board"),
    h(
      "p",
      { class: "muted", id: "token-help" },
      "Paste the token of your own human worker, the one you use with ",
      h("code", null, "board"),
      " at the command line. The board swaps it for a session that lasts 12 hours; this page never keeps the token.",
    ),
    h("label", { class: "field", attrs: { for: "token" } }, "Your worker token"),
    input,
    error,
    button,
    h(
      "p",
      { class: "muted small" },
      "Only people sign in. Agent, copilot, connector and admin tokens are refused.",
    ),
  );
  return h("main", { class: "signin" }, form);
}

function signInError(e: unknown): string {
  if (e instanceof ApiError) {
    if (e.status === 401) return "The board does not know this token, or it was revoked.";
    if (e.status === 403) return e.reason;
    if (e.status === 429) return "Too many unknown tokens from this address. Wait a minute and try again.";
    return e.reason;
  }
  return "The board did not answer. Is it running?";
}

/** The MAgent mark, drawn with DOM calls. */
export function logo(): SVGSVGElement {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("width", "28");
  svg.setAttribute("height", "28");
  svg.setAttribute("viewBox", "0 0 28 28");
  svg.setAttribute("aria-hidden", "true");
  const rect = document.createElementNS(ns, "rect");
  rect.setAttribute("width", "28");
  rect.setAttribute("height", "28");
  rect.setAttribute("rx", "8");
  rect.setAttribute("class", "logo-bg");
  const path = document.createElementNS(ns, "path");
  path.setAttribute("d", "M7 19V9l7 6 7-6v10");
  path.setAttribute("class", "logo-mark");
  svg.append(rect, path);
  return svg;
}
