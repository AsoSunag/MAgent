import { readFileSync } from "node:fs";

import { describe, expect, it } from "vitest";

import { DEFAULT_MODEL, isReadOnlyGit, promptFor, readOnly } from "../src/claude-drafter.js";
import { BoardClient, BoardError } from "../src/client.js";
import { ConfigError, loadConfig } from "../src/config.js";
import { VERSION } from "../src/version.js";

describe("the read-only gate", () => {
  it.each([
    "git log --oneline v1.2..v1.3",
    "git log --format='%h %s' v1.2..v1.3",
    "git show v1.3:README.md",
    "git diff --stat v1.2 v1.3",
    "git shortlog -sn v1.2..v1.3",
    "git tag --list",
    "git tag -l v1.*",
    "  git describe --tags  ",
  ])("allows %s", (command) => {
    expect(isReadOnlyGit(command)).toBe(true);
  });

  it.each([
    "git tag v9.9",
    "git tag -d v1.2",
    "git commit -m x",
    "git push",
    "git checkout main",
    "git diff --output=notes.md v1.2 v1.3",
    "git log -p --ext-diff",
    "git log; rm -rf .",
    "git log | tee out.txt",
    "git log > out.txt",
    "git log $(whoami)",
    "git log `whoami`",
    "git log && git push",
    "cat README.md",
    "git",
    "gitk",
  ])("refuses %s", (command) => {
    expect(isReadOnlyGit(command)).toBe(false);
  });

  // Only the signal is read; the rest of what Claude Code passes is not.
  const opts = { signal: new AbortController().signal } as Parameters<typeof readOnly>[2];

  it("lets read-only git through and refuses every other tool", async () => {
    await expect(readOnly("Bash", { command: "git log" }, opts)).resolves
      .toMatchObject({ behavior: "allow" });
    await expect(readOnly("Bash", { command: "git push" }, opts)).resolves
      .toMatchObject({ behavior: "deny" });
    await expect(readOnly("Write", { file_path: "x" }, opts)).resolves
      .toMatchObject({ behavior: "deny" });
    await expect(readOnly("Read", { file_path: "/etc/passwd" }, opts))
      .resolves.toMatchObject({ behavior: "deny" });
  });
});

describe("the prompt", () => {
  it("names the range and carries a rejection's feedback", () => {
    const prompt = promptFor({
      taskId: "t",
      title: "Notes",
      range: "v1.2..v1.3",
      feedback: "Shorter, please",
    });
    expect(prompt).toContain("v1.2..v1.3");
    expect(prompt).toContain("Shorter, please");
    expect(promptFor({ taskId: "t", title: "Notes", range: "v1..v2" })).not.toContain("rejected");
  });
});

describe("the configuration", () => {
  const env = { BOARD_URL: "http://127.0.0.1:7700", BOARD_TOKEN: "mgt_x" };

  it("needs only BOARD_URL and BOARD_TOKEN", () => {
    expect(loadConfig(env, [], "/repo")).toEqual({
      boardUrl: "http://127.0.0.1:7700",
      boardToken: "mgt_x",
      model: DEFAULT_MODEL,
      repo: "/repo",
      pollMs: 5000,
      once: false,
    });
    expect(DEFAULT_MODEL).toBe("claude-opus-5-5");
  });

  it("takes the model from RELEASE_NOTES_MODEL", () => {
    const config = loadConfig({ ...env, RELEASE_NOTES_MODEL: "claude-sonnet-5-5" }, [], "/repo");
    expect(config.model).toBe("claude-sonnet-5-5");
  });

  it("reads its flags", () => {
    const config = loadConfig(env, ["--once", "--poll-ms", "250", "--repo", "/other"], "/repo");
    expect(config).toMatchObject({ once: true, pollMs: 250, repo: "/other" });
  });

  it("refuses a missing token, a bad URL or an unknown flag", () => {
    expect(() => loadConfig({ BOARD_URL: env.BOARD_URL }, [], "/")).toThrow(ConfigError);
    expect(() => loadConfig({ ...env, BOARD_URL: "nowhere" }, [], "/")).toThrow(ConfigError);
    expect(() => loadConfig(env, ["--fast"], "/")).toThrow(ConfigError);
  });
});

describe("the client", () => {
  it("turns the board's error body into a BoardError", async () => {
    const fetch = () =>
      Promise.resolve(
        new Response(
          JSON.stringify({ error: { rule: "lease_cancelled", reason: "cancelled", event: "01X" } }),
          { status: 410 },
        ),
      );
    const client = new BoardClient({ url: "http://board/", token: "t", version: "1", fetch });
    const error = await client.heartbeat("01L").catch((e: unknown) => e);
    expect(error).toBeInstanceOf(BoardError);
    expect(error).toMatchObject({ status: 410, rule: "lease_cancelled", event: "01X" });
    expect((error as BoardError).leaseGone).toBe(true);
  });

  it("tells a lost lease from a race worth retrying", () => {
    expect(new BoardError(409, "lease_expired", "").leaseGone).toBe(true);
    expect(new BoardError(403, "not_lease_holder", "").leaseGone).toBe(true);
    expect(new BoardError(409, "version_conflict", "").leaseGone).toBe(false);
    expect(new BoardError(500, "internal", "").leaseGone).toBe(false);
  });

  it("sends the worker's version with a claim", async () => {
    let sent: unknown;
    const fetch = (_url: string | URL | Request, init?: RequestInit) => {
      sent = JSON.parse(init?.body as string);
      return Promise.resolve(new Response(null, { status: 204 }));
    };
    const client = new BoardClient({ url: "http://board", token: "t", version: "0.1.0", fetch });
    expect(await client.claimNext("release-notes.draft")).toBeNull();
    expect(sent).toEqual({ task_type: "release-notes.draft", version: "0.1.0" });
  });
});

describe("the package", () => {
  it("reports the version package.json declares", () => {
    const pkg = JSON.parse(readFileSync(new URL("../package.json", import.meta.url), "utf8")) as {
      version: string;
      dependencies: Record<string, string>;
    };
    expect(VERSION).toBe(pkg.version);
    // No direct board access: the worker talks HTTP only.
    expect(Object.keys(pkg.dependencies).sort()).toEqual(["@anthropic-ai/claude-agent-sdk", "zod"]);
  });
});
