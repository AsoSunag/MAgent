// The claims this server holds, and the heartbeats that keep them (design
// decision 12, point 3). A claim starts a heartbeat in the server process,
// every third of the lease, until Claude submits or releases the task, the
// board takes the lease back, or the process exits. The timers are unref'd,
// so they never keep the process alive: a crashed or closed session lets the
// lease expire, and the board's sweeper puts the task back.

import { BoardError, type BoardClient } from "./board.js";
import type { CommandBody } from "./schemas.js";

/** Never heartbeat more often than this, whatever the lease. */
export const MIN_HEARTBEAT_MS = 100;

/** One claim this server holds. */
export interface Held {
  task: string;
  lease: string;
  /** The lease's length as the board granted it. */
  leaseMs: number;
  expiresAt: string;
  /** The claim's `traceparent`, when the board traces: the parent of this claim's tool spans. */
  traceparent?: string;
}

/** The lease length the board granted, by its clock: the claim event to the expiry. */
export function leaseMsOf(body: CommandBody): number {
  if (body.lease === undefined) return 0;
  const claimed = body.events.find((e) => e.kind.type === "task_claimed");
  const from = claimed?.at === undefined ? Date.now() : Date.parse(claimed.at);
  return Math.max(0, Date.parse(body.lease.expires_at) - from);
}

class Keeper {
  readonly held: Held;
  private timer: NodeJS.Timeout | undefined;
  private inFlight: Promise<void> = Promise.resolve();
  private paused = false;
  private readonly every: number;
  /** Why the board took the lease back, once it has. */
  lost: string | undefined;

  constructor(
    private readonly board: BoardClient,
    held: Held,
    private readonly onLost: (keeper: Keeper) => void,
    private readonly log: (line: string) => void,
  ) {
    this.held = held;
    this.every = Math.max(MIN_HEARTBEAT_MS, Math.floor(held.leaseMs / 3));
  }

  async beat(): Promise<void> {
    try {
      const body = await this.board.heartbeat(this.held.lease);
      if (body.lease !== undefined) this.held.expiresAt = body.lease.expires_at;
    } catch (error) {
      if (error instanceof BoardError && error.leaseGone) {
        this.lose(`${error.status} ${error.rule}: ${error.reason}`);
      } else {
        // A network error or a 5xx: the lease has two more beats of time left.
        this.log(`heartbeat for ${this.held.task} failed, will retry: ${String(error)}`);
      }
    }
  }

  start(): void {
    this.paused = false;
    this.schedule();
  }

  /** Stop beating and wait for a beat in flight, so nothing races a submit or a release. */
  async pause(): Promise<void> {
    this.paused = true;
    clearTimeout(this.timer);
    await this.inFlight;
  }

  private schedule(): void {
    if (this.paused || this.lost !== undefined) return;
    this.timer = setTimeout(() => {
      this.inFlight = this.beat().then(() => {
        this.schedule();
      });
    }, this.every);
    this.timer.unref();
  }

  private lose(reason: string): void {
    if (this.lost !== undefined) return;
    this.lost = reason;
    this.paused = true;
    clearTimeout(this.timer);
    this.log(`lost the claim on ${this.held.task}: ${reason}`);
    this.onLost(this);
  }
}

/** The claim on a task this server does not hold. */
export class NotHeld extends Error {
  override readonly name = "NotHeld";
}

/**
 * Every claim this server holds, by task id. Claims the board took back are
 * kept as lost until Claude next asks about the task, so it learns why.
 */
export class Leases {
  private readonly keepers = new Map<string, Keeper>();
  private readonly lostClaims = new Map<string, string>();

  constructor(
    private readonly board: BoardClient,
    private readonly log: (line: string) => void = () => undefined,
  ) {}

  /**
   * Hold a claim: the first heartbeat starts the task, then beat until done.
   * Why the board took it back at once, if it did.
   */
  async hold(held: Held): Promise<string | undefined> {
    // A keeper left over from an earlier claim on the task, whose lease the
    // sweeper took back while its heartbeats failed: stop it before it beats
    // the old lease and is told that lease is gone.
    const old = this.keepers.get(held.task);
    if (old !== undefined) {
      this.keepers.delete(held.task);
      await old.pause();
    }
    this.lostClaims.delete(held.task);
    const keeper = new Keeper(
      this.board,
      held,
      (k) => {
        // Only the current keeper speaks for the task.
        if (this.keepers.get(k.held.task) !== k) return;
        this.keepers.delete(k.held.task);
        this.lostClaims.set(k.held.task, k.lost ?? "lost");
      },
      this.log,
    );
    this.keepers.set(held.task, keeper);
    await keeper.beat();
    keeper.start();
    return keeper.lost;
  }

  /** The claim's `traceparent` on `task`, if this server holds one and the board traces. */
  traceOf(task: string): string | undefined {
    return this.keepers.get(task)?.held.traceparent;
  }

  /** The lease this server holds on `task`, if it holds one. */
  leaseOf(task: string): string | undefined {
    return this.keepers.get(task)?.held.lease;
  }

  /** The claims held now. */
  list(): Held[] {
    return [...this.keepers.values()].map((k) => ({ ...k.held }));
  }

  /**
   * Run `action`, a submit or a release, on the lease of `task` with its
   * heartbeat paused. When it succeeds, or the board says the lease is gone,
   * the claim is dropped. Any other failure, such as a result the type's
   * schema refuses, keeps the claim and its heartbeat, so Claude can try again.
   */
  async end<T>(task: string, action: (lease: string) => Promise<T>): Promise<T> {
    const keeper = this.keepers.get(task);
    if (keeper === undefined) {
      const lost = this.lostClaims.get(task);
      throw new NotHeld(
        lost === undefined
          ? `This session holds no claim on task ${task}. Claim it first with claim_task. ` +
              "A claim made in an earlier session ends when its lease expires."
          : `The board took back this session's claim on task ${task} (${lost}), so nothing was sent. ` +
              "Check the task with get_task before claiming it again.",
      );
    }
    await keeper.pause();
    if (keeper.lost !== undefined) return this.end(task, action);
    try {
      const value = await action(keeper.held.lease);
      this.keepers.delete(task);
      return value;
    } catch (error) {
      if (error instanceof BoardError && error.leaseGone) {
        this.keepers.delete(task);
        this.lostClaims.set(task, `${error.status} ${error.rule}`);
      } else {
        keeper.start();
      }
      throw error;
    }
  }

  /**
   * Stop every heartbeat and drop the claims, recording why, for a session
   * idle past its cap: the leases expire on the board, its sweeper puts the
   * tasks back, and a later submit or release says why nothing was sent.
   * Returns how many claims were let go.
   */
  async letGo(reason: string): Promise<number> {
    const keepers = [...this.keepers.values()];
    await Promise.all(keepers.map((k) => k.pause()));
    for (const keeper of keepers) {
      if (this.keepers.get(keeper.held.task) !== keeper) continue;
      this.keepers.delete(keeper.held.task);
      this.lostClaims.set(keeper.held.task, reason);
    }
    return keepers.length;
  }

  /** Stop every heartbeat, for a closed connection. The leases expire on the board. */
  async stop(): Promise<void> {
    await Promise.all([...this.keepers.values()].map((k) => k.pause()));
    this.keepers.clear();
  }
}
