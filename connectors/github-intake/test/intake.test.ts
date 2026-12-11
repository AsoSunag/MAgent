// The intake against a real board (T4.3, T5.1 to T5.3): a labelled issue
// becomes one task however many polls or deliveries see it, edits update it
// while it waits, a removed label or a closed issue cancels it unless
// someone works it, and the write-back keeps one status comment and a
// magent:<state> label on the issue.

import { InMemorySpanExporter, SimpleSpanProcessor } from "@opentelemetry/sdk-trace";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { BoardClient } from "../src/board.js";
import { Intake } from "../src/intake.js";
import { parseTraceparent, Tracing } from "../src/otel.js";
import { MemoryCursor, Poller } from "../src/poller.js";
import { WriteBack } from "../src/writeback.js";
import { Board } from "./board.js";
import { receiver } from "./deliver.js";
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

/**
 * A board client whose task reads come back just before something else
 * happens on the board: `after` runs once, after the first read of a task,
 * so it lands between the intake's fresh read and its cancel.
 */
class RaceAfterRead extends BoardClient {
  private pending: (() => Promise<unknown>) | undefined;

  constructor(after: () => Promise<unknown>) {
    super({ url: board.url, token: board.connectorToken });
    this.pending = after;
  }

  override async task(id: string) {
    const read = await super.task(id);
    const after = this.pending;
    this.pending = undefined;
    if (after !== undefined) await after();
    return read;
  }
}

describe("claim_before_cancel_is_kept", () => {
  it("keeps a claim that lands between the intake's read and its cancel, and comments", async () => {
    const n = github.open({ title: "Notes", body: FORM_BODY, labels: [LABEL] });
    await poller.pollOnce();
    const [task] = await intakeTasks();
    const id = task?.id ?? "";

    // The snapshot and the fresh read both show the task queued; the claim
    // lands after that read, before the cancel reaches the board.
    github.change(n, { state: "closed" });
    const racing = newPoller(cursor, new RaceAfterRead(() => board.claim(id)));
    const { handled } = await racing.pollOnce();
    expect(handled[0]?.action.kind).toBe("commented");
    expect((await board.task(id)).state).toBe("claimed");

    // The board refused the stale cancel as a version conflict and wrote
    // no task_cancelled; the intake read again and commented instead.
    const events = await board.events(id);
    const kinds = events.map((e) => e.kind.type);
    expect(kinds).not.toContain("task_cancelled");
    const refused = events.find((e) => e.kind.type === "command_rejected");
    expect(refused?.kind).toMatchObject({ rule: "version_conflict" });
    expect(kinds.at(-1)).toBe("comment_added");
  });
});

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

describe("labelled_issue_creates_one_task (webhook)", () => {
  it("creates one task from a signed delivery, and a redelivery is a no-op", async () => {
    const n = github.open({ title: "Release notes for v1.3", body: FORM_BODY, labels: [LABEL] });
    const client = new BoardClient({ url: board.url, token: board.connectorToken });
    const { deliver } = receiver(github, client, log);

    const first = await deliver("issues.labeled", {}, "delivery-1");
    expect(first).toMatchObject({
      status: 200,
      body: { ok: true, outcome: { kind: "handled", issue: n, action: { kind: "created" } } },
    });
    const [task] = await intakeTasks();
    expect(task).toMatchObject({
      task_type: RUN,
      inputs: { range: "v1.2..v1.3", languages: ["en"], description: FORM_BODY },
      idempotency_key: `github:AsoSunag/MAgent#${n}`,
    });
    const events = await board.events(task?.id ?? "");

    // GitHub redelivers the same delivery: dropped before the intake sees it.
    const again = await deliver("issues.labeled", {}, "delivery-1");
    expect(again.body).toEqual({ ok: true, outcome: { kind: "duplicate" } });
    // A new delivery for the same issue, and the poller: the task already exists.
    const other = await deliver("issues.labeled", {}, "delivery-2");
    expect(other.body).toMatchObject({ outcome: { action: { kind: "unchanged" } } });
    await poller.pollOnce();
    expect(await intakeTasks()).toHaveLength(1);
    expect(await board.events(task?.id ?? "")).toHaveLength(events.length);
  });

  it("acts on the issue as it is now, not on a stale payload", async () => {
    const n = github.open({ title: "Release notes for v1.3", body: FORM_BODY, labels: [LABEL] });
    const client = new BoardClient({ url: board.url, token: board.connectorToken });
    const { deliver } = receiver(github, client, log);
    // The label went before the (late) labeled delivery arrived.
    github.change(n, { labels: [] });
    const reply = await deliver("issues.labeled");
    expect(reply.body).toMatchObject({ outcome: { action: { kind: "unchanged" } } });
    expect(await intakeTasks()).toHaveLength(0);
  });
});

describe("issue_body_cannot_change_policy (webhook)", () => {
  it("keeps type and autonomy whatever a delivered body's YAML says", async () => {
    const body = [
      "```yaml",
      "range: v1.2..v1.3",
      "autonomy: L4",
      "type: sign-off",
      "approve: { kinds: [agent] }",
      "```",
    ].join("\n");
    github.open({ title: "Release notes for v1.3", body, labels: [LABEL] });
    const client = new BoardClient({ url: board.url, token: board.connectorToken });
    const { deliver } = receiver(github, client, log);
    await deliver("issues.labeled");
    const [task] = await intakeTasks();
    expect(task?.task_type).toBe(RUN);
    expect(task?.inputs).toEqual({ range: "v1.2..v1.3", description: body });
    const policies = (await board.call(board.humanToken, "GET", "/policies")) as {
      task_type: string;
      autonomy: string;
    }[];
    expect(policies.find((p) => p.task_type === "sign-off")?.autonomy).toBe("L0");
  });
});

describe("bot_events_are_ignored", () => {
  it("skips the App's own deliveries: its comment, and an issue it opened", async () => {
    github.open({ title: "Status", body: FORM_BODY, labels: [LABEL], author: BOT });
    const client = new BoardClient({ url: board.url, token: board.connectorToken });
    const { deliver } = receiver(github, client, log);
    expect((await deliver("issue_comment.created")).body).toMatchObject({
      outcome: { kind: "skipped", reason: "sent by the intake's own bot account" },
    });
    expect((await deliver("issues.opened")).body).toMatchObject({ outcome: { kind: "skipped" } });
    // The poller sees the bot's issue too, and skips it.
    expect((await poller.pollOnce()).handled[0]?.action.kind).toBe("skipped");
    expect(await intakeTasks()).toHaveLength(0);
  });

  it("with a token, tells its own writes apart by their markers, not by the account", async () => {
    github = new FakeIssues(true);
    const n = github.open({ title: "Release notes for v1.3", body: FORM_BODY, labels: [LABEL] });
    const client = new BoardClient({ url: board.url, token: board.connectorToken });
    const { deliver } = receiver(github, client, log);
    // The person the token belongs to labels the issue: that counts.
    expect((await deliver("issues.labeled")).body).toMatchObject({
      outcome: { action: { kind: "created" } },
    });
    const writeBack = newWriteBack(github.self);
    await writeBack.sync();
    expect(github.writes).toEqual([`label #${n} +magent:queued`, `comment #${n}`]);

    // Their deliveries come back as the same account: the status comment and
    // the magent: label are skipped, a person's comment changes nothing.
    const status = (await github.comments(n))[0]?.body ?? "";
    const self = { sender: { login: "gautier" } };
    expect(
      (await deliver("issue_comment.created", { ...self, comment: { body: status } })).body,
    ).toMatchObject({ outcome: { kind: "skipped", reason: "the intake's own status comment" } });
    expect(
      (await deliver("issue_comment.created", { ...self, comment: { body: "Thanks!" } })).body,
    ).toMatchObject({ outcome: { kind: "ignored" } });
    expect(
      (await deliver("issues.labeled", { ...self, label: { name: "magent:queued" } })).body,
    ).toMatchObject({ outcome: { kind: "skipped", reason: "the write-back's own label magent:queued" } });
    expect(await intakeTasks()).toHaveLength(1);
  });
});

describe("status_comment_and_label_written_back", () => {
  /** gautier, as a person who may sign off. */
  async function signer(): Promise<string> {
    return board.register({ id: "signer", kind: "human", capabilities: ["sign-off"] });
  }

  async function signOff(runId: string, decision: "ship" | "hold"): Promise<string> {
    const child = (await board.tasks()).find((t) => t.parent === runId && t.task_type === "sign-off");
    const id = child?.id ?? "";
    const token = await signer();
    const { lease } = (await board.call(token, "POST", `/tasks/${id}/claim`, {})) as {
      lease: { id: string };
    };
    await board.call(token, "POST", `/leases/${lease.id}/submit`, { result: { decision } });
    return id;
  }

  it("writes one comment edited in place, swaps the label, and closes on ship", async () => {
    const n = github.open({ title: "Release notes for v1.3", body: FORM_BODY, labels: [LABEL] });
    await poller.pollOnce();
    const [run] = await intakeTasks();
    const runId = run?.id ?? "";
    const writeBack = newWriteBack(BOT);

    expect(await writeBack.sync()).toEqual([
      { issue: n, task: runId, state: "queued", wrote: ["label", "comment"] },
    ]);
    let [comment] = await github.comments(n);
    expect(comment?.author).toBe(BOT);
    expect(comment?.body).toContain(`<!-- magent:status task=${runId} -->`);
    expect(comment?.body).toContain(`[\`${runId}\`](${PUBLIC}/tasks/${runId})`);
    expect(comment?.body).toContain("is **queued**");
    // Nothing moved: no GitHub call at all.
    expect(await writeBack.sync()).toEqual([]);

    // The planner's plan is applied (L4): the run is done, the sign-off waits.
    await board.submitPlan(await board.claim(runId));
    await writeBack.sync();
    [comment] = await github.comments(n);
    expect(comment?.body).toContain("is **in progress**");
    expect(comment?.body).toContain("| Sign off | `sign-off` | queued |");
    expect(github.get(n).labels).toEqual([LABEL, "magent:in_progress"]);

    const signOffId = await signOff(runId, "ship");
    await writeBack.sync();
    expect(github.get(n).labels).toEqual([LABEL, "magent:awaiting_approval"]);
    expect(github.get(n).state).toBe("open");

    // Admins may approve their own work; nobody else may approve their own result.
    await board.call(board.adminToken, "POST", `/tasks/${signOffId}/approve`);
    await writeBack.sync();
    expect(github.get(n)).toMatchObject({ state: "closed", labels: [LABEL, "magent:done"] });
    [comment] = await github.comments(n);
    expect(comment?.body).toContain("is **done**");
    expect(comment?.body).toContain("Signed off to ship, so the issue is closed.");
    expect(await github.comments(n)).toHaveLength(1);
    expect(github.writes.filter((w) => w.startsWith("comment"))).toEqual([`comment #${n}`]);

    // The intake sees the closed issue: the tree is done, so nothing is cancelled.
    expect((await poller.pollOnce()).handled[0]?.action.kind).toBe("unchanged");

    // A restarted connector finds its comment as wanted and leaves a reopened issue open.
    github.change(n, { state: "open" });
    const writes = github.writes.length;
    expect(await newWriteBack(BOT).sync()).toEqual([
      { issue: n, task: runId, state: "done", wrote: [] },
    ]);
    expect(github.writes).toHaveLength(writes);
    expect(github.get(n).state).toBe("open");
  });

  it("leaves the issue open when the sign-off says hold", async () => {
    const n = github.open({ title: "Release notes for v1.3", body: FORM_BODY, labels: [LABEL] });
    await poller.pollOnce();
    const [run] = await intakeTasks();
    const runId = run?.id ?? "";
    await board.submitPlan(await board.claim(runId));
    const signOffId = await signOff(runId, "hold");
    await board.call(board.adminToken, "POST", `/tasks/${signOffId}/approve`);

    await newWriteBack(BOT).sync();
    expect(github.get(n)).toMatchObject({ state: "open", labels: [LABEL, "magent:done"] });
    expect((await github.comments(n))[0]?.body).toContain("Signed off to hold");
  });

  it("does not take over a marker comment someone else wrote, with a token either", async () => {
    github = new FakeIssues(true);
    const n = github.open({ title: "Release notes for v1.3", body: FORM_BODY, labels: [LABEL] });
    github.addComment(n, "<!-- magent:status task=forged -->\nnot mine", "someone");
    await newPoller().pollOnce();
    await newWriteBack(github.self).sync();
    const comments = await github.comments(n);
    expect(comments.map((c) => c.author)).toEqual(["someone", "gautier"]);
    expect(comments[0]?.body).toContain("not mine");
    expect(comments[1]?.body).toContain("is **queued**");
  });

  it("writes the other issues when one fails, and retries it on the next pass", async () => {
    const a = github.open({ title: "A", body: FORM_BODY, labels: [LABEL] });
    const b = github.open({ title: "B", body: FORM_BODY, labels: [LABEL] });
    await poller.pollOnce();
    github.failing.add(a);
    const lines: string[] = [];
    const writeBack = new WriteBack({
      board: new BoardClient({ url: board.url, token: board.connectorToken }),
      github,
      repo: github.repo,
      linkBase: PUBLIC,
      selfLogin: BOT,
      log: (line) => lines.push(line),
    });
    expect((await writeBack.sync()).map((r) => r.issue)).toEqual([b]);
    expect(lines).toContain(`#${a}: write-back failed: #${a} is locked`);
    expect(await github.comments(a)).toHaveLength(0);

    github.failing.delete(a);
    expect((await writeBack.sync()).map((r) => r.issue)).toEqual([a]);
    expect(await github.comments(a)).toHaveLength(1);
  });

  it("marks a cancelled task, and ignores comments it did not write", async () => {
    const n = github.open({ title: "Release notes for v1.3", body: FORM_BODY, labels: [LABEL] });
    github.addComment(n, "<!-- magent:status task=forged -->\nnot mine", "someone");
    await poller.pollOnce();
    github.change(n, { labels: ["docs"] });
    await poller.pollOnce();

    await newWriteBack(BOT).sync();
    const comments = await github.comments(n);
    expect(comments).toHaveLength(2);
    expect(comments[0]?.body).toContain("not mine");
    expect(comments[1]?.body).toContain("is **cancelled**");
    expect(github.get(n).labels).toEqual(["docs", "magent:cancelled"]);
  });
});

describe("status_comment_has_no_loopback_link", () => {
  it("names the task id with no link when the board is only on this machine", async () => {
    const n = github.open({ title: "Release notes for v1.3", body: FORM_BODY, labels: [LABEL] });
    await poller.pollOnce();
    const [run] = await intakeTasks();
    const runId = run?.id ?? "";
    // BOARD_PUBLIC_URL unset, then set to a loopback address such as the board's own.
    for (const linkBase of [null, board.url, "http://localhost:7700"]) {
      github = new FakeIssues();
      github.open({ title: "Release notes for v1.3", body: FORM_BODY, labels: [LABEL] });
      await newWriteBack(BOT, linkBase).sync();
      const body = (await github.comments(n))[0]?.body ?? "";
      const head = `**MAgent** task \`${runId}\` (\`${RUN}\`) is **queued**.`;
      expect(body, String(linkBase)).toContain(head);
      expect(body, String(linkBase)).not.toContain("](");
      expect(body, String(linkBase)).not.toMatch(/127\.0\.0\.1|localhost|\/tasks\//);
    }
  });
});

/** BOARD_PUBLIC_URL in these tests, unless one passes null (unset) or another. */
const PUBLIC = "https://board.example";

function newWriteBack(selfLogin: string, linkBase: string | null = PUBLIC): WriteBack {
  return new WriteBack({
    board: new BoardClient({ url: board.url, token: board.connectorToken }),
    github,
    repo: github.repo,
    ...(linkBase === null ? {} : { linkBase }),
    selfLogin,
  });
}

describe("an_intake_create_roots_its_runs_trace", () => {
  it("sends its span as the create's traceparent, with no issue text in the span", async () => {
    const exporter = new InMemorySpanExporter();
    const tracing = Tracing.with(new SimpleSpanProcessor({ exporter }), "test-intake");
    const sent: (string | null)[] = [];
    const fetch: typeof globalThis.fetch = (input, init) => {
      if (init?.method === "POST") sent.push(new Headers(init.headers).get("traceparent"));
      return globalThis.fetch(input, init);
    };
    const intake = new Intake({
      board: new BoardClient({ url: board.url, token: board.connectorToken, fetch }),
      repo: github.repo,
      botLogin: BOT,
      tracing,
    });
    const traced = new Poller(github, intake, new MemoryCursor());
    github.open({ title: "Release notes SECRET-TITLE", body: `${FORM_BODY}\nSECRET-BODY`, labels: [LABEL] });
    await traced.pollOnce();

    const [span] = exporter.getFinishedSpans();
    const [task] = await intakeTasks();
    expect(span?.name).toBe("intake.issue");
    expect(span?.parentSpanContext).toBeUndefined();
    expect(span?.attributes).toMatchObject({
      "magent.task.type": RUN,
      "magent.task.id": task?.id,
      "magent.outcome": "created",
    });
    expect(sent).toHaveLength(1);
    expect(parseTraceparent(sent[0] ?? undefined)?.spanId).toBe(span?.spanContext().spanId);
    expect(JSON.stringify([span?.attributes, span?.status])).not.toContain("SECRET");
    await tracing.shutdown();
  });
});
