// One thing at a time: the poller, the webhook and the write-back share one
// intake, whose task snapshot a second caller could change under the first.

export class Serial {
  private tail: Promise<unknown> = Promise.resolve();

  /** Run `work` after everything queued before it, whether that failed or not. */
  run<T>(work: () => Promise<T>): Promise<T> {
    const next = this.tail.then(work, work);
    this.tail = next.catch(() => undefined);
    return next;
  }
}
