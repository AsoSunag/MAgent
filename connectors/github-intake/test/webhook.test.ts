// The webhook receiver (T5.1): the signature is checked over the raw body
// before anything is parsed, a bad or missing one is refused with 401 and
// creates nothing, and a delivery id is acted on once.

import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import type { Server } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { BoardClient } from "../src/board.js";
import { Intake } from "../src/intake.js";
import { Serial } from "../src/serial.js";
import {
  DELIVERY_TTL_MS,
  FileDeliveries,
  MAX_BODY_BYTES,
  MemoryDeliveries,
  WEBHOOK_PATH,
  Webhook,
  listen,
  signatureMatches,
} from "../src/webhook.js";
import { Board } from "./board.js";
import { SECRET, headers, payload, receiver, sign } from "./deliver.js";
import { FakeIssues } from "./fake-github.js";

describe("signatureMatches", () => {
  const raw = Buffer.from('{"a":1}');

  it("accepts GitHub's sha256 HMAC of the raw body only", () => {
    expect(signatureMatches(SECRET, raw, sign(raw))).toBe(true);
    expect(signatureMatches(SECRET, raw, undefined)).toBe(false);
    expect(signatureMatches(SECRET, raw, "")).toBe(false);
    expect(signatureMatches(SECRET, raw, sign(raw, "another-secret-123"))).toBe(false);
    expect(signatureMatches(SECRET, Buffer.from('{"a": 1}'), sign(raw))).toBe(false);
    expect(signatureMatches(SECRET, raw, sign(raw).replace("sha256=", "sha1="))).toBe(false);
    expect(signatureMatches(SECRET, raw, "sha256=abc")).toBe(false);
    expect(signatureMatches(SECRET, raw, "sha256=zz")).toBe(false);
  });
});

describe("delivery ids", () => {
  it("are kept for 7 days", async () => {
    let now = 0;
    const store = new MemoryDeliveries(() => now);
    await store.add("a");
    now = DELIVERY_TTL_MS;
    expect(await store.has("a")).toBe(true);
    now = DELIVERY_TTL_MS + 1;
    expect(await store.has("a")).toBe(false);
  });

  it("survive a restart in their file", async () => {
    const dir = await mkdtemp(join(tmpdir(), "magent-deliveries-"));
    try {
      const path = join(dir, "deliveries.json");
      await new FileDeliveries(path).add("abc");
      expect(await new FileDeliveries(path).has("abc")).toBe(true);
      expect(await new FileDeliveries(path).has("def")).toBe(false);

      // A truncated file starts empty instead of failing every delivery.
      await writeFile(path, '{"abc": 17');
      const corrupt: string[] = [];
      const store = new FileDeliveries(path, Date.now, undefined, (p) => corrupt.push(p));
      expect(await store.has("abc")).toBe(false);
      expect(corrupt).toEqual([path]);
      await store.add("ghi");
      expect(await new FileDeliveries(path).has("ghi")).toBe(true);
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });
});

describe("a deliveries file that fails", () => {
  const ping = Buffer.from(JSON.stringify(payload("ping")));

  function bare(deliveries: MemoryDeliveries, lines: string[]): Webhook {
    return new Webhook({
      secret: SECRET,
      repo: "AsoSunag/MAgent",
      botLogin: null,
      deliveries,
      readIssue: () => Promise.resolve(null),
      handle: () => Promise.reject(new Error("not reached")),
      serial: new Serial(),
      log: (line) => lines.push(line),
    });
  }

  it("answers 200 when the delivery was handled but its id could not be saved", async () => {
    const dir = await mkdtemp(join(tmpdir(), "magent-deliveries-"));
    try {
      // A directory where the temp file goes: the read finds no file, the write fails.
      const path = join(dir, "deliveries.json");
      await mkdir(`${path}.tmp`);
      const lines: string[] = [];
      const reply = await bare(new FileDeliveries(path), lines).receive(
        headers("ping", ping, "d-unsaved"),
        ping,
      );
      expect(reply.status).toBe(200);
      expect(lines).toHaveLength(1);
      expect(lines[0]).toContain("delivery d-unsaved (ping) was handled, but its id was not saved");
      expect(lines[0]).toContain(`could not write ${path}`);
      expect(lines[0]).toContain("WEBHOOK_DELIVERIES");
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });

  it("answers 500 and handles nothing when the ids cannot be read", async () => {
    const dir = await mkdtemp(join(tmpdir(), "magent-deliveries-"));
    try {
      const blocker = join(dir, "blocker");
      await writeFile(blocker, "");
      const path = join(blocker, "deliveries.json");
      const lines: string[] = [];
      const reply = await bare(new FileDeliveries(path), lines).receive(
        headers("ping", ping, "d-unread"),
        ping,
      );
      expect(reply.status).toBe(500);
      expect(reply.body).toEqual({
        ok: false,
        error: "the delivery ids could not be read; redeliver to retry",
      });
      expect(lines[0]).toContain("delivery d-unread (ping) not handled");
      expect(lines[0]).toContain(`could not read ${path}`);
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });
});

describe("with a board", () => {
  let board: Board;
  let github: FakeIssues;
  let client: BoardClient;

  beforeEach(async () => {
    board = await Board.start();
    github = new FakeIssues();
    client = new BoardClient({ url: board.url, token: board.connectorToken });
  });

  afterEach(async () => {
    await board.stop();
  });

  describe("bad_signature_is_refused", () => {
    it("refuses a missing, wrong or stale signature with 401 and creates nothing", async () => {
      github.open({
        title: "Release notes for v1.3",
        body: "```yaml\nrange: v1.2..v1.3\n```",
        labels: ["task:release-notes"],
      });
      const deliveries = new MemoryDeliveries();
      const webhook = webhookFor(github, client, deliveries);
      const raw = Buffer.from(JSON.stringify(payload("issues.labeled")));
      const tampered = Buffer.from(raw.toString().replace("v1.2..v1.3", "v1.0..v1.3"));

      for (const [body, signature] of [
        [raw, null],
        [raw, "sha256="],
        [raw, sign(raw, "not-the-secret-000")],
        [tampered, sign(raw)],
        [Buffer.from("not json"), "sha256=00"],
      ] as const) {
        const reply = await webhook.receive(headers("issues", body, "d-1", signature), body);
        expect(reply.status).toBe(401);
      }
      expect(await deliveries.has("d-1")).toBe(false);
      expect((await board.tasks()).filter((t) => t.source.system === "github")).toHaveLength(0);

      // The same delivery, signed, goes through: the id was not burnt.
      const good = await webhook.receive(headers("issues", raw, "d-1"), raw);
      expect(good.status).toBe(200);
      expect((await board.tasks()).filter((t) => t.source.system === "github")).toHaveLength(1);
    });

    it("refuses a bad signature over HTTP before reading the payload", async () => {
      const webhook = webhookFor(github, client, new MemoryDeliveries());
      const server = await listen(webhook, 0, "127.0.0.1");
      try {
        const url = `http://127.0.0.1:${String((server.address() as AddressInfo).port)}${WEBHOOK_PATH}`;
        const raw = Buffer.from(JSON.stringify(payload("ping")));
        const post = (signature: string | null, path = url) =>
          fetch(path, {
            method: "POST",
            headers: Object.fromEntries(
              Object.entries(headers("ping", raw, "p-1", signature)).filter(
                (e): e is [string, string] => e[1] !== undefined,
              ),
            ),
            body: raw,
          });
        expect((await post(null)).status).toBe(401);
        expect((await post(sign(raw, "not-the-secret-000"))).status).toBe(401);
        const ok = await post(sign(raw));
        expect(ok.status).toBe(200);
        expect(await ok.json()).toEqual({ ok: true, outcome: { kind: "ignored", reason: "ping" } });
        expect((await post(sign(raw), url.replace(WEBHOOK_PATH, "/other"))).status).toBe(404);
        expect((await fetch(url)).status).toBe(405);
        const huge = Buffer.alloc(MAX_BODY_BYTES + 1, 0x20);
        const tooBig = await fetch(url, {
          method: "POST",
          headers: { "x-github-event": "ping" },
          body: huge,
        }).catch((error: unknown) => error);
        // 413, or the connection cut once the limit is passed.
        if (tooBig instanceof Response) expect(tooBig.status).toBe(413);
        else expect(tooBig).toBeInstanceOf(Error);
      } finally {
        await close(server);
      }
    });
  });

  it("asks for the delivery headers and a JSON object once signed", async () => {
    const webhook = webhookFor(github, client, new MemoryDeliveries());
    const raw = Buffer.from("[1]");
    const noId = { ...headers("issues", raw), "x-github-delivery": undefined };
    expect((await webhook.receive(noId, raw)).status).toBe(400);
    expect((await webhook.receive(headers("issues", raw), raw)).status).toBe(400);
    const text = Buffer.from("nope");
    expect((await webhook.receive(headers("issues", text), text)).status).toBe(400);
  });

  it("ignores other repositories and events, and fails a delivery the board cannot take", async () => {
    github.open({
      title: "Release notes for v1.3",
      body: "```yaml\nrange: v1.2..v1.3\n```",
      labels: ["task:release-notes"],
    });
    const { deliver, deliveries } = receiver(github, client);
    expect(
      (await deliver("issues.labeled", { repository: { full_name: "someone/else" } })).body,
    ).toMatchObject({ ok: true, outcome: { kind: "ignored", reason: "repository someone/else" } });
    expect((await deliver("ping")).body).toMatchObject({ outcome: { kind: "ignored" } });

    await board.stop();
    const failed = await deliver("issues.labeled", {}, "d-down");
    expect(failed.status).toBe(500);
    // Not recorded, so a redelivery is handled once the board is back.
    expect(await deliveries.has("d-down")).toBe(false);
    board = await Board.start();
  });
});

function webhookFor(github: FakeIssues, board: BoardClient, deliveries: MemoryDeliveries): Webhook {
  const intake = new Intake({ board, repo: github.repo, botLogin: null });
  return new Webhook({
    secret: SECRET,
    repo: github.repo,
    botLogin: null,
    deliveries,
    readIssue: (n) => github.issue(n),
    handle: async (issue) => {
      await intake.refresh();
      return intake.handle(issue);
    },
    serial: new Serial(),
  });
}

function close(server: Server): Promise<void> {
  return new Promise((done) => {
    server.close(() => {
      done();
    });
  });
}
