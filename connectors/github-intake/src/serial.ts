// One thing at a time: the poller, the webhook and the write-back share one
// intake, whose task snapshot a second caller could change under the first.
//
// Each turn has a deadline (week 4, T1.5). A turn whose work is still
// running when it passes (a GitHub or board call that never answers) is
// given up: its caller gets a SerialTimeout at once, and its signal aborts.
// The work runs inside that signal's turn (turn.ts), so its board and GitHub
// requests abort with it and its next checkpoint throws before it touches
// the task snapshot or the poll cursor. The next turn starts only once the
// given-up work has settled, so two turns never run at once; every request
// also has its own timeout, so a request that ignores the abort still ends.

import { inTurn } from "./turn.js";

/** How long one turn may hold the queue unless the Serial is told otherwise. */
export const TURN_TIMEOUT_MS = 60_000;

/** A turn passed its deadline; the queue moved on without it. */
export class SerialTimeout extends Error {
  constructor(readonly timeoutMs: number) {
    super(`gave up after ${timeoutMs / 1000} s; the next turn went ahead`);
    this.name = "SerialTimeout";
  }
}

export class Serial {
  private tail: Promise<unknown> = Promise.resolve();

  constructor(private readonly timeoutMs = TURN_TIMEOUT_MS) {}

  /**
   * Run `work` after everything queued before it, whether that failed or
   * not. `work` gets a signal that aborts when its turn is given up.
   */
  run<T>(work: (signal: AbortSignal) => Promise<T>): Promise<T> {
    const abort = new AbortController();
    let timer: NodeJS.Timeout | undefined;
    let giveUp: (timeout: SerialTimeout) => void = () => undefined;
    const given = new Promise<never>((_, reject) => {
      giveUp = reject;
    });
    // The clock starts when the turn does, not while it waits in the queue.
    const start = () => {
      timer = setTimeout(() => {
        const timeout = new SerialTimeout(this.timeoutMs);
        abort.abort(timeout);
        giveUp(timeout);
      }, this.timeoutMs);
      return inTurn(abort.signal, () => work(abort.signal));
    };
    const running = this.tail.then(start, start).finally(() => {
      clearTimeout(timer);
    });
    // The queue waits for the work itself, given up or not, so turns never
    // overlap; the caller waits for the work or the deadline, whichever is first.
    this.tail = running.catch(() => undefined);
    running.catch(() => undefined);
    given.catch(() => undefined);
    return Promise.race([running, given]);
  }
}
