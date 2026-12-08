// The drafting step sits behind this interface, so the worker loop runs the
// same with the Claude Agent SDK or with a fake in tests.

export interface DraftRequest {
  taskId: string;
  title: string;
  /** The git range to cover, such as `v1.2..v1.3`; checked by the policy's pattern. */
  range: string;
  /** A reviewer's feedback on the previous draft, when the task was rejected. */
  feedback?: string;
  /** Aborted when the lease is lost or the task cancelled: stop at once. */
  signal: AbortSignal;
}

export interface Drafter {
  /** The release notes, as Markdown. */
  draft(request: DraftRequest): Promise<string>;
}
