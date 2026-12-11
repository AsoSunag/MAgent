// MAgent's web UI (week 6, design decision 13): a person's window on the
// board, not a new authority. It calls the routes the CLI calls, signed in
// with a session cookie, and renders every string the board returns as text.

import "./style.css";

import { Api, ApiError, type Policy, type Session, type Task } from "./api";
import { h, replace } from "./dom";
import { href, parseRoute, type Route } from "./router";
import type { Ctx, View } from "./views/context";
import { inboxView } from "./views/inbox";
import { ladderView } from "./views/ladder";
import { openNewTask } from "./views/new-task";
import { runsView } from "./views/runs";
import { logo, signInView } from "./views/signin";
import { taskView } from "./views/task";
import { tasksView } from "./views/tasks";
import { workersView } from "./views/workers";

/** Each view's name, for the tab's title until the view sets its own. */
const TITLES: Record<Route["view"], string> = {
  inbox: "Inbox",
  tasks: "Tasks",
  task: "Task",
  runs: "Runs",
  ladder: "Ladder",
  workers: "Workers",
};

/** How often an open view reloads while the tab is visible. */
const REFRESH_MS = 10_000;

const api = new Api();
const root = document.getElementById("app") ?? document.body;

let current: View | null = null;
let timer: number | undefined;

async function start(): Promise<void> {
  const session = await api.session();
  if (session) await shell(session);
  else showSignIn();
}

function showSignIn(): void {
  stopTimer();
  current = null;
  document.title = "Sign in · MAgent";
  replace(
    root,
    signInView(api, (session) => {
      shell(session).catch(fatal);
    }),
  );
  root.querySelector<HTMLInputElement>("#token")?.focus();
}

async function shell(session: Session): Promise<void> {
  let policies: Policy[] = await api.policies();
  const main = h("main", { class: "content", id: "main", attrs: { tabindex: "-1" } });
  const toast = h("div", { class: "toast", attrs: { role: "status", "aria-live": "polite" } });
  const reviewCount = h("span", { class: "count", attrs: { hidden: "" } });
  const navLink = (route: Route, label: string, ...extra: (HTMLElement | string)[]): HTMLAnchorElement =>
    h("a", { class: "nav", attrs: { href: href(route), "data-view": route.view } }, label, ...extra);
  const nav = h(
    "nav",
    { class: "sidebar", attrs: { "aria-label": "Main" } },
    h("div", { class: "brand" }, logo(), h("span", null, "MAgent")),
    h(
      "button",
      { class: "btn primary new-task", attrs: { type: "button" }, on: { click: () => { ctx.newTask(); } } },
      "+ New task",
    ),
    navLink({ view: "inbox" }, "Inbox", reviewCount),
    navLink({ view: "tasks" }, "Tasks"),
    navLink({ view: "runs" }, "Runs"),
    navLink({ view: "ladder" }, "Ladder"),
    navLink({ view: "workers" }, "Workers"),
    h("div", { class: "spacer" }),
    h(
      "div",
      { class: "me" },
      h("div", { class: "avatar", attrs: { "aria-hidden": "true" } }, session.worker.owner.charAt(0).toUpperCase()),
      h(
        "div",
        { class: "me-text" },
        h("span", { class: "me-name" }, session.worker.owner),
        h("span", { class: "me-sub" }, `${session.worker.kind} · ${session.worker.id}`),
      ),
    ),
    h(
      "button",
      {
        class: "nav signout",
        attrs: { type: "button" },
        on: {
          click: () => {
            api.signOut().catch(() => undefined).finally(showSignIn);
          },
        },
      },
      "Sign out",
    ),
  );
  replace(root, h("a", { class: "skip", attrs: { href: "#main" } }, "Skip to content"), h("div", { class: "layout" }, nav, main), toast);

  let toastTimer: number | undefined;
  const say = (text: string): void => {
    toast.textContent = text;
    toast.classList.add("shown");
    window.clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => {
      toast.classList.remove("shown");
    }, 4000);
  };

  const reloadPolicies = async (): Promise<void> => {
    policies = await api.policies();
  };

  const ctx: Ctx = {
    api,
    session,
    say,
    get policies() {
      return policies;
    },
    navigate: (route) => {
      const target = href(route);
      if (location.hash === target) render();
      else location.hash = target;
    },
    newTask: (type) => {
      openNewTask(
        ctx,
        (task: Task) => {
          say(`Created “${task.title}”`);
          ctx.navigate({ view: "inbox" });
        },
        type,
      );
    },
    fail: (error) => {
      if (error instanceof ApiError && error.signedOut) {
        showSignIn();
        return;
      }
      say(error instanceof ApiError ? error.reason : "The board did not answer.");
    },
  };

  const setCount = (n: number): void => {
    reviewCount.textContent = String(n);
    reviewCount.toggleAttribute("hidden", n === 0);
    reviewCount.setAttribute("aria-label", `${n} to review`);
  };

  function render(): void {
    current?.dispose?.();
    const route = parseRoute(location.hash);
    for (const link of nav.querySelectorAll<HTMLAnchorElement>("a.nav")) {
      const view = route.view === "task" ? "tasks" : route.view;
      if (link.dataset.view === view) link.setAttribute("aria-current", "page");
      else link.removeAttribute("aria-current");
    }
    document.title = `${TITLES[route.view]} · MAgent`;
    switch (route.view) {
      case "inbox":
        current = inboxView(ctx, main, setCount);
        break;
      case "tasks":
        current = tasksView(ctx, main, route);
        break;
      case "task":
        current = taskView(ctx, main, route.id);
        break;
      case "runs":
        current = runsView(ctx, main);
        break;
      case "ladder":
        current = ladderView(ctx, main, reloadPolicies);
        break;
      case "workers":
        current = workersView(ctx, main, route.id);
        break;
    }
    refresh();
  }

  function refresh(): void {
    current?.refresh?.().catch(ctx.fail);
  }

  stopTimer();
  window.onhashchange = render;
  timer = window.setInterval(() => {
    if (document.visibilityState !== "visible") return;
    refresh();
    // Types and who may create them change on the board too (day 2).
    api
      .policies()
      .then((p) => {
        policies = p;
      })
      .catch(() => undefined);
    // The inbox count in the sidebar, whichever view is open.
    api
      .inbox()
      .then((inbox) => { setCount(inbox.review.length); })
      .catch(() => undefined);
  }, REFRESH_MS);
  api
    .inbox()
    .then((inbox) => { setCount(inbox.review.length); })
    .catch(() => undefined);
  render();
}

function stopTimer(): void {
  if (timer !== undefined) window.clearInterval(timer);
  timer = undefined;
  window.onhashchange = null;
}

function fatal(error: unknown): void {
  if (error instanceof ApiError && error.signedOut) {
    showSignIn();
    return;
  }
  replace(
    root,
    h(
      "main",
      { class: "signin" },
      h(
        "div",
        { class: "signin-card" },
        h("h1", null, "The board did not answer"),
        h("p", { class: "muted" }, error instanceof Error ? error.message : String(error)),
        h("button", { class: "btn primary", attrs: { type: "button" }, on: { click: () => { location.reload(); } } }, "Try again"),
      ),
    ),
  );
}

start().catch(fatal);
