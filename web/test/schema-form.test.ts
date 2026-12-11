import { describe, expect, it } from "vitest";

import { collect, fieldsFor, labelFor } from "../src/schema-form";

/** The repo's policies' input schemas, as GET /policies serves them. */
const CHORE = { type: "object", properties: { description: { type: "string" } } };
const DRAFT = {
  type: "object",
  required: ["range"],
  properties: {
    range: { type: "string", pattern: "^v[0-9.]+\\.\\.v[0-9.]+$" },
    language: { type: "string", pattern: "^[a-z]{2}$" },
  },
};

describe("fieldsFor", () => {
  it("gives a chore's description a box of several lines, optional", () => {
    expect(fieldsFor(CHORE)).toEqual([{ name: "description", label: "Description", kind: "textarea", required: false }]);
  });

  it("keeps patterns and required fields, in the schema's order", () => {
    const fields = fieldsFor(DRAFT);
    expect(fields.map((f) => [f.name, f.kind, f.required, f.pattern])).toEqual([
      ["range", "text", true, "^v[0-9.]+\\.\\.v[0-9.]+$"],
      ["language", "text", false, "^[a-z]{2}$"],
    ]);
  });

  it("maps enums, numbers, booleans and string lists, and anything else to JSON", () => {
    const fields = fieldsFor({
      type: "object",
      properties: {
        tone: { enum: ["plain", "formal"] },
        count: { type: "integer", minimum: 1, maximum: 9 },
        ratio: { type: "number" },
        dry_run: { type: "boolean" },
        labels: { type: "array", items: { type: "string" } },
        extra: { type: "object" },
      },
    });
    expect(fields.map((f) => [f.name, f.kind])).toEqual([
      ["tone", "select"],
      ["count", "integer"],
      ["ratio", "number"],
      ["dry_run", "boolean"],
      ["labels", "list"],
      ["extra", "json"],
    ]);
    expect(fields[0]?.options).toEqual(["plain", "formal"]);
  });

  it("is empty for a schema that is not an object of properties", () => {
    expect(fieldsFor(undefined)).toEqual([]);
    expect(fieldsFor({ type: "object" })).toEqual([]);
    expect(fieldsFor("nope")).toEqual([]);
  });

  it("labels names as words", () => {
    expect(labelFor("base_ref")).toBe("Base ref");
    expect(labelFor("sampleEvery")).toBe("Sample every");
  });
});

describe("collect", () => {
  it("leaves out empty optional fields and keeps prose as typed", () => {
    const fields = fieldsFor(CHORE);
    expect(collect(fields, { description: "" })).toEqual({ ok: true, inputs: {} });
    expect(collect(fields, { description: "  two\nlines " })).toEqual({ ok: true, inputs: { description: "  two\nlines " } });
  });

  it("refuses a missing required field and a pattern mismatch", () => {
    const fields = fieldsFor(DRAFT);
    expect(collect(fields, {})).toEqual({ ok: false, errors: { range: "Range is required" } });
    const bad = collect(fields, { range: "1.1..1.2", language: "french" });
    expect(bad.ok).toBe(false);
    expect(!bad.ok && Object.keys(bad.errors)).toEqual(["range", "language"]);
    expect(collect(fields, { range: " v1.1.0..v1.2.0 ", language: "fr" })).toEqual({
      ok: true,
      inputs: { range: "v1.1.0..v1.2.0", language: "fr" },
    });
  });

  it("parses numbers, lists, booleans and JSON, and checks bounds", () => {
    const fields = fieldsFor({
      type: "object",
      required: ["count"],
      properties: {
        count: { type: "integer", minimum: 1 },
        labels: { type: "array", items: { type: "string" } },
        dry_run: { type: "boolean" },
        extra: { type: "object" },
      },
    });
    expect(collect(fields, { count: "3", labels: "a\n\n b \n", dry_run: true, extra: '{"k":1}' })).toEqual({
      ok: true,
      inputs: { count: 3, labels: ["a", "b"], dry_run: true, extra: { k: 1 } },
    });
    const bad = collect(fields, { count: "1.5", extra: "{" });
    expect(!bad.ok && bad.errors).toEqual({ count: "Count must be a whole number", extra: "Extra must be JSON" });
    const low = collect(fields, { count: "0" });
    expect(!low.ok && low.errors).toEqual({ count: "Count must be at least 1" });
  });

  it("counts length in characters, not UTF-16 units", () => {
    const fields = fieldsFor({ type: "object", properties: { name: { type: "string", maxLength: 2 } } });
    expect(collect(fields, { name: "🙂🙂" }).ok).toBe(true);
    expect(collect(fields, { name: "🙂🙂🙂" }).ok).toBe(false);
  });
});
