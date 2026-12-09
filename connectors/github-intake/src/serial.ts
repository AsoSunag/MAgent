// One thing at a time: the poller, the webhook and the write-back share one
// intake, whose task snapshot a second caller could change under the first.
//
// Each turn has a deadline (week 4, T1.5). A turn whose work is still
// running when it passes (a GitHub or board call that never answers) is
// given up: its caller gets a SerialTimeout, its signal aborts, and the next
// turn starts, so one hung call cannot hold up the poller, the webhook and
// the write-back for good. The given-up work may still finish later,
// alongside the next turn. That is safe for the board: every update and
// cancel the intake sends names the version it read, so a late write based
// on an old read is refused with 409, and a create is keyed by the issue.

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
    const turn = () => this.turn(work);
    const next = this.tail.then(turn, turn);
    this.tail = next.catch(() => undefined);
    return next;
  }

  private turn<T>(work: (signal: AbortSignal) => Promise<T>): Promise<T> {
    const abort = new AbortController();
    let timer: NodeJS.Timeout | undefined;
    const deadline = new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        const timeout = new SerialTimeout(this.timeoutMs);
        abort.abort(timeout);
        reject(timeout);
      }, this.timeoutMs);
    });
    // A `work` that throws before its first await rejects like any other.
    const running = Promise.resolve().then(() => work(abort.signal));
    // Once given up, a late failure of the work is nobody's to handle.
    running.catch(() => undefined);
    return Promise.race([running, deadline]).finally(() => {
      clearTimeout(timer);
    });
  }
}
