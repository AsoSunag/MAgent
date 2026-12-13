// Week 7 day 7, done when: a person claims a worker as copilot on a queued
// chore, sees where the request stands, chats with the worker that takes
// it, and submits the worker's proposal; the chat becomes the transcript.
// The worker here is played with its token over the API, as a runtime would.

import { expect, test, type Page } from "@playwright/test";

import { Board } from "./board";

let board: Board;
let helperToken = "";

test.beforeAll(async () => {
  board = await Board.start();
  helperToken = await board.register({ id: "helper", kind: "agent", capabilities: ["chore"] });
});

test.afterAll(async () => {
  await board.stop();
});

async function signIn(page: Page): Promise<void> {
  await page.goto(`${board.url}/ui/`);
  await page.getByLabel("Your worker token").fill(board.humanToken);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("heading", { name: "Inbox" })).toBeVisible();
}

/** The helper agent asks for work in copilot mode; the lease it took. */
async function takeRequest(): Promise<string> {
  const body = (await board.call(helperToken, "POST", "/tasks/claim", { modes: ["copilot"] })) as {
    lease: { id: string };
  };
  await board.call(helperToken, "POST", `/leases/${body.lease.id}/heartbeat`, {});
  return body.lease.id;
}

test("a person works a chore with a copilot and submits its proposal", async ({ page }) => {
  const id = await board.create(board.humanToken, {
    task_type: "chore",
    title: "Write the copilot changelog entry",
    inputs: { description: "One line for the changelog." },
  });
  await signIn(page);
  await page.goto(`${board.url}/ui/#/tasks/${id}`);
  const panel = page.getByTestId("copilot");

  await panel.getByRole("button", { name: "Claim a worker as copilot" }).click();
  await expect(panel.getByTestId("copilot-waiting")).toHaveText("Waiting for a copilot: you are next.");
  expect((await board.task(id)).state).toBe("queued");

  const lease = await takeRequest();
  await board.call(helperToken, "POST", `/leases/${lease}/messages`, {
    body: "Hello gautier. Here is a first proposal.",
    proposal: { summary: "Added copilot mode to the task view." },
  });
  // The panel picks up the claim on the next refresh, or at once on reload.
  await page.reload();
  const chat = panel.getByTestId("chat");
  await expect(chat).toContainText("Hello gautier. Here is a first proposal.");
  await expect(panel.getByTestId("proposal")).toContainText("Added copilot mode to the task view.");

  await panel.getByLabel("Message").fill("Say where, please.");
  await panel.getByRole("button", { name: "Send" }).click();
  await expect(chat.locator("[data-author=person]")).toContainText("Say where, please.");
  const said = (await board.call(helperToken, "GET", `/leases/${lease}/messages?after=1`)) as {
    messages: { body: string }[];
  };
  expect(said.messages.map((m) => m.body)).toEqual(["Say where, please."]);

  // A later proposal replaces the one shown, without a reload.
  await board.call(helperToken, "POST", `/leases/${lease}/messages`, {
    body: "In the task view.",
    proposal: { summary: "Added copilot mode to the task view, under Copilot." },
  });
  await expect(panel.getByTestId("proposal")).toContainText("under Copilot.");

  await panel.getByRole("button", { name: "Submit this result" }).click();
  await expect(page.getByTestId("own-result")).toBeVisible();
  await expect(page.getByTestId("copilot")).toHaveCount(0);
  const events = (await board.call(board.adminToken, "GET", `/tasks/${id}/events`)) as { kind: { type: string } }[];
  expect(events.map((e) => e.kind.type)).toContain("transcript_attached");
  expect((await board.task(id)).state).toBe("awaiting_approval");
});

test("a person cancels a request no worker took, or hands a session back", async ({ page }) => {
  const id = await board.create(board.humanToken, {
    task_type: "chore",
    title: "Tidy the pool docs",
    inputs: {},
  });
  await signIn(page);
  await page.goto(`${board.url}/ui/#/tasks/${id}`);
  const panel = page.getByTestId("copilot");

  await panel.getByRole("button", { name: "Claim a worker as copilot" }).click();
  await panel.getByRole("button", { name: "Cancel request" }).click();
  await expect(panel.getByRole("button", { name: "Claim a worker as copilot" })).toBeVisible();

  await panel.getByRole("button", { name: "Claim a worker as copilot" }).click();
  await expect(panel.getByTestId("copilot-waiting")).toBeVisible();
  await takeRequest();
  await page.reload();
  await expect(panel.getByTestId("chat")).toBeVisible();
  await panel.getByRole("button", { name: "Hand back to the queue" }).click();
  await expect(panel.getByRole("button", { name: "Claim a worker as copilot" })).toBeVisible();
  const task = await board.task(id);
  expect([task.state, task.holder]).toEqual(["queued", null]);
});
