// From an issue to the task it asks for: which type (by label), what title
// and inputs. Pure: no I/O, so the poller and the webhook share it.
//
// The issue's text is untrusted. It reaches the task in two ways only: the
// whole body as `inputs.description`, which the policy marks as untrusted
// free text, and the values of issue form fields or a fenced YAML block,
// kept only for keys the type's input_schema declares (never `description`)
// and checked by the board against that schema. The task type comes from
// the label, which only people with triage rights on the repository can
// set; a body cannot name a type, an autonomy level or any other policy key.

import { createHash } from "node:crypto";

import { parse as parseYaml } from "yaml";

import type { Issue } from "./github.js";
import type { PolicyInfo } from "./schemas.js";

/** The source system the intake writes on its tasks. */
export const SOURCE_SYSTEM = "github";

/** The input that carries the issue's body. */
export const DESCRIPTION = "description";

/** The write-back's labels start with this; no intake label may (see writeback.ts). */
export const WRITE_BACK_PREFIX = "magent:";

/**
 * Each intake label and the type it maps to, from `GET /policies`. A label
 * starting with `magent:` is left out: the write-back sets and removes
 * those, and the webhook skips their deliveries as its own.
 */
export function labelMap(policies: readonly PolicyInfo[]): Map<string, PolicyInfo> {
  const map = new Map<string, PolicyInfo>();
  for (const policy of policies) {
    const label = policy.intake.github?.label;
    if (label !== undefined && !label.startsWith(WRITE_BACK_PREFIX)) map.set(label, policy);
  }
  return map;
}

/** What an issue asks of the board right now. */
export type Wanted =
  | { kind: "task"; policy: PolicyInfo; title: string; inputs: Record<string, unknown> }
  | { kind: "none"; reason: string };

/**
 * An open issue with exactly one intake label wants a task of that type;
 * a closed one, or one with no intake label, wants none. One with two
 * intake labels wants none either, since one issue is one task.
 */
export function wanted(issue: Issue, labels: ReadonlyMap<string, PolicyInfo>): Wanted {
  const mapped = issue.labels.filter((l) => labels.has(l));
  if (issue.state === "closed") return { kind: "none", reason: "issue closed" };
  if (mapped.length === 0) return { kind: "none", reason: "intake label removed" };
  if (mapped.length > 1) {
    return { kind: "none", reason: `issue has more than one intake label (${mapped.join(", ")})` };
  }
  const policy = labels.get(mapped[0] ?? "");
  if (policy === undefined) return { kind: "none", reason: "intake label removed" };
  return { kind: "task", policy, title: issue.title, inputs: issueInputs(issue.body, policy) };
}

/**
 * The task's inputs: the form fields and YAML keys the type's input_schema
 * declares (a YAML key wins over a form field of the same name), then the
 * whole body as `description`.
 */
export function issueInputs(body: string, policy: PolicyInfo): Record<string, unknown> {
  const properties = policy.input_schema.properties ?? {};
  const declared = (key: string) => key !== DESCRIPTION && Object.hasOwn(properties, key);
  const inputs: Record<string, unknown> = {};
  for (const [key, text] of formFields(body)) {
    if (declared(key)) inputs[key] = coerce(text, properties[key]?.type);
  }
  for (const [key, value] of Object.entries(yamlBlock(body))) {
    if (declared(key)) inputs[key] = value;
  }
  if (Object.hasOwn(properties, DESCRIPTION) && body.trim() !== "") inputs[DESCRIPTION] = body;
  return inputs;
}

/**
 * An issue form's fields: GitHub renders each as `### Label`, a blank line,
 * then the answer, or `_No response_` when left empty. The label becomes a
 * key in snake case: `### Release range` is `release_range`.
 */
export function formFields(body: string): Map<string, string> {
  const fields = new Map<string, string>();
  const parts = body.replace(/\r\n/g, "\n").split(/^###[ \t]+(.+)$/m);
  // parts: [before, label, answer, label, answer, ...]
  for (let i = 1; i + 1 < parts.length; i += 2) {
    const key = snakeCase(parts[i] ?? "");
    const answer = (parts[i + 1] ?? "").trim();
    if (key === "" || answer === "" || answer === "_No response_") continue;
    if (!fields.has(key)) fields.set(key, answer);
  }
  return fields;
}

/** The first fenced ```yaml (or ```yml) block, if it is a mapping. */
export function yamlBlock(body: string): Record<string, unknown> {
  const match = /^```ya?ml[ \t]*\n([\s\S]*?)^```/m.exec(body.replace(/\r\n/g, "\n"));
  if (match?.[1] === undefined) return {};
  let value: unknown;
  try {
    // The core schema only: plain scalars, sequences and mappings.
    value = parseYaml(match[1], { schema: "core", maxAliasCount: 0 });
  } catch {
    return {};
  }
  if (value === null || typeof value !== "object" || Array.isArray(value)) return {};
  return value as Record<string, unknown>;
}

function snakeCase(label: string): string {
  return label
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "_")
    .replace(/^_+|_+$/g, "");
}

/** A form answer as the schema's type wants it; the board checks the rest. */
function coerce(text: string, type: unknown): unknown {
  switch (type) {
    case "array":
      return text.split(/[\s,]+/).filter((s) => s !== "");
    case "integer":
    case "number": {
      const n = Number(text);
      return Number.isFinite(n) ? n : text;
    }
    case "boolean":
      return text === "true" ? true : text === "false" ? false : text;
    default:
      return text;
  }
}

/** `owner/repo#12`: the task's `source.external_id`. */
export function externalId(repo: string, number: number): string {
  return `${repo}#${number}`;
}

/**
 * The create's idempotency key: `github:owner/repo#12` for the issue's first
 * task. An issue relabelled after its task was cancelled gets a new task,
 * keyed `github:owner/repo#12~2`, then `~3`, counted from the tasks the
 * issue already has, so a repeated poll still creates it once.
 */
export function idempotencyKey(repo: string, number: number, earlier: number): string {
  const key = `github:${externalId(repo, number)}`;
  return earlier === 0 ? key : `${key}~${earlier + 1}`;
}

/** JSON with sorted keys, so two inputs compare by value. */
export function stableJson(value: unknown): string {
  return JSON.stringify(value, (_key, v: unknown) =>
    v !== null && typeof v === "object" && !Array.isArray(v)
      ? Object.fromEntries(Object.entries(v).sort(([a], [b]) => a.localeCompare(b)))
      : v,
  );
}

/**
 * A short tag for a comment the intake writes, so the same change is noted
 * once however many polls see it: `[github-intake edit:3f2a...]`.
 */
export function marker(kind: string, ...parts: unknown[]): string {
  const hash = createHash("sha256").update(stableJson(parts)).digest("hex").slice(0, 12);
  return `[github-intake ${kind}:${hash}]`;
}
