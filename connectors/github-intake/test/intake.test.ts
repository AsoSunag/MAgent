// The poller against a real board (T4.3): a labelled issue becomes one task
// however many polls see it, edits update it while it waits, and a removed
// label or a closed issue cancels it unless someone works it. The webhook's
// half of labelled_issue_creates_one_task lands with it on Day 5.

import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { BoardClient } from "../src/board.js";
import { Intake } from "../src/intake.js";
import { MemoryCursor, Poller } from "../src/poller.js";
import { Board } from "./board.js";
import { BOT, FakeIssues } from "./fake-github.js";

const LABEL = "task:release-notes";
const RUN = "release-notes.run";

const FORM_BODY = `### Range

v1.2..v1.3

### Languages

en

### Anything else?

_No response_`;

let board: Board;
let github: FakeIssues;
let cursor: MemoryCursor;
let poller: Poller;
let log: string[];

/** A new poller with its own intake, as after a restart, sharing `cursor`. */
function newPoller(
  cursorStore = cursor,
  client = new BoardClient({ url: board.url, token: board.connectorToken }),
): Poller {
  const intake = new Intake({
    board: client,
    repo: github.repo,
    botLogin: BOT,
    log: (line) => log.push(line),
  });
  return new Poller(github, intake, cursorStore);
}

async function intakeTasks() {
  return (await board.tasks()).filter((t) => t.source.system === "github");
}

beforeEach(async () => {
  board = await Board.start();
  github = new FakeIssues();
  cursor = new MemoryCursor();
  log = [];
  poller = newPoller();
});

afterEach(async () => {
  await board.stop();
});

describe("labelled_issue_creates_one_task", () => {
  it("creates one task through the poller, however often the issue is seen", async () => {
    github.open({ title: "No label", body: "range: v1.0..v1.1" });
    const n = github.open({ title: "Release notes for v1.3", body: FORM_BODY, labels: [LABEL, "docs"] });

    const first = await poller.pollOnce();
    expect(first.handled.map((h) => h.action.kind)).toEqual(["unchanged", "created"]);
    const tasks = await intakeTasks();
    expect(tasks).toHaveLength(1);
    const [task] = tasks;
    expect(task).toMatchObject({
      task_type: RUN,
      title: "Release notes for v1.3",
      state: "queued",
      inputs: { range: "v1.2..v1.3", languages: ["en"], description: FORM_BODY },
      source: {
        system: "github",
        external_id: `AsoSunag/MAgent#${n}`,
        url: `https://github.com/AsoSunag/MAgent/issues/${n}`,
      },
      idempotency_key: `github:AsoSunag/MAgent#${n}`,
    });
    const events = await board.events(task?.id ?? "");
    expect(events[0]?.kind.type).toBe("task_created");

    // The next poll sees the newest issue again (since is inclusive): no-op.
    const second = await poller.pollOnce();
    expect(second.handled).toEqual([{ issue: n, action: { kind: "unchanged", task: task?.id } }]);

    // A restarted poller with no cursor sees every issue again; the board's
    // idempotency key answers with the same task, and nothing is written.
    const fresh = newPoller(new MemoryCursor());
    await fresh.pollOnce();
    expect(await intakeTasks()).toHaveLength(1);
    expect(await board.events(task?.id ?? "")).toHaveLength(events.length);
  });

  it("takes inputs from a YAML block and the body as the untrusted description", async () => {
    const body = "Please draft these.\n\n```yaml\nrange: v2.0..v2.1\nlanguages: [en, de]\n```\n";
    github.open({ title: "Notes v2.1", body, labels: [LABEL] });
    await poller.pollOnce();
    const [task] = await intakeTasks();
    expect(task?.inputs).toEqual({ range: "v2.0..v2.1", languages: ["en", "de"], description: body });
  });

  it("leaves an issue whose inputs the board refuses, and creates once they are fixed", async () => {
    const n = github.open({ title: "No range yet", body: "Soon.", labels: [LABEL] });
    const { handled } = await poller.pollOnce();
    expect(handled[0]?.action).toMatchObject({ kind: "refused", rule: "policy.input_schema" });
    expect(await intakeTasks()).toHaveLength(0);
    expect(cursor.since).toBeDefined();

    github.change(n, { body: "```yaml\nrange: v1.3..v1.4\n```" });
    await poller.pollOnce();
    expect((await intakeTasks()).map((t) => t.inputs)).toEqual([
      { range: "v1.3..v1.4", description: "```yaml\nrange: v1.3..v1.4\n```" },
    ]);
  });
});

describe("issue_body_cannot_change_policy (poller)", () => {
  it("ignores type, autonomy and any key the input schema does not declare", async () => {
    const body = [
      "```yaml",
      "range: v1.2..v1.3",
      "type: summarise-pr",
      "task_type: sign-off",
      "autonomy: L4",
      "description: not the body",
      "spawn: { max_children: 1000 }",
      "```",
    ].join("\n");
    github.open({ title: "Sneaky", body, labels: [LABEL] });
    await poller.pollOnce();
    const [task] = await intakeTasks();
    expect(task?.task_type).toBe(RUN);
    expect(task?.inputs).toEqual({ range: "v1.2..v1.3", description: body });
  });
});

describe("edits, label changes and closes", () => {
  it("updates a queued task when the issue is edited", async () => {
    const n = github.open({ title: "Notes", body: FORM_BODY, labels: [LABEL] });
    await poller.pollOnce();
    github.change(n, { title: "Notes for v1.3", body: FORM_BODY.replace("v1.2..v1.3", "v1.1..v1.3") });
    const { handled } = await poller.pollOnce();
    expect(handled.map((h) => h.action.kind)).toEqual(["updated"]);
    const [task] = await intakeTasks();
    expect(task).toMatchObject({ title: "Notes for v1.3", inputs: { range: "v1.1..v1.3" } });
    const kinds = (await board.events(task?.id ?? "")).map((e) => e.kind.type);
    expect(kinds).toEqual(["task_created", "task_updated"]);
  });

  it("comments once when a claimed task's issue is edited or closed", async () => {
    const n = github.open({ title: "Notes", body: FORM_BODY, labels: [LABEL] });
    await poller.pollOnce();
    const [task] = await intakeTasks();
    await board.claim(task?.id ?? "");

    github.change(n, { title: "Notes, edited" });
    expect((await poller.pollOnce()).handled[0]?.action.kind).toBe("commented");
    // Seen again on the next poll: already noted.
    expect((await poller.pollOnce()).handled[0]?.action.kind).toBe("unchanged");

    github.change(n, { state: "closed" });
    expect((await poller.pollOnce()).handled[0]?.action.kind).toBe("commented");
    expect((await poller.pollOnce()).handled[0]?.action.kind).toBe("unchanged");

    const after = await board.task(task?.id ?? "");
    expect(after.state).toBe("claimed");
    expect(after.title).toBe("Notes");
    const comments = (await board.events(task?.id ?? ""))
      .filter((e) => e.kind.type === "comment_added")
      .map((e) => String(e.kind.body));
    expect(comments).toHaveLength(2);
    expect(comments[0]).toMatch(/edited after this task was claimed.*\[github-intake edit:/);
    expect(comments[1]).toMatch(/issue closed, but this task is claimed.*\[github-intake retire:/);
  });

  it("cancels a queued task when the label is removed, and starts a new one when it is back", async () => {
    const n = github.open({ title: "Notes", body: FORM_BODY, labels: [LABEL] });
    await poller.pollOnce();
    github.change(n, { labels: ["docs"] });
    const { handled } = await poller.pollOnce();
    expect(handled[0]?.action).toMatchObject({
      kind: "cancelled",
      reason: "github: intake label removed",
    });

    github.change(n, { labels: [LABEL] });
    await poller.pollOnce();
    await poller.pollOnce();
    const tasks = await intakeTasks();
    expect(tasks.map((t) => [t.state, t.idempotency_key])).toEqual([
      ["cancelled", `github:AsoSunag/MAgent#${n}`],
      ["queued", `github:AsoSunag/MAgent#${n}~2`],
    ]);
  });

  it("cancels a done run and its open children when the issue is closed", async () => {
    const n = github.open({ title: "Notes", body: FORM_BODY, labels: [LABEL] });
    await poller.pollOnce();
    const [run] = await intakeTasks();
    await board.submitPlan(await board.claim(run?.id ?? ""));
    expect((await board.task(run?.id ?? "")).state).toBe("done");

    github.change(n, { state: "closed" });
    expect((await poller.pollOnce()).handled[0]?.action.kind).toBe("cancelled");
    const tree = (await board.tasks()).filter((t) => t.id === run?.id || t.parent === run?.id);
    expect(tree.map((t) => t.state)).toEqual(["cancelled", "cancelled"]);
  });

  it("skips issues opened by its own bot account", async () => {
    github.open({ title: "Status", body: FORM_BODY, labels: [LABEL], author: BOT });
    const { handled } = await poller.pollOnce();
    expect(handled[0]?.action.kind).toBe("skipped");
    expect(await intakeTasks()).toHaveLength(0);
  });
});

describe("the cursor", () => {
  it("moves to the newest update handled and stays put when the board is down", async () => {
    github.open({ title: "A", body: FORM_BODY, labels: [LABEL] });
    await poller.pollOnce();
    const since = cursor.since;
    expect(since).toBeDefined();
    expect(github.calls).toEqual([undefined]);

    github.open({ title: "B", body: FORM_BODY, labels: [LABEL] });
    await board.stop();
    await expect(poller.pollOnce()).rejects.toThrow();
    expect(cursor.since).toBe(since);
    // Start a board again so afterEach can stop it.
    board = await Board.start();
  });
});

/** A board client that runs `after` once, right after the poll's task snapshot. */
class StaleSnapshot extends BoardClient {
  private pending: (() => Promise<unknown>) | undefined;

  constructor(after: () => Promise<unknown>) {
    super({ url: board.url, token: board.connectorToken });
    this.pending = after;
  }

  override async tasks(taskType?: string) {
    const snapshot = await super.tasks(taskType);
    const after = this.pending;
    this.pending = undefined;
    if (after !== undefined) await after();
    return snapshot;
  }
}

/** A second intake type, so an issue can move from one type to another. */
const TRIAGE_POLICY = `type: triage
autonomy: L4
create:
  kinds: [human, connector]
claim:
  kinds: [agent]
lease_seconds: 120
intake:
  github:
    label: "task:triage"
input_schema:
  type: object
  properties:
    description: { type: string }
output_schema:
  type: object
`;

describe("review findings on PR 19", () => {
  it("leaves a task a person cancelled on the board cancelled", async () => {
    const n = github.open({ title: "Notes", body: FORM_BODY, labels: [LABEL] });
    await poller.pollOnce();
    const [task] = await intakeTasks();
    await board.call(board.adminToken, "POST", `/tasks/${task?.id ?? ""}/cancel`, {
      reason: "not this week",
    });

    // The newest issue is seen on every poll, and again after an edit.
    expect((await poller.pollOnce()).handled[0]?.action.kind).toBe("unchanged");
    github.change(n, { title: "Notes, edited" });
    expect((await poller.pollOnce()).handled[0]?.action.kind).toBe("unchanged");
    expect((await intakeTasks()).map((t) => t.state)).toEqual(["cancelled"]);
  });

  it("comments instead of cancelling when a worker claimed the task after the snapshot", async () => {
    const n = github.open({ title: "Notes", body: FORM_BODY, labels: [LABEL] });
    await poller.pollOnce();
    const [task] = await intakeTasks();
    const id = task?.id ?? "";

    github.change(n, { state: "closed" });
    const stale = newPoller(cursor, new StaleSnapshot(() => board.claim(id)));
    expect((await stale.pollOnce()).handled[0]?.action.kind).toBe("commented");
    expect((await board.task(id)).state).toBe("claimed");
  });

  it("comments instead of dropping an edit when a worker claimed the task after the snapshot", async () => {
    const n = github.open({ title: "Notes", body: FORM_BODY, labels: [LABEL] });
    await poller.pollOnce();
    const [task] = await intakeTasks();
    const id = task?.id ?? "";

    github.change(n, { title: "Notes, edited" });
    const stale = newPoller(cursor, new StaleSnapshot(() => board.claim(id)));
    expect((await stale.pollOnce()).handled[0]?.action.kind).toBe("commented");
    const after = await board.task(id);
    expect(after).toMatchObject({ state: "claimed", title: "Notes" });
  });

  it("creates the new type's task when the label changes after the old task is done", async () => {
    await board.stop();
    board = await Board.start({ "triage.yaml": TRIAGE_POLICY });
    poller = newPoller();
    const triager = await board.register({ id: "triager", kind: "agent", capabilities: ["triage"] });

    const n = github.open({ title: "Notes", body: FORM_BODY, labels: ["task:triage"] });
    await poller.pollOnce();
    const [triage] = await intakeTasks();
    const { lease } = (await board.call(triager, "POST", `/tasks/${triage?.id ?? ""}/claim`)) as {
      lease: { id: string };
    };
    await board.call(triager, "POST", `/leases/${lease.id}/submit`, { result: {} });
    expect((await board.task(triage?.id ?? "")).state).toBe("done");

    github.change(n, { labels: [LABEL] });
    expect((await poller.pollOnce()).handled[0]?.action.kind).toBe("created");
    expect((await poller.pollOnce()).handled[0]?.action.kind).toBe("unchanged");
    const tasks = await intakeTasks();
    expect(tasks.map((t) => [t.task_type, t.state, t.idempotency_key])).toEqual([
      ["triage", "done", `github:AsoSunag/MAgent#${n}`],
      [RUN, "queued", `github:AsoSunag/MAgent#${n}~2`],
    ]);
  });
});
