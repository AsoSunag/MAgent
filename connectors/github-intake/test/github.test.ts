// The GitHub client's cached lookups (review on PR 25): one that fails,
// for example aborted with a given-up turn, is tried again next time
// instead of failing every later call.

import { generateKeyPairSync } from "node:crypto";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";

import { afterEach, describe, expect, it } from "vitest";

import { GitHubRepo } from "../src/github.js";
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
