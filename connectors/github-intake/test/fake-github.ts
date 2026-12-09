// A fake repository's issues, with a clock that moves forward on every
// change, so `issuesSince` behaves like GitHub's `since` (inclusive).

import type { Issue, IssueSource } from "../src/github.js";

export const BOT = "magent-intake[bot]";

export class FakeIssues implements IssueSource {
  readonly repo = "AsoSunag/MAgent";
  /** How many times issuesSince was called, and with what. */
  readonly calls: (string | undefined)[] = [];
  private readonly issues = new Map<number, Issue>();
  private clock = Date.parse("2026-12-10T09:00:00Z");

  botLogin(): Promise<string> {
    return Promise.resolve(BOT);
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
