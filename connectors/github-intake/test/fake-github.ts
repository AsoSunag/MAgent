// A fake repository's issues, with a clock that moves forward on every
// change, so `issuesSince` behaves like GitHub's `since` (inclusive). It
// takes the write-back's comments, labels and closes too, and counts them.

import type { Issue, IssueComment, IssueSource, IssueWriter } from "../src/github.js";

export const BOT = "magent-intake[bot]";

export class FakeIssues implements IssueSource, IssueWriter {
  readonly repo = "AsoSunag/MAgent";
  /** Every write, in order, such as `comment #1` or `label #1 +magent:queued`. */
  readonly writes: string[] = [];
  private readonly notes = new Map<number, IssueComment[]>();
  private nextComment = 1;

  /** With `asToken`, the connector signs in as `gautier` and has no bot account. */
  constructor(private readonly asToken = false) {}

  /** Who the connector writes as. */
  get self(): string {
    return this.asToken ? "gautier" : BOT;
  }
  /** How many times issuesSince was called, and with what. */
  readonly calls: (string | undefined)[] = [];
  private readonly issues = new Map<number, Issue>();
  private clock = Date.parse("2026-12-10T09:00:00Z");

  botLogin(): Promise<string | null> {
    return Promise.resolve(this.asToken ? null : BOT);
  }

  issue(number: number): Promise<Issue | null> {
    const issue = this.issues.get(number);
    return Promise.resolve(issue === undefined ? null : { ...issue, labels: [...issue.labels] });
  }

  comments(number: number): Promise<IssueComment[]> {
    return Promise.resolve((this.notes.get(number) ?? []).map((c) => ({ ...c })));
  }

  createComment(number: number, body: string): Promise<void> {
    this.addComment(number, body, this.self);
    this.writes.push(`comment #${number}`);
    return Promise.resolve();
  }

  updateComment(id: number, body: string): Promise<void> {
    for (const [number, list] of this.notes) {
      const comment = list.find((c) => c.id === id);
      if (comment !== undefined) {
        comment.body = body;
        this.writes.push(`edit #${number}`);
        return Promise.resolve();
      }
    }
    throw new Error(`no comment ${id}`);
  }

  /** Issues whose label writes fail, as a locked issue or a 5xx would. */
  readonly failing = new Set<number>();

  addLabel(number: number, label: string): Promise<void> {
    if (this.failing.has(number)) return Promise.reject(new Error(`#${number} is locked`));
    const issue = this.must(number);
    if (!issue.labels.includes(label)) this.change(number, { labels: [...issue.labels, label] });
    this.writes.push(`label #${number} +${label}`);
    return Promise.resolve();
  }

  removeLabel(number: number, label: string): Promise<void> {
    const issue = this.must(number);
    this.change(number, { labels: issue.labels.filter((l) => l !== label) });
    this.writes.push(`label #${number} -${label}`);
    return Promise.resolve();
  }

  close(number: number): Promise<void> {
    this.change(number, { state: "closed" });
    this.writes.push(`close #${number}`);
    return Promise.resolve();
  }

  /** A comment by `author`, as a person or the connector would post it. */
  addComment(number: number, body: string, author: string): void {
    const list = this.notes.get(number) ?? [];
    list.push({ id: this.nextComment++, body, author });
    this.notes.set(number, list);
  }

  /** The issue as stored, for assertions. */
  get(number: number): Issue {
    return { ...this.must(number) };
  }

  private must(number: number): Issue {
    const issue = this.issues.get(number);
    if (issue === undefined) throw new Error(`no issue #${number}`);
    return issue;
  }

  async *issuesSince(since: string | undefined): AsyncIterable<Issue> {
    await Promise.resolve();
    this.calls.push(since);
    const from = since === undefined ? -Infinity : Date.parse(since);
    const list = [...this.issues.values()]
      .filter((i) => Date.parse(i.updatedAt) >= from)
      .sort((a, b) => Date.parse(a.updatedAt) - Date.parse(b.updatedAt));
    for (const issue of list) yield { ...issue, labels: [...issue.labels] };
  }

  /** Open an issue; its number. */
  open(fields: { title: string; body?: string; labels?: string[]; author?: string }): number {
    const number = this.issues.size + 1;
    this.issues.set(number, {
      number,
      title: fields.title,
      body: fields.body ?? "",
      state: "open",
      labels: fields.labels ?? [],
      author: fields.author ?? "gautier",
      updatedAt: this.tick(),
      url: `https://github.com/${this.repo}/issues/${number}`,
    });
    return number;
  }

  /** Change an issue, as an edit, a label change, a close or a reopen would. */
  change(number: number, fields: Partial<Pick<Issue, "title" | "body" | "labels" | "state">>): void {
    const issue = this.issues.get(number);
    if (issue === undefined) throw new Error(`no issue #${number}`);
    this.issues.set(number, { ...issue, ...fields, updatedAt: this.tick() });
  }

  private tick(): string {
    this.clock += 1000;
    return new Date(this.clock).toISOString();
  }
}
