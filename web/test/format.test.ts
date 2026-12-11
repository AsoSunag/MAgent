import { describe, expect, it } from "vitest";

import type { BoardEvent } from "../src/api";
import { actorLabel, ago, eventDetail, eventName, ulidTime } from "../src/format";
import { parseRoute, href } from "../src/router";
import { matches } from "../src/views/tasks";
import { currentResult } from "../src/views/task";

function event(kind: BoardEvent["kind"]): BoardEvent {
  return { seq: 1, id: "e", task_id: "t", version: 1, at: "2026-12-11T10:00:00Z", actor: { kind: "system" }, kind };
}

describe("format", () => {
  it("names actors as people read them", () => {
    expect(actorLabel({ kind: "human", id: "gautier", worker: "gautier-copilot" })).toBe("gautier (via gautier-copilot)");
    expect(actorLabel({ kind: "human", id: "gautier", worker: "gautier" })).toBe("gautier");
    expect(actorLabel({ kind: "agent", worker: "drafter", version: "0.2.0" })).toBe("drafter 0.2.0");
    expect(actorLabel({ kind: "system" })).toBe("the board");
  });

  it("reads a ULID's time", () => {
    expect(ulidTime("01M9JSPSJ5KXNZRM8Y99THNSXK")?.toISOString()).toBe("2026-12-11T14:56:52.805Z");
    expect(ulidTime("short")).toBeNull();
  });

  it("says how long ago", () => {
    const now = new Date("2026-12-11T12:00:00Z");
    expect(ago("2026-12-11T11:59:30Z", now)).toBe("just now");
    expect(ago("2026-12-11T11:55:00Z", now)).toBe("5 min ago");
    expect(ago("2026-12-11T09:00:00Z", now)).toBe("3 h ago");
    expect(ago("2026-12-08T12:00:00Z", now)).toBe("3 d ago");
  });

  it("names events and their details", () => {
    expect(eventName(event({ type: "result_submitted" }))).toBe("Result submitted");
    expect(eventDetail(event({ type: "result_rejected", feedback: "shorter" }))).toBe("shorter");
    expect(eventDetail(event({ type: "command_rejected", rule: "approve.self", reason: "not your own" }))).toBe(
      "approve.self: not your own",
    );
    expect(eventDetail(event({ type: "result_submitted", autonomy: "L3", review: true }))).toBe("at L3, sampled for review");
  });

  it("finds the result a task holds now", () => {
    const submitted = event({ type: "result_submitted", result: { summary: "done" } });
    expect(currentResult([submitted])?.result).toEqual({ summary: "done" });
    expect(currentResult([submitted, event({ type: "result_rejected", feedback: "no" })])).toBeNull();
    expect(currentResult([])).toBeNull();
  });
});

describe("routes", () => {
  it("round-trips through the hash", () => {
    for (const route of [
      { view: "inbox" } as const,
      { view: "task", id: "01ABC" } as const,
      { view: "tasks", state: "queued", type: "chore", q: "readme" } as const,
    ]) {
      expect(parseRoute(href(route))).toEqual(route);
    }
  });

  it("falls back to the inbox and drops an unknown state", () => {
    expect(parseRoute("")).toEqual({ view: "inbox" });
    expect(parseRoute("#/nope")).toEqual({ view: "inbox" });
    expect(parseRoute("#/tasks?state=bogus")).toEqual({ view: "tasks" });
  });

  it("matches every search word", () => {
    const task = { id: "01ABC", title: "Tidy the README", task_type: "chore" };
    expect(matches(task, "readme tidy")).toBe(true);
    expect(matches(task, "readme install")).toBe(false);
    expect(matches(task, "chore")).toBe(true);
  });
});
