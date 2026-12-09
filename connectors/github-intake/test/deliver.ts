// Recorded webhook payloads (test/payloads, in GitHub's shape, trimmed),
// signed the way GitHub signs them, and a Webhook wired to an intake.

import { createHmac, randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";

import type { BoardClient } from "../src/board.js";
import { Intake } from "../src/intake.js";
import { Serial } from "../src/serial.js";
import { MemoryDeliveries, Webhook, type Reply } from "../src/webhook.js";
import type { FakeIssues } from "./fake-github.js";

export const SECRET = "test-secret-0123456789";

/** A recorded payload, such as `issues.labeled`, with `patch` merged into it. */
export function payload(
  name: string,
  patch: Record<string, unknown> = {},
): Record<string, unknown> {
  const text = readFileSync(join(import.meta.dirname, "payloads", `${name}.json`), "utf8");
  return { ...(JSON.parse(text) as Record<string, unknown>), ...patch };
}

export function sign(raw: Buffer, secret = SECRET): string {
  return `sha256=${createHmac("sha256", secret).update(raw).digest("hex")}`;
}

/** Headers as GitHub sends them, lower case. */
export function headers(
  event: string,
  raw: Buffer,
  delivery: string = randomUUID(),
  /** null: no signature header at all. */
  signature: string | null = sign(raw),
): Record<string, string | undefined> {
  return {
    "x-github-event": event,
    "x-github-delivery": delivery,
    "x-hub-signature-256": signature ?? undefined,
    "content-type": "application/json",
  };
}

export interface Receiver {
  deliveries: MemoryDeliveries;
  /** Deliver a signed payload; the event is the name's part before the dot. */
  deliver: (name: string, patch?: Record<string, unknown>, delivery?: string) => Promise<Reply>;
}

export function receiver(github: FakeIssues, board: BoardClient, log: string[] = []): Receiver {
  const deliveries = new MemoryDeliveries();
  const serial = new Serial();
  const makeWebhook = (botLogin: string | null) => {
    const intake = new Intake({ board, repo: github.repo, botLogin, log: (l) => log.push(l) });
    return new Webhook({
      secret: SECRET,
      repo: github.repo,
      botLogin,
      deliveries,
      readIssue: (n) => github.issue(n),
      handle: async (issue) => {
        await intake.refresh();
        return intake.handle(issue);
      },
      serial,
      log: (l) => log.push(l),
    });
  };
  let webhook: Webhook | undefined;
  const get = async () => (webhook ??= makeWebhook(await github.botLogin()));
  return {
    deliveries,
    deliver: async (name, patch = {}, delivery = randomUUID()) => {
      const raw = Buffer.from(JSON.stringify(payload(name, patch)));
      const event = name.split(".")[0] ?? name;
      return (await get()).receive(headers(event, raw, delivery), raw);
    },
  };
}
