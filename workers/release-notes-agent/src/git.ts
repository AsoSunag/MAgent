// What the planner and the summariser read from git: the pull requests
// merged in a range, and the facts of one of them. Every call runs git
// directly (no shell) with fixed arguments, and only commands that read.

import { execFile } from "node:child_process";
import { promisify } from "node:util";

const run = promisify(execFile);

/** A git range the policies accept, such as `v1.2..v1.3`. */
const RANGE = /^v[0-9.]+\.\.v[0-9.]+$/;

/** A pull request merged into the range, as its merge commit tells it. */
export interface MergedPr {
  number: number;
  /** The PR's title: the merge commit's body, first line. */
  title: string;
  /** The merge commit. */
  commit: string;
}

/** What a summary is written from. */
export interface PrFacts {
  number: number;
  title: string;
  /** The merge commit's full message. */
  message: string;
  /** Subjects of the PR's own commits, oldest first. */
  commits: string[];
  /** `git diff --stat` of the PR against the branch it was merged into. */
  diffstat: string;
}

/** GitHub's merge commit subject: `Merge pull request #17 from owner/branch`. */
const MERGE_SUBJECT = /^Merge pull request #([0-9]+) from \S+/;

async function git(repo: string, args: string[], signal?: AbortSignal): Promise<string> {
  const { stdout } = await run("git", args, {
    cwd: repo,
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
    ...(signal === undefined ? {} : { signal }),
  });
  return stdout;
}

function checkRange(range: string): void {
  if (!RANGE.test(range)) throw new Error(`not a release range: ${range}`);
}

/**
 * The pull requests merged in `range`, oldest first, from GitHub's merge
 * commits on the first-parent line. A merge commit that names no PR is left
 * out; a PR merged twice counts once, at its first merge.
 */
export async function mergedPrs(
  repo: string,
  range: string,
  signal?: AbortSignal,
): Promise<MergedPr[]> {
  checkRange(range);
  const out = await git(
    repo,
    ["log", "--merges", "--first-parent", "--reverse", "--format=%H%x1f%s%x1f%b%x1e", range],
    signal,
  );
  const prs: MergedPr[] = [];
  const seen = new Set<number>();
  for (const record of out.split("\x1e")) {
    const [commit, subject, body] = record.trim().split("\x1f");
    if (commit === undefined || subject === undefined) continue;
    const match = MERGE_SUBJECT.exec(subject);
    if (match?.[1] === undefined) continue;
    const number = Number(match[1]);
    if (seen.has(number)) continue;
    seen.add(number);
    const title = (body ?? "").trim().split("\n")[0]?.trim() || subject;
    prs.push({ number, title, commit });
  }
  return prs;
}

/** The facts of one PR merged in `range`; an error if it was not merged there. */
export async function prFacts(
  repo: string,
  range: string,
  pr: number,
  signal?: AbortSignal,
): Promise<PrFacts> {
  const merged = (await mergedPrs(repo, range, signal)).find((p) => p.number === pr);
  if (merged === undefined) throw new Error(`PR #${pr} was not merged in ${range}`);
  const { commit } = merged;
  const [message, commits, diffstat] = await Promise.all([
    git(repo, ["log", "-1", "--format=%B", commit], signal),
    git(repo, ["log", "--reverse", "--format=%s", `${commit}^1..${commit}^2`], signal),
    git(repo, ["diff", "--stat", `${commit}^1`, commit], signal),
  ]);
  return {
    number: pr,
    title: merged.title,
    message: message.trim(),
    commits: commits.split("\n").map((s) => s.trim()).filter((s) => s !== ""),
    diffstat: diffstat.trimEnd(),
  };
}
