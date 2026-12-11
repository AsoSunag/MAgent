// Hash routes, so the board serves one page at /ui/ and a reload or a
// shared link opens the same view.

import { TASK_STATES, type TaskState } from "./api";

export type Route =
  | { view: "inbox" }
  | { view: "tasks"; state?: TaskState; type?: string; q?: string }
  | { view: "task"; id: string }
  | { view: "runs" }
  | { view: "ladder" }
  | { view: "workers"; id?: string };

export function parseRoute(hash: string): Route {
  const [path = "", query = ""] = hash.replace(/^#/, "").split("?", 2);
  const parts = path.split("/").filter(Boolean);
  const params = new URLSearchParams(query);
  if (parts[0] === "tasks" && parts[1]) return { view: "task", id: decodeURIComponent(parts[1]) };
  if (parts[0] === "runs") return { view: "runs" };
  if (parts[0] === "ladder") return { view: "ladder" };
  if (parts[0] === "workers") return parts[1] ? { view: "workers", id: decodeURIComponent(parts[1]) } : { view: "workers" };
  if (parts[0] === "tasks") {
    const route: Route = { view: "tasks" };
    const state = params.get("state");
    if (state && (TASK_STATES as readonly string[]).includes(state)) route.state = state as TaskState;
    const type = params.get("type");
    if (type) route.type = type;
    const q = params.get("q");
    if (q) route.q = q;
    return route;
  }
  return { view: "inbox" };
}

export function href(route: Route): string {
  switch (route.view) {
    case "inbox":
      return "#/inbox";
    case "task":
      return `#/tasks/${encodeURIComponent(route.id)}`;
    case "runs":
      return "#/runs";
    case "ladder":
      return "#/ladder";
    case "workers":
      return route.id ? `#/workers/${encodeURIComponent(route.id)}` : "#/workers";
    case "tasks": {
      const params = new URLSearchParams();
      if (route.state) params.set("state", route.state);
      if (route.type) params.set("type", route.type);
      if (route.q) params.set("q", route.q);
      const qs = params.toString();
      return qs ? `#/tasks?${qs}` : "#/tasks";
    }
  }
}
