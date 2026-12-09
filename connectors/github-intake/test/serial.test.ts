// The queue the poller, the webhook and the write-back share (week 4, T1.5):
// a turn that never ends is given up at its deadline, so the next one runs.

import { describe, expect, it } from "vitest";

import { Serial, SerialTimeout } from "../src/serial.js";

const never = () => new Promise<never>(() => undefined);

describe("a_hung_call_does_not_stall_the_queue", () => {
  it("gives up a turn at its deadline and runs the next", async () => {
    const serial = new Serial(50);
    const order: string[] = [];
    let aborted: unknown;
    const hung = serial.run((signal) => {
      order.push("hung");
      signal.addEventListener(
        "abort",
        () => {
          aborted = signal.reason as unknown;
        },
        { once: true },
      );
      return never();
    });
    const next = serial.run(() => {
      order.push("next");
      return Promise.resolve("next done");
    });

    await expect(hung).rejects.toBeInstanceOf(SerialTimeout);
    await expect(next).resolves.toBe("next done");
    expect(order).toEqual(["hung", "next"]);
    expect(aborted).toBeInstanceOf(SerialTimeout);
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
