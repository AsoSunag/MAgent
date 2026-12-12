// Week 6 day 5, done when: a browser e2e approves a release-notes run,
// changes a rung and disables a worker, whose claim goes back to the
// queue. The self-approval and injected-markup tests pass.

import { expect, test, type Page } from "@playwright/test";

import { Board } from "./board";

let board: Board;
let planner = "";
let drafter = "";
let runner = "";
let other = "";

const RANGE = "v1.1.0..v1.2.0";
/** Markup that would run if the page ever treated a result as HTML. */
const INJECTED = `<img src=x onerror="window.__pwned='img'"><script>window.__pwned='script'</script>`;

test.beforeAll(async () => {
  board = await Board.start();
  planner = await board.register({ id: "planner", kind: "agent", capabilities: ["release-notes.run"] });
  drafter = await board.register({ id: "release-notes-agent", kind: "agent", capabilities: ["release-notes.draft"] });
  runner = await board.register({
    id: "night-runner",
    kind: "agent",
    capabilities: ["release-notes.run"],
    labels: { os: "linux", gpu: "true" },
  });
  other = await board.register({ id: "ana", kind: "human", capabilities: ["chore"], owner: "ana" });
});

test.afterAll(async () => {
  await board.stop();
});

async function signIn(page: Page, token: string): Promise<void> {
  await page.goto(`${board.url}/ui/`);
  await page.getByLabel("Your worker token").fill(token);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("heading", { name: "Inbox" })).toBeVisible();
}

/** A release-notes run planned into one draft, which the agent submits; the draft's id. */
async function plannedDraft(markdown: string): Promise<{ run: string; draft: string }> {
  const run = await board.create(board.humanToken, {
    task_type: "release-notes.run",
    title: `Release notes for ${RANGE}`,
    inputs: { range: RANGE },
  });
  const lease = await board.claim(planner, run);
  await board.submit(planner, lease, {
    children: [{ step: "draft", type: "release-notes.draft", title: "Draft the notes", inputs: { range: RANGE } }],
  });
  const draft = (await board.tasks()).find((t) => t.title === "Draft the notes" && t.state === "queued");
  if (!draft) throw new Error("the plan made no draft");
  const draftLease = await board.claim(drafter, draft.id);
  await board.submit(drafter, draftLease, { markdown });
  return { run, draft: draft.id };
}

test("a person reviews a release-notes run: reject with feedback, then approve the resubmission", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  const first = ["# MAgent v1.2.0", "", "## What's new", "- A web UI", "- Tracing", "", INJECTED].join("\n");
  const { run, draft } = await plannedDraft(first);

  await signIn(page, board.humanToken);
  await page.getByRole("link", { name: "Runs" }).click();
  const tree = page.getByRole("tree", { name: `Release notes for ${RANGE}` });
  await expect(tree).toBeVisible();
  await expect(tree.locator(`[data-task="${draft}"]`)).toContainText("Awaiting approval");

  await tree.getByRole("link", { name: /Draft the notes/ }).click();
  await expect(page.getByRole("heading", { name: "Draft the notes" })).toBeVisible();
  // The result is text: the markup is shown and never runs.
  await expect(page.getByTestId("result")).toContainText("<script>window.__pwned='script'</script>");
  await expect(page.getByTestId("result").locator("img, script")).toHaveCount(0);

  // Reject needs feedback.
  await page.getByRole("button", { name: "Reject" }).click();
  await expect(page.getByRole("alert").filter({ hasText: "needs feedback" })).toBeVisible();
  await page.getByLabel("Feedback for the worker").fill("Say what the web UI does.");
  await page.getByRole("button", { name: "Reject" }).click();
  await expect(page.getByText("Rejected. The task is back in the queue")).toBeVisible();
  await expect(page.locator(".task-header")).toContainText("Queued");
  expect((await board.task(draft)).state).toBe("queued");

  // The agent takes the feedback and submits again.
  const second = ["# MAgent v1.2.0", "", "## What's new", "- Web UI: inbox, approvals and the ladder", "- Tracing", "", INJECTED].join("\n");
  const lease = await board.claim(drafter, draft);
  await board.submit(drafter, lease, { markdown: second });

  await page.reload();
  await expect(page.getByRole("heading", { name: "Result · submission 2" })).toBeVisible();
  // A resubmission opens on what changed.
  await expect(page.getByRole("tab", { name: "Changes since submission 1" })).toHaveAttribute("aria-selected", "true");
  const diff = page.getByTestId("diff");
  await expect(diff.locator(".diff-line.del")).toHaveText(["−removed: - A web UI"]);
  await expect(diff.locator(".diff-line.add")).toHaveText(["+added: - Web UI: inbox, approvals and the ladder"]);
  await expect(diff.locator("img, script")).toHaveCount(0);
  await expect(page.getByTestId("feedback")).toHaveText("Say what the web UI does.");

  await page.getByRole("button", { name: "Approve" }).click();
  await expect(page.getByText("Approved. The board recorded result_approved.")).toBeVisible();
  await expect(page.locator(".task-header")).toContainText("Done");
  expect((await board.task(draft)).state).toBe("done");

  await page.getByRole("link", { name: "Runs" }).click();
  await expect(page.locator(`[data-run="${run}"]`)).toContainText("1 of 1 done");
  expect(await page.evaluate(() => (window as unknown as { __pwned?: string }).__pwned)).toBeUndefined();
  expect(errors).toEqual([]);
});

test("a result the person's copilot submitted has no buttons, and the board refuses its approval", async ({ page }) => {
  const id = await board.create(board.copilotToken, {
    task_type: "chore",
    title: "Update the Windows quickstart",
    inputs: { description: "PowerShell 5.1 steps" },
  });
  const lease = await board.claim(board.copilotToken, id);
  await board.submit(board.copilotToken, lease, { summary: "Rewrote the steps" });

  await signIn(page, board.humanToken);
  await page.goto(`${board.url}/ui/#/tasks/${id}`);
  await expect(page.getByTestId("own-result")).toContainText("another person approves it");
  await expect(page.getByRole("button", { name: "Approve" })).toHaveCount(0);

  // The same request the button would send, from the page: refused.
  const status = await page.evaluate(async (taskId) => {
    const session = (await (await fetch("/session")).json()) as { csrf_token: string };
    const response = await fetch(`/tasks/${taskId}/approve`, { method: "POST", headers: { "x-csrf-token": session.csrf_token } });
    return response.status;
  }, id);
  expect(status).toBe(403);
  expect((await board.task(id)).state).toBe("awaiting_approval");
});

test("an admin person moves a type to another rung and creates a type", async ({ page }) => {
  await signIn(page, board.humanToken);
  await page.getByRole("link", { name: "Ladder" }).click();
  await expect(page.getByRole("heading", { name: "Task types and the ladder" })).toBeVisible();

  await page.getByRole("button", { name: "chore to L1" }).click();
  const dialog = page.getByRole("dialog", { name: "Move chore" });
  await expect(dialog).toContainText("from L0 to L1");
  await dialog.getByRole("button", { name: "Change rung" }).click();
  await expect(dialog.getByRole("alert")).toContainText("Give a reason");
  await dialog.getByLabel("Reason, kept in the event").fill("Chores have been steady for a month");
  await dialog.getByRole("button", { name: "Change rung" }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByRole("button", { name: "chore to L1" })).toHaveAttribute("aria-pressed", "true");
  const recent = page.locator("section", { hasText: "Recent changes" });
  await expect(recent).toContainText("chore moved from L0 to L1 · ui");
  await expect(recent).toContainText("Chores have been steady for a month");

  // Above L2 without an output schema, the board refuses, and says why.
  await page.getByRole("link", { name: "Ladder" }).click();
  await page.getByRole("button", { name: "New type" }).click();
  const create = page.getByRole("dialog", { name: "New task type" });
  await create.getByLabel("Name").fill("water-plants");
  await create.getByLabel(/Input fields/).fill("room");
  await create.getByRole("radio", { name: /L1/ }).click();
  await create.getByLabel("Reason, kept in the event").fill("The office has plants now");
  await create.getByRole("button", { name: "Create type" }).click();
  await expect(create).toBeHidden();
  await expect(page.locator('tr[data-type="water-plants"]')).toBeVisible();
  await expect(page.getByRole("button", { name: "water-plants to L1" })).toHaveAttribute("aria-pressed", "true");
  await expect(recent).toContainText("water-plants created at L1 · ui");
});

test("an admin person disables a worker, and its claim goes back to the queue", async ({ page }) => {
  const run = await board.create(board.humanToken, {
    task_type: "release-notes.run",
    title: "Release notes for v1.0.0..v1.1.0",
    inputs: { range: "v1.0.0..v1.1.0" },
  });
  await board.claim(runner, run);
  expect((await board.task(run)).holder).toBe("night-runner");

  await signIn(page, board.humanToken);
  await page.getByRole("link", { name: "Workers" }).click();
  await page.locator('[data-worker="night-runner"]').click();
  await expect(page.getByTestId("worker-state")).toHaveText("working");
  // It reached the board from this machine.
  await expect(page.getByTestId("worker-where")).toContainText("this machine");
  // Its labels, set by the admin at registration (week 7).
  await expect(page.getByTestId("worker-labels")).toHaveText("gpu=trueos=linux");
  await expect(page.getByTestId("current-claims")).toContainText("Release notes for v1.0.0..v1.1.0");

  await page.getByRole("button", { name: "Disable" }).click();
  const dialog = page.getByRole("dialog", { name: "Disable night-runner" });
  await dialog.getByLabel(/Reason/).fill("Retired");
  await dialog.getByRole("button", { name: "Disable" }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByTestId("worker-state")).toHaveText("disabled");
  await expect(page.getByTestId("current-claims")).toHaveText("No claim held.");
  await expect(page.locator(".claims")).toContainText("released");

  const task = await board.task(run);
  expect(task.state).toBe("queued");
  expect(task.holder).toBeNull();
  await expect(page.getByRole("button", { name: "Enable" })).toBeVisible();
});

test("an admin person invites a worker and sees a one-time code, never a token", async ({ page }) => {
  await signIn(page, board.humanToken);
  await page.getByRole("link", { name: "Workers" }).click();
  await page.getByRole("button", { name: "Invite a worker" }).click();
  const dialog = page.getByRole("dialog", { name: "Invite a worker" });
  await dialog.getByLabel("Worker id").fill("translate-agent");
  await dialog.getByLabel("Kind").selectOption("agent");
  await dialog.getByRole("checkbox", { name: "translate" }).check();
  await dialog.getByRole("button", { name: "Invite" }).click();

  const codeDialog = page.getByRole("dialog", { name: "Join code for translate-agent" });
  const code = codeDialog.getByTestId("join-command");
  await expect(code).toContainText("board worker join");
  await expect(code).toContainText("--code mgj_");
  await expect(code).not.toContainText("mgt_");
  await expect(codeDialog).toContainText("translate-agent as an agent that may take translate");
  await codeDialog.getByRole("button", { name: "Done" }).click();
  await expect(page.locator('[data-worker="translate-agent"]')).toBeVisible();

  // Rotating answers with a code too.
  await page.getByRole("button", { name: "Rotate token" }).click();
  await page.getByRole("dialog", { name: "Rotate translate-agent's token" }).getByRole("button", { name: "Rotate token" }).click();
  await expect(page.getByRole("dialog", { name: "New code for translate-agent" }).getByTestId("join-command")).toContainText("--code mgj_");
});

test("an admin person changes a pool's size from the Workers tab, with a reason", async ({ page }) => {
  await signIn(page, board.humanToken);
  await page.getByRole("link", { name: "Workers" }).click();
  const pool = page.locator('[data-pool="summarisers"]');
  await expect(pool).toContainText("summarise-pr");
  await expect(pool).toContainText("net=internal");
  await expect(pool.getByTestId("pool-size")).toContainText("0 to 2 instances");
  await pool.getByRole("button", { name: "Change size" }).click();
  const dialog = page.getByRole("dialog", { name: "Change summarisers" });
  await dialog.getByLabel("Fewest instances").fill("1");
  await dialog.getByLabel("Most instances").fill("3");
  await dialog.getByLabel(/Reason/).fill("Release week");
  await dialog.getByRole("button", { name: "Change pool" }).click();
  await expect(dialog).toBeHidden();
  await expect(pool.getByTestId("pool-size")).toContainText("1 to 3 instances");

  const detail = (await board.call(board.adminToken, "GET", "/pools/summarisers")) as {
    events: { actor: { id?: string }; kind: { type: string; channel?: string; reason?: string } }[];
  };
  const change = detail.events.find((e) => e.kind.type === "pool_changed");
  expect(change?.kind).toMatchObject({ channel: "ui", reason: "Release week" });
  expect(change?.actor.id).toBe("gautier");
});

test("a person who is not an admin sees the ladder and workers without changes", async ({ page }) => {
  await signIn(page, other);
  await page.getByRole("link", { name: "Ladder" }).click();
  await expect(page.getByRole("button", { name: "chore to L2" })).toBeDisabled();
  await expect(page.getByRole("button", { name: "New type" })).toBeHidden();
  await page.getByRole("link", { name: "Workers" }).click();
  await expect(page.getByRole("button", { name: "Invite a worker" })).toBeHidden();
  await page.locator('[data-worker="release-notes-agent"]').click();
  await expect(page.getByRole("button", { name: "Disable" })).toHaveCount(0);
  await expect(page.locator('[data-pool="summarisers"]')).toBeVisible();
  await expect(page.getByRole("button", { name: "Change size" })).toHaveCount(0);
});
