// The drafting step sits behind this interface, so the worker loop runs the
// same with the Claude Agent SDK or with a fake in tests.

/** One merged PR's summary, from a summarise-pr dep's applied result. */
export interface PrSummary {
  pr: number;
  title?: string;
  summary: string;
}

export interface DraftRequest {
  taskId: string;
  title: string;
  /** The git range to cover, such as `v1.2..v1.3`; checked by the policy's pattern. */
  range: string;
  /** The notes' language (ISO 639-1); left out, English. */
  language?: string;
  /**
   * In a release-notes.run, the summaries of the PRs merged in the range,
   * from the draft's deps: the notes are built from them, not from git.
   */
  summaries?: PrSummary[];
  /** A reviewer's feedback on the previous draft, when the task was rejected. */
  feedback?: string;
  /** Aborted when the lease is lost or the task cancelled: stop at once. */
  signal: AbortSignal;
}

export interface Drafter {
  /** Reported to the board; a fake leaves it out and runs as the package version. */
  readonly version?: string;
  /** The release notes, as Markdown. */
  draft(request: DraftRequest): Promise<string>;
}
