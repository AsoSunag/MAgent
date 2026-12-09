import { describe, expect, it } from "vitest";

import {
  ConfigError,
  DEFAULT_POLL_SECONDS,
  DEFAULT_WRITE_BACK_SECONDS,
  loadConfig,
  loadGitHubConfig,
} from "../src/config.js";
import type { Issue } from "../src/github.js";
import { missingPermissions, splitRepo } from "../src/github.js";
import {
  formFields,
  idempotencyKey,
  issueInputs,
  labelMap,
  marker,
  stableJson,
  wanted,
  yamlBlock,
} from "../src/mapping.js";
import type { PolicyInfo } from "../src/schemas.js";
import { cell, isLoopback, taskLink } from "../src/writeback.js";

const RUN: PolicyInfo = {
  task_type: "release-notes.run",
  autonomy: "L4",
  intake: { github: { label: "task:release-notes" } },
  input_schema: {
    type: "object",
    properties: {
      range: { type: "string" },
      languages: { type: "array" },
      count: { type: "integer" },
      draft: { type: "boolean" },
      description: { type: "string" },
    },
  },
};
const OTHER: PolicyInfo = { ...RUN, task_type: "other", intake: { github: { label: "task:other" } } };
const PLAIN: PolicyInfo = { ...RUN, task_type: "plain", intake: {} };

function issue(fields: Partial<Issue>): Issue {
  return {
    number: 7,
    title: "Notes",
    body: "",
    state: "open",
    labels: ["task:release-notes"],
    author: "gautier",
    updatedAt: "2026-12-10T09:00:00Z",
    url: "https://github.com/o/r/issues/7",
    ...fields,
  };
}

describe("mapping", () => {
  const labels = labelMap([RUN, OTHER, PLAIN]);

  it("maps each intake label to its type", () => {
    expect([...labels.keys()]).toEqual(["task:release-notes", "task:other"]);
    const own = { ...RUN, task_type: "own", intake: { github: { label: "magent:queued" } } };
    expect([...labelMap([own]).keys()]).toEqual([]);
  });

  it("wants a task for an open issue with one intake label, none otherwise", () => {
    expect(wanted(issue({}), labels)).toMatchObject({ kind: "task", policy: RUN, title: "Notes" });
    expect(wanted(issue({ state: "closed" }), labels)).toEqual({ kind: "none", reason: "issue closed" });
    expect(wanted(issue({ labels: ["bug"] }), labels)).toEqual({
      kind: "none",
      reason: "intake label removed",
    });
    expect(wanted(issue({ labels: ["task:release-notes", "task:other"] }), labels)).toMatchObject({
      kind: "none",
      reason: expect.stringContaining("more than one intake label") as unknown,
    });
  });

  it("reads issue form fields in snake case, skipping empty answers", () => {
    const body = "Intro\n\n### Range\n\nv1..v2\n\n### Release languages\r\n\r\nen\r\n\n### Notes\n\n_No response_\n";
    expect(Object.fromEntries(formFields(body))).toEqual({ range: "v1..v2", release_languages: "en" });
  });

  it("reads the first YAML block only when it is a mapping", () => {
    expect(yamlBlock("x\n```yaml\na: 1\nb: [x]\n```\n```yml\na: 2\n```")).toEqual({ a: 1, b: ["x"] });
    expect(yamlBlock("```yaml\n- a\n```")).toEqual({});
    expect(yamlBlock("```yaml\n: : :\n  bad\n```")).toEqual({});
    expect(yamlBlock("```yaml\na: &x 1\nb: *x\n```")).toEqual({});
    // An unknown tag is read as the plain string it tags, never run.
    expect(yamlBlock("```yaml\na: !!js/function 'x'\n```")).toEqual({ a: "x" });
    expect(yamlBlock("no block")).toEqual({});
  });

  it("keeps declared keys only, coerces form answers, and puts the body in description", () => {
    const body = [
      "### Range", "", "v1.0..v1.1", "",
      "### Languages", "", "en, de fr", "",
      "### Count", "", "3", "",
      "### Draft", "", "true", "",
      "### Autonomy", "", "L4", "",
      "```yaml", "range: v1.0..v1.2", "type: sign-off", "description: mine", "```",
    ].join("\n");
    expect(issueInputs(body, RUN)).toEqual({
      range: "v1.0..v1.2",
      languages: ["en", "de", "fr"],
      count: 3,
      draft: true,
      description: body,
    });
    expect(issueInputs("  ", RUN)).toEqual({});
    const noDescription = { ...RUN, input_schema: { properties: { range: { type: "string" } } } };
    expect(issueInputs("```yaml\nrange: a\n```", noDescription)).toEqual({ range: "a" });
  });

  it("keys a re-created task by how many the issue already has", () => {
    expect(idempotencyKey("o/r", 12, 0)).toBe("github:o/r#12");
    expect(idempotencyKey("o/r", 12, 1)).toBe("github:o/r#12~2");
    expect(idempotencyKey("o/r", 12, 2)).toBe("github:o/r#12~3");
  });

  it("compares inputs by value and tags comments by content", () => {
    expect(stableJson({ b: 1, a: { d: 2, c: [1] } })).toBe(stableJson({ a: { c: [1], d: 2 }, b: 1 }));
    expect(marker("edit", "t", { a: 1 })).toMatch(/^\[github-intake edit:[0-9a-f]{12}\]$/);
    expect(marker("edit", "t", { a: 1 })).toBe(marker("edit", "t", { a: 1 }));
    expect(marker("edit", "t", { a: 1 })).not.toBe(marker("edit", "t", { a: 2 }));
  });
});

describe("config", () => {
  const env = {
    BOARD_URL: "http://127.0.0.1:7700",
    BOARD_TOKEN: "mgt_x",
    GITHUB_REPO: "AsoSunag/MAgent",
    GITHUB_APP_ID: "123",
    GITHUB_APP_PRIVATE_KEY: "-----BEGIN KEY-----\\nabc\\n-----END KEY-----",
  };

  it("loads with defaults and turns escaped newlines in the key into real ones", () => {
    const config = loadConfig(env, [], "/work");
    expect(config).toMatchObject({
      repo: "AsoSunag/MAgent",
      auth: { kind: "app", appId: "123", privateKey: "-----BEGIN KEY-----\nabc\n-----END KEY-----" },
      statePath: "/work/.github-intake-state.json",
      pollSeconds: DEFAULT_POLL_SECONDS,
      once: false,
      writeBackSeconds: DEFAULT_WRITE_BACK_SECONDS,
    });
    // No BOARD_PUBLIC_URL: status comments carry no link, not BOARD_URL's.
    expect(config).not.toHaveProperty("boardPublicUrl");
    expect(config.auth).not.toHaveProperty("installationId");
    expect(config.webhook).toBeUndefined();
  });

  it("signs in with a token instead of an App", () => {
    const token = {
      ...env,
      GITHUB_APP_ID: undefined,
      GITHUB_APP_PRIVATE_KEY: undefined,
      GITHUB_TOKEN: "github_pat_x",
    };
    expect(loadConfig(token, [], "/work").auth).toEqual({ kind: "token", token: "github_pat_x" });
    expect(() => loadConfig({ ...env, GITHUB_TOKEN: "t" }, [], "/work")).toThrow("not both");
    expect(() => loadConfig({ ...token, GITHUB_BOT_LOGIN: "me" }, [], "/work")).toThrow(
      "GITHUB_BOT_LOGIN",
    );
  });

  it("turns the webhook on with a port and a secret", () => {
    const secret = "0123456789abcdef";
    const config = loadConfig(
      { ...env, WEBHOOK_SECRET: secret, BOARD_PUBLIC_URL: "https://board.example" },
      ["--webhook-port", "8787", "--write-back-seconds", "0"],
      "/work",
    );
    expect(config).toMatchObject({
      webhook: {
        port: 8787,
        host: "127.0.0.1",
        secret,
        deliveriesPath: "/work/.github-intake-deliveries.json",
      },
      writeBackSeconds: 0,
      boardPublicUrl: "https://board.example",
    });
    const port = { ...env, WEBHOOK_PORT: "8787" };
    expect(() => loadConfig(port, [], "/work")).toThrow("WEBHOOK_SECRET");
    expect(() => loadConfig({ ...port, WEBHOOK_SECRET: "short" }, [], "/work")).toThrow("at least 16");
    expect(() => loadConfig({ ...env, WEBHOOK_PORT: "http" }, [], "/work")).toThrow("port number");
  });

  it("takes options and optional settings", () => {
    const config = loadConfig(
      { ...env, GITHUB_INSTALLATION_ID: "42", GITHUB_BOT_LOGIN: "x[bot]", INTAKE_STATE: "s.json" },
      ["--once", "--poll-seconds", "60"],
      "/work",
    );
    expect(config).toMatchObject({
      auth: { installationId: 42 },
      botLogin: "x[bot]",
      statePath: "/work/s.json",
      once: true,
      pollSeconds: 60,
    });
  });

  it("refuses missing or malformed settings", () => {
    for (const [patch, argv, message] of [
      [{ BOARD_TOKEN: "" }, [], "BOARD_TOKEN is not set"],
      [{ BOARD_URL: "nope" }, [], "BOARD_URL is not a URL"],
      [{ GITHUB_REPO: "just-a-name" }, [], "owner/repo"],
      [{ GITHUB_APP_PRIVATE_KEY: undefined }, [], "GITHUB_APP_PRIVATE_KEY"],
      [{ GITHUB_INSTALLATION_ID: "x" }, [], "GITHUB_INSTALLATION_ID"],
      [{}, ["--poll-seconds", "1"], "--poll-seconds"],
      [{}, ["--webhook"], "unknown argument"],
      [{}, ["--write-back-seconds", "2"], "--write-back-seconds"],
      [{ GITHUB_APP_ID: undefined }, [], "GITHUB_TOKEN or GITHUB_APP_ID"],
      [{ BOARD_PUBLIC_URL: "board.example" }, [], "BOARD_PUBLIC_URL is not a URL"],
      [{ BOARD_PUBLIC_URL: "ftp://board.example" }, [], "http or https"],
      [{ BOARD_PUBLIC_URL: "https://me:pw@board.example" }, [], "user name or password"],
      [{ BOARD_PUBLIC_URL: "https://board.example/?x" }, [], "query or a fragment"],
      [{ BOARD_PUBLIC_URL: "https://board.example/#top" }, [], "query or a fragment"],
      [{ GITHUB_API_VERSION: "latest" }, [], "GITHUB_API_VERSION must be a date"],
    ] as const) {
      expect(() => loadConfig({ ...env, ...patch }, argv, "/work")).toThrow(ConfigError);
      expect(() => loadConfig({ ...env, ...patch }, argv, "/work")).toThrow(message);
    }
  });

  it("reads the GitHub settings alone for --check, with no board", () => {
    const app = { GITHUB_REPO: "AsoSunag/MAgent", GITHUB_APP_ID: "123", GITHUB_APP_PRIVATE_KEY: "k" };
    expect(loadGitHubConfig(app, "/work")).toEqual({
      repo: "AsoSunag/MAgent",
      auth: { kind: "app", appId: "123", privateKey: "k" },
    });
    const file = { ...app, GITHUB_APP_PRIVATE_KEY: undefined, GITHUB_APP_PRIVATE_KEY_FILE: "k.pem" };
    expect(() => loadGitHubConfig(file, "/nonexistent")).toThrow(
      "cannot read GITHUB_APP_PRIVATE_KEY_FILE",
    );
    expect(() => loadGitHubConfig({ ...app, GITHUB_REPO: undefined }, "/work")).toThrow(
      "GITHUB_REPO is not set",
    );
  });

  it("splits owner/repo", () => {
    expect(splitRepo("AsoSunag/MAgent")).toEqual(["AsoSunag", "MAgent"]);
    expect(() => splitRepo("a/b/c")).toThrow();
  });
});

describe("write-back", () => {
  it("escapes child titles for a table cell", () => {
    expect(cell("Fix | table\nbreak")).toBe("Fix \\| table break");
    expect(cell("Thanks @someone for #12")).toBe("Thanks @\u200bsomeone for #\u200b12");
    expect(cell("<b>*x*</b>")).toBe("\\<b\\>\\*x\\*\\</b\\>");
    expect(cell("a".repeat(120))).toHaveLength(100);
    expect(cell("&#64;user")).toBe("&amp;#\u200b64;user");
  });

  it("links a task only under a URL others can open", () => {
    expect(taskLink(undefined, "01J")).toBeUndefined();
    for (const base of [
      "http://127.0.0.1:7700",
      "http://127.1.2.3",
      "http://localhost:7700/",
      "http://localhost.:7700",
      "http://board.localhost",
      "http://[::1]:7700",
      "http://0.0.0.0:7700",
      "http://[::ffff:127.0.0.1]:7700",
      "http://[::ffff:127.1.2.3]",
      "http://[::ffff:0.0.0.0]",
    ]) {
      expect(isLoopback(base), base).toBe(true);
      expect(taskLink(base, "01J"), base).toBeUndefined();
    }
    expect(isLoopback("https://127.0.0.1.example.com")).toBe(false);
    expect(isLoopback("http://[::ffff:10.0.0.1]")).toBe(false);
    // Not a valid address: the URL parser refuses it, so no link is made from it either way.
    expect(isLoopback("http://127.999.0.1")).toBe(false);
    expect(taskLink("https://board.example/magent/", "01J")).toBe(
      "https://board.example/magent/tasks/01J",
    );
  });
});

describe("the App's permissions", () => {
  it("needs Issues read and write, and Metadata", () => {
    expect(missingPermissions({ issues: "write", metadata: "read" })).toEqual([]);
    expect(missingPermissions({ issues: "read", metadata: "read" })).toEqual([
      "Issues: read and write (the installation has read)",
    ]);
    expect(missingPermissions({})).toEqual([
      "Issues: read and write (the installation has none)",
      "Metadata: read-only",
    ]);
  });
});
