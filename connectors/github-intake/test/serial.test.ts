// The queue the poller, the webhook and the write-back share (week 4, T1.5):
// a turn that runs past its deadline is given up, its board and GitHub
// requests abort, it changes no shared state after that, and the next turn
// runs once it has settled. Turns never overlap.

import { describe, expect, it } from "vitest";

import { BoardClient } from "../src/board.js";
import { Serial, SerialTimeout } from "../src/serial.js";
import { throwIfGivenUp } from "../src/turn.js";

/** A fetch that never answers, as a hung server, but honours its signal like the real one. */
function hungFetch(seen: { aborted: unknown }): typeof fetch {
  return (_input, init) =>
    new Promise<Response>((_, reject) => {
      const signal = init?.signal;
      signal?.addEventListener(
        "abort",
        () => {
          seen.aborted = signal.reason as unknown;
          reject(signal.reason as Error);
        },
        { once: true },
      );
    });
}

describe("a_hung_call_does_not_stall_the_queue", () => {
  it("gives up a turn whose board call hangs, aborts the call, and runs the next turn", async () => {
    const serial = new Serial(50);
    const seen = { aborted: undefined as unknown };
    const board = new BoardClient({ url: "http://board.invalid", token: "t", fetch: hungFetch(seen) });
    const order: string[] = [];
    const hung = serial.run(async () => {
      order.push("hung");
      return board.tasks();
    });
    const next = serial.run(() => {
      order.push("next");
      return Promise.resolve("next done");
    });

    await expect(hung).rejects.toBeInstanceOf(SerialTimeout);
    await expect(next).resolves.toBe("next done");
    expect(order).toEqual(["hung", "next"]);
    expect(seen.aborted).toBeInstanceOf(SerialTimeout);
  });

  it("does not start the next turn until the given-up one has settled", async () => {
    const serial = new Serial(20);
    const order: string[] = [];
    let release: () => void = () => undefined;
    const slow = serial.run(async () => {
      // Work that outlives its deadline and ignores the signal for a while.
      await new Promise<void>((done) => {
        release = done;
      });
      order.push("slow settled");
    });
    const next = serial.run(() => {
      order.push("next");
      return Promise.resolve();
    });

    await expect(slow).rejects.toBeInstanceOf(SerialTimeout);
    await new Promise((done) => setTimeout(done, 30));
    expect(order).toEqual([]);
    release();
    await next;
    expect(order).toEqual(["slow settled", "next"]);
  });

  it("stops a given-up turn at its next checkpoint, before it changes shared state", async () => {
    const serial = new Serial(20);
    let cursor = "old";
    let release: () => void = () => undefined;
    const turn = serial.run(async () => {
      await new Promise<void>((done) => {
        release = done;
      });
      throwIfGivenUp();
      cursor = "written by a given-up turn";
    });
    await expect(turn).rejects.toBeInstanceOf(SerialTimeout);
    release();
    await serial.run(() => Promise.resolve());
    expect(cursor).toBe("old");
  });

  it("keeps turns in order and one at a time while none hangs", async () => {
    const serial = new Serial(1_000);
    const order: string[] = [];
    let running = 0;
    const turn = (name: string, ms: number) =>
      serial.run(async () => {
        running += 1;
        expect(running).toBe(1);
        await new Promise((done) => setTimeout(done, ms));
        order.push(name);
        running -= 1;
        return name;
      });
    const results = await Promise.all([turn("a", 20), turn("b", 1), turn("c", 5)]);
    expect(results).toEqual(["a", "b", "c"]);
    expect(order).toEqual(["a", "b", "c"]);
  });

  it("runs the next turn after one that fails, and after one that throws at once", async () => {
    const serial = new Serial(1_000);
    const failed = serial.run(() => Promise.reject(new Error("GitHub said 502")));
    const threw = serial.run((): Promise<never> => {
      throw new Error("thrown before any await");
    });
    const after = serial.run(() => Promise.resolve("after"));
    await expect(failed).rejects.toThrow("502");
    await expect(threw).rejects.toThrow("before any await");
    await expect(after).resolves.toBe("after");
  });
});
