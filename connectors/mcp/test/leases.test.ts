// The lease keeper against a fake board: a second claim on the same task
// while the keeper of an earlier claim is still beating its old lease.

import { setTimeout as sleep } from "node:timers/promises";

import { describe, expect, it } from "vitest";

import { BoardError, type BoardClient } from "../src/board.js";
import { Leases } from "../src/leases.js";
import type { CommandBody } from "../src/schemas.js";

describe("Leases", () => {
  it("stops an earlier keeper on the task when it is claimed again", async () => {
    const beats: string[] = [];
    let oldLeaseUp = false;
    const board = {
      heartbeat: (lease: string): Promise<CommandBody> => {
        beats.push(lease);
        if (lease === "old" && oldLeaseUp) {
          return Promise.reject(new BoardError(410, "lease_expired", "the sweeper took it back"));
        }
        if (lease === "old" && beats.length > 1) {
          // The board cannot be reached, so the old lease runs out unrenewed.
          return Promise.reject(new BoardError(0, "unreachable", "connection refused"));
        }
        return Promise.resolve({ events: [] } as unknown as CommandBody);
      },
    } as unknown as BoardClient;
    const leases = new Leases(board);

    const expiresAt = new Date(Date.now() + 60_000).toISOString();
    expect(await leases.hold({ task: "t1", lease: "old", leaseMs: 300, expiresAt })).toBeUndefined();
    await sleep(150);
    oldLeaseUp = true;
    expect(await leases.hold({ task: "t1", lease: "new", leaseMs: 300, expiresAt })).toBeUndefined();

    const before = beats.filter((l) => l === "old").length;
    await sleep(350);
    // The old keeper no longer beats, so it cannot be told its lease is gone
    // and drop the new claim; the new keeper still holds the task.
    expect(beats.filter((l) => l === "old").length).toBe(before);
    expect(leases.list().map((h) => h.lease)).toEqual(["new"]);
    expect(await leases.end("t1", (lease) => Promise.resolve(lease))).toBe("new");
    await leases.stop();
  });
});
