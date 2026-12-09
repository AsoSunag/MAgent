// The demo run end to end with fakes (T3.4, D11): a real `board serve` with
// every policy in the repo, a run created from the CLI, the four roles each
// as its own registered worker, and a person approving and signing off. One
// run shows every rung: L4 plan and summaries, the L2 draft, the L3
// translation (the type's first result is sampled for review) and the L0
// sign-off. No model is called.

import { execFileSync } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { BoardClient } from "../src/client.js";
import type { DraftRequest, Drafter } from "../src/drafter.js";
import { drafterRole, plannerRole, type Role, summariserRole, translatorRole } from "../src/roles.js";
import type { SummaryRequest, Summariser } from "../src/summariser.js";
import type { TranslateRequest, Translator } from "../src/translator.js";
import { workOne } from "../src/worker.js";
import { Board } from "./board.js";

class FakeSummariser implements Summariser {
  readonly version = "fake-summary.1";
  summarise({ pr }: SummaryRequest): Promise<string> {
    return Promise.resolve(`PR ${pr} makes claims faster.`);
  }
}

class FakeDrafter implements Drafter {
  readonly version = "fake-draft.1";
  readonly requests: Omit<DraftRequest, "signal">[] = [];
  draft({ signal, ...request }: DraftRequest): Promise<string> {
    signal.throwIfAborted();
    this.requests.push(request);
    const lines = (request.summaries ?? []).map((s) => `- #${s.pr} ${s.summary}`);
    return Promise.resolve([`# Notes de version ${request.range}`, "", ...lines].join("\n"));
  }
}

class FakeTranslator implements Translator {
  readonly version = "fake-translate.1";
  readonly requests: Omit<TranslateRequest, "signal">[] = [];
  translate({ signal, ...request }: TranslateRequest): Promise<string> {
    signal.throwIfAborted();
    this.requests.push(request);
    return Promise.resolve(request.markdown.replace("Notes de version", "Release notes"));
  }
}

/** A throwaway repo with two GitHub-style PR merges between v0.1 and v0.2. */
function makeRepo(dir: string): void {
  const env = {
    ...process.env,
    GIT_AUTHOR_NAME: "Test",
    GIT_AUTHOR_EMAIL: "test@example.invalid",
    GIT_COMMITTER_NAME: "Test",
    GIT_COMMITTER_EMAIL: "test@example.invalid",
  };
  const git = (...args: string[]) =>
    execFileSync("git", ["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false", ...args], {
      cwd: dir,
      env,
      encoding: "utf8",
    });
  git("init", "--quiet", "--initial-branch=main");
  git("commit", "--quiet", "--allow-empty", "-m", "Start");
  git("tag", "v0.1");
  for (const [pr, branch, title] of [
    [12, "fast-claims", "Make claims faster"],
    [14, "tree", "Add board task tree"],
  ] as const) {
    git("checkout", "--quiet", "-b", branch);
    git("commit", "--quiet", "--allow-empty", "-m", title);
    git("checkout", "--quiet", "main");
    git("merge", "--quiet", "--no-ff", branch, "-m", `Merge pull request #${pr} from acme/${branch}`, "-m", title);
  }
  // A merge that is not a PR is not planned.
  git("checkout", "--quiet", "-b", "local");
  git("commit", "--quiet", "--allow-empty", "-m", "Local work");
  git("checkout", "--quiet", "main");
  git("merge", "--quiet", "--no-ff", "local", "-m", "Merge branch 'local'");
  git("tag", "v0.2");
}

interface TreeTask {
  id: string;
  task_type: string;
  state: string;
  parent: string | null;
  submission?: { worker: string; worker_version?: string };
}

let board: Board;
let repo: string;

beforeAll(async () => {
  repo = await mkdtemp(join(tmpdir(), "magent-demo-repo-"));
  makeRepo(repo);
  board = await Board.startPipeline();
});

afterAll(async () => {
  await board.stop();
  await rm(repo, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
});

/** Register a role as its own agent worker; a client with its token and version. */
async function enlist(id: string, role: Role): Promise<BoardClient> {
  const token = await board.register({ id, kind: "agent", capabilities: [role.taskType] });
  return new BoardClient({ url: board.url, token, version: role.version });
}

describe("the demo run", () => {
  it("demo_run_reaches_done_with_fakes", async () => {
    const drafter = new FakeDrafter();
    const translator = new FakeTranslator();
    const roles = {
      planner: plannerRole(repo),
      summariser: summariserRole(new FakeSummariser()),
      drafter: drafterRole(drafter),
      translator: translatorRole(translator),
    };
    const clients = {
      planner: await enlist("release-notes-planner", roles.planner),
      summariser: await enlist("pr-summariser", roles.summariser),
      drafter: await enlist("release-notes-agent", roles.drafter),
      translator: await enlist("release-notes-translator", roles.translator),
    };
    const work = (name: keyof typeof roles) =>
      workOne({ client: clients[name], role: roles[name] });

    // gautier starts the run from the CLI.
    const created = JSON.parse(
      await board.cli(board.humanToken, [
        "task", "create", "--type", "release-notes.run", "--title", "Release notes for v0.2",
        "--input", "range=v0.1..v0.2", "--input-json", 'languages=["en"]', "--json",
      ]),
    ) as { task: { id: string } };
    const runId = created.task.id;

    const tree = async (): Promise<TreeTask[]> => {
      const all = (await board.call(board.humanToken, "GET", "/tasks")) as TreeTask[];
      return all.filter((t) => t.id === runId || t.parent === runId);
    };
    const child = async (type: string): Promise<TreeTask[]> =>
      (await tree()).filter((t) => t.task_type === type);

    // L4: the plan applies on submit and the board creates the children.
    expect(await work("planner")).toMatchObject({ kind: "submitted", taskId: runId, state: "done" });
    const children = (await tree()).filter((t) => t.parent === runId);
    expect(children.map((t) => [t.task_type, t.state])).toEqual([
      ["summarise-pr", "queued"],
      ["summarise-pr", "queued"],
      ["release-notes.draft", "blocked"],
      ["translate", "blocked"],
      ["sign-off", "blocked"],
    ]);

    // L4: each summary applies on submit; the second unblocks the draft.
    expect(await work("summariser")).toMatchObject({ kind: "submitted", state: "done" });
    expect(await work("summariser")).toMatchObject({ kind: "submitted", state: "done" });
    expect(await work("summariser")).toEqual({ kind: "idle" });
    const [draft] = await child("release-notes.draft");
    expect(draft?.state).toBe("queued");

    // L2: the draft is built from every summary, in French, and waits.
    expect(await work("drafter")).toMatchObject({ kind: "submitted", state: "awaiting_approval" });
    expect(drafter.requests).toHaveLength(1);
    expect(drafter.requests[0]).toMatchObject({
      range: "v0.1..v0.2",
      language: "fr",
      summaries: [
        { pr: 12, title: "Make claims faster", summary: "PR 12 makes claims faster." },
        { pr: 14, title: "Add board task tree", summary: "PR 14 makes claims faster." },
      ],
    });
    await board.cli(board.humanToken, ["approve", draft?.id ?? ""]);

    // L3: the type's first result is sampled, so it waits for a person.
    const [translation] = await child("translate");
    expect(translation?.state).toBe("queued");
    expect(await work("translator")).toMatchObject({
      kind: "submitted",
      state: "awaiting_approval",
    });
    expect(translator.requests).toEqual([
      {
        taskId: translation?.id,
        language: "en",
        markdown: "# Notes de version v0.1..v0.2\n\n- #12 PR 12 makes claims faster.\n- #14 PR 14 makes claims faster.",
      },
    ]);
    await board.cli(board.humanToken, ["approve", translation?.id ?? ""]);

    // L0: gautier signs off as a person; the admin token approves it, since
    // nobody else may approve their own result.
    const [signOff] = await child("sign-off");
    expect(signOff?.state).toBe("queued");
    const claim = (await board.call(board.humanToken, "POST", `/tasks/${signOff?.id ?? ""}/claim`, {})) as {
      lease: { id: string };
    };
    await board.call(board.humanToken, "POST", `/leases/${claim.lease.id}/heartbeat`, {});
    await board.call(board.humanToken, "POST", `/leases/${claim.lease.id}/submit`, {
      result: { decision: "ship", note: "Looks right." },
    });
    await expect(board.cli(board.humanToken, ["approve", signOff?.id ?? ""])).rejects.toThrow(
      /policy\.self_approval/,
    );
    await board.cli(board.adminToken, ["approve", signOff?.id ?? ""]);

    // The whole tree is done, and each role's results carry its own worker and version.
    const final = await tree();
    expect(final.map((t) => t.state)).toEqual(Array<string>(final.length).fill("done"));
    const versions = new Map(
      final.map((t) => [t.task_type, [t.submission?.worker, t.submission?.worker_version]]),
    );
    expect(Object.fromEntries(versions)).toMatchObject({
      "release-notes.draft": ["release-notes-agent", "fake-draft.1"],
      translate: ["release-notes-translator", "fake-translate.1"],
      "sign-off": ["gautier", expect.anything()],
    });
    const runEvents = await board.events(runId);
    const runSubmit = runEvents.find((e) => e.kind.type === "result_submitted");
    expect(runSubmit?.kind.worker_version).toBe(roles.planner.version);
    const summaryIds = (await child("summarise-pr")).map((t) => t.id);
    for (const id of summaryIds) {
      const submitted = (await board.events(id)).find((e) => e.kind.type === "result_submitted");
      expect(submitted?.kind.worker_version).toBe("fake-summary.1");
    }
  });
});
