// The GitHub client against a fake API. Its cached lookups (review on PR
// 25): one that fails, for example aborted with a given-up turn, is tried
// again next time instead of failing every later call. The App path (week 4
// day 3): the bot login, the API version on every request, and --check.

import { generateKeyPairSync } from "node:crypto";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";

import { afterEach, describe, expect, it } from "vitest";

import {
  GITHUB_API_VERSION,
  GitHubRepo,
  apiVersionFor,
  missingPermissions,
  versionedFetch,
} from "../src/github.js";
import { Serial, SerialTimeout } from "../src/serial.js";

const servers: { close: () => void }[] = [];
afterEach(() => {
  for (const server of servers.splice(0)) server.close();
});

/** A fake API: the first installation lookup hangs, later ones answer. */
async function fakeApi(): Promise<{ url: string; lookups: () => number }> {
  let lookups = 0;
  const server = createServer((request: IncomingMessage, response: ServerResponse) => {
    const json = (body: unknown) => {
      response.writeHead(200, { "content-type": "application/json" });
      response.end(JSON.stringify(body));
    };
    const url = request.url ?? "";
    if (url.startsWith("/repos/o/r/installation")) {
      lookups += 1;
      if (lookups === 1) return; // never answers
      json({ id: 7 });
    } else if (url.startsWith("/app/installations/7/access_tokens")) {
      json({ token: "ghs_test", expires_at: "2099-01-01T00:00:00Z" });
    } else if (url.startsWith("/repos/o/r/issues")) {
      json([]);
    } else {
      response.writeHead(404).end();
    }
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  servers.push({
    close: () => {
      server.closeAllConnections();
      server.close();
    },
  });
  const { port } = server.address() as AddressInfo;
  return { url: `http://127.0.0.1:${port}`, lookups: () => lookups };
}

describe("the installation lookup", () => {
  it("is tried again after a turn that was given up during it", async () => {
    const api = await fakeApi();
    const { privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
    const github = new GitHubRepo("o/r", {
      auth: {
        kind: "app",
        appId: "1",
        privateKey: privateKey.export({ type: "pkcs1", format: "pem" }).toString(),
      },
      baseUrl: api.url,
    });
    const list = async () => {
      const issues = [];
      for await (const issue of github.issuesSince(undefined)) issues.push(issue);
      return issues;
    };

    const serial = new Serial(100);
    await expect(serial.run(list)).rejects.toBeInstanceOf(SerialTimeout);
    await expect(serial.run(list)).resolves.toEqual([]);
    expect(api.lookups()).toBe(2);
  });
});

/**
 * A fake API for an App installed on o/r, recording each request's method,
 * path and API version header.
 */
async function recordingApi(permissions: Record<string, string>) {
  const seen: { method: string; path: string; version: string | undefined }[] = [];
  const server = createServer((request: IncomingMessage, response: ServerResponse) => {
    const version = request.headers["x-github-api-version"];
    const path = (request.url ?? "").split("?")[0] ?? "";
    seen.push({
      method: request.method ?? "",
      path,
      version: typeof version === "string" ? version : undefined,
    });
    request.resume();
    const json = (body: unknown) => {
      response.writeHead(200, { "content-type": "application/json" });
      response.end(JSON.stringify(body));
    };
    if (path === "/app") {
      json({ slug: "magent-intake" });
    } else if (path === "/repos/o/r/installation") {
      json({ id: 7, permissions, events: ["issues", "issue_comment"] });
    } else if (path === "/app/installations/7/access_tokens") {
      json({ token: "ghs_test", expires_at: "2099-01-01T00:00:00Z" });
    } else if (path === "/repos/o/r/issues") {
      json([]);
    } else if (path === "/repos/o/r/issues/3") {
      json({
        number: 3,
        title: "t",
        state: "closed",
        labels: [],
        updated_at: "2026-12-09T00:00:00Z",
        html_url: "https://github.com/o/r/issues/3",
      });
    } else {
      response.writeHead(404).end();
    }
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  servers.push({
    close: () => {
      server.closeAllConnections();
      server.close();
    },
  });
  const { port } = server.address() as AddressInfo;
  return { url: `http://127.0.0.1:${port}`, seen };
}

function appRepo(url: string, apiVersion = GITHUB_API_VERSION): GitHubRepo {
  const { privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
  return new GitHubRepo("o/r", {
    auth: {
      kind: "app",
      appId: "1",
      privateKey: privateKey.export({ type: "pkcs1", format: "pem" }).toString(),
    },
    baseUrl: url,
    apiVersion,
  });
}

describe("versionedFetch", () => {
  it("adds the version and keeps a Request's own headers", async () => {
    const seen: Headers[] = [];
    const base: typeof fetch = (_input, init) => {
      seen.push(new Headers(init?.headers));
      return Promise.resolve(new Response("{}"));
    };
    const send = versionedFetch(base, "2026-03-10");
    await send(new Request("https://api.github.com/x", { headers: { authorization: "token t" } }));
    await send("https://api.github.com/x", { headers: { accept: "application/json" } });
    expect(seen.map((h) => [h.get("authorization"), h.get("accept"), h.get("x-github-api-version")])).toEqual([
      ["token t", null, "2026-03-10"],
      [null, "application/json", "2026-03-10"],
    ]);
  });
});

describe("the App path", () => {
  it("asks github.com for the current version, and a server elsewhere only when told", () => {
    expect(apiVersionFor(undefined)).toBe(GITHUB_API_VERSION);
    expect(apiVersionFor("https://api.github.com")).toBe(GITHUB_API_VERSION);
    expect(apiVersionFor("https://api.octo.ghe.com")).toBe(GITHUB_API_VERSION);
    expect(apiVersionFor("https://ghe.example/api/v3")).toBeUndefined();
    expect(apiVersionFor("https://ghe.example/api/v3", "2022-11-28")).toBe("2022-11-28");
  });

  it("asks for the current API version on every request, the close included", async () => {
    const api = await recordingApi({ issues: "write", metadata: "read" });
    const github = appRepo(api.url);
    expect(await github.botLogin()).toBe("magent-intake[bot]");
    await github.close(3);
    const paths = api.seen.map((r) => `${r.method} ${r.path}`);
    expect(paths).toEqual([
      "GET /app",
      "GET /repos/o/r/installation",
      "POST /app/installations/7/access_tokens",
      "PATCH /repos/o/r/issues/3",
    ]);
    expect(api.seen.map((r) => r.version)).toEqual(paths.map(() => GITHUB_API_VERSION));
  });

  it("checks the sign-in and reports what the installation may do, writing nothing", async () => {
    const api = await recordingApi({ issues: "read", metadata: "read" });
    const found = await appRepo(api.url).check();
    expect(found).toEqual({
      login: "magent-intake[bot]",
      installation: {
        id: 7,
        permissions: { issues: "read", metadata: "read" },
        events: ["issues", "issue_comment"],
      },
      issuesRead: 0,
    });
    expect(missingPermissions(found.installation?.permissions ?? {})).toHaveLength(1);
    expect(api.seen.filter((r) => r.method !== "GET" && !r.path.endsWith("/access_tokens"))).toEqual(
      [],
    );
  });
});
