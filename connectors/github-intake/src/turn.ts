// The turn a piece of work runs in (week 4, T1.5). Serial runs each turn's
// work inside `inTurn`, so every board and GitHub request made during it,
// however deep in the call stack, carries the turn's abort signal without
// threading it through every function. When the turn is given up, its
// in-flight requests abort and its next checkpoint throws, so the work
// settles and the next turn starts with nothing of it still running.

import { AsyncLocalStorage } from "node:async_hooks";

/** How long one board or GitHub request may take, inside a turn or not. */
export const REQUEST_TIMEOUT_MS = 30_000;

const current = new AsyncLocalStorage<AbortSignal>();

/** Run `work` as a turn that `signal` gives up. */
export function inTurn<T>(signal: AbortSignal, work: () => Promise<T>): Promise<T> {
  return current.run(signal, work);
}

/**
 * Throw if the current turn was given up: called before anything that
 * changes shared state (the task snapshot, the poll cursor), so a turn the
 * queue moved on from changes nothing after that.
 */
export function throwIfGivenUp(): void {
  current.getStore()?.throwIfAborted();
}

/**
 * The signal for one request: its own (if any), the current turn's (if
 * any), and the request timeout, whichever fires first.
 */
export function requestSignal(own?: AbortSignal | null): AbortSignal {
  const signals = [AbortSignal.timeout(REQUEST_TIMEOUT_MS)];
  const turn = current.getStore();
  if (turn !== undefined) signals.push(turn);
  if (own !== undefined && own !== null) signals.push(own);
  return AbortSignal.any(signals);
}

/** `fetch` with `requestSignal`: what the board and GitHub clients send through. */
export function turnFetch(base: typeof fetch = globalThis.fetch): typeof fetch {
  return (input, init) => base(input, { ...init, signal: requestSignal(init?.signal) });
}
