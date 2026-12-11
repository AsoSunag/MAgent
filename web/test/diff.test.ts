// "Reviews show what changed": a resubmitted result against the one before.

import { describe, expect, it } from "vitest";

import { MAX_CELLS, diffStat, lineDiff } from "../src/diff";

const signs = (before: string, after: string): string =>
  lineDiff(before, after)
    .map((l) => `${l.sign}${l.text}`)
    .join("|");

describe("lineDiff", () => {
  it("keeps equal text whole", () => {
    expect(signs("a\nb\n", "a\nb\n")).toBe(" a| b");
  });

  it("marks added, removed and changed lines", () => {
    expect(signs("a\nb\nc", "a\nB\nc\nd")).toBe(" a|-b|+B| c|+d");
    expect(signs("a\nb\nc", "a\nc")).toBe(" a|-b| c");
    expect(signs("", "x")).toBe("+x");
    expect(signs("x", "")).toBe("-x");
  });

  it("finds the common lines between edits", () => {
    const before = ["## What's new", "- A web UI", "- Tracing", "", "## Known limits"].join("\n");
    const after = ["## What's new", "- Web UI: inbox, approvals", "- Tracing", "  with Jaeger", "", "## Known limits"].join("\n");
    const lines = lineDiff(before, after);
    expect(diffStat(lines)).toEqual({ added: 2, removed: 1 });
    expect(lines.filter((l) => l.sign === " ").map((l) => l.text)).toEqual(["## What's new", "- Tracing", "", "## Known limits"]);
  });

  it("treats CRLF like LF", () => {
    expect(signs("a\r\nb", "a\nb")).toBe(" a| b");
  });

  it("gives up gracefully past the size limit", () => {
    const n = Math.ceil(Math.sqrt(MAX_CELLS)) + 10;
    const before = Array.from({ length: n }, (_, i) => `a${i}`).join("\n");
    const after = Array.from({ length: n }, (_, i) => `b${i}`).join("\n");
    const stat = diffStat(lineDiff(before, after));
    expect(stat).toEqual({ added: n, removed: n });
  });
});
