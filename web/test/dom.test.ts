// Design decision 13: untrusted text stays inert. Whatever a task's title,
// inputs or result hold, h() puts it in the page as text.

import { describe, expect, it } from "vitest";

import { h, isSafeUrl } from "../src/dom";

const MARKUP = `<img src=x onerror="alert(1)"><script>alert(2)</script>`;

describe("h", () => {
  it("sets strings as text, never as markup", () => {
    const el = h("pre", null, MARKUP, " and ", 42);
    expect(el.textContent).toBe(`${MARKUP} and 42`);
    expect(el.children).toHaveLength(0);
    expect(el.querySelector("img, script")).toBeNull();
  });

  it("nests elements and skips empty children", () => {
    const el = h("div", { class: "a" }, h("span", null, "x"), null, false, undefined, ["y", ["z"]]);
    expect(el.className).toBe("a");
    expect(el.textContent).toBe("xyz");
    expect(el.children).toHaveLength(1);
  });

  it("refuses inline handlers and script links", () => {
    expect(() => h("div", { attrs: { onclick: "alert(1)" } })).toThrow(/listeners/);
    expect(() => h("a", { attrs: { href: "javascript:alert(1)" } })).toThrow(/refusing/);
    expect(() => h("a", { attrs: { href: " JAVASCRIPT:alert(1)" } })).toThrow(/refusing/);
    expect(h("a", { attrs: { href: "#/tasks/1" } }).getAttribute("href")).toBe("#/tasks/1");
  });
});

describe("isSafeUrl", () => {
  it("allows routes, board paths and http(s)", () => {
    expect(isSafeUrl("#/inbox")).toBe(true);
    expect(isSafeUrl("/ui/")).toBe(true);
    expect(isSafeUrl("https://github.com/AsoSunag/MAgent/issues/1")).toBe(true);
  });

  it("refuses other schemes and protocol-relative links", () => {
    expect(isSafeUrl("javascript:alert(1)")).toBe(false);
    expect(isSafeUrl("data:text/html,<script>")).toBe(false);
    expect(isSafeUrl("//evil.example")).toBe(false);
  });
});
