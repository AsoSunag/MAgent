// Week 6 day 4, done when: a person signs in, creates a chore and finds it
// in the inbox. Also checks design decision 13 in a real browser: only
// people sign in, the session cookie is out of page script's reach, and
// markup in a task's inputs stays text under the board's CSP.

import { expect, test, type Page } from "@playwright/test";

import { Board } from "./board";

let board: Board;

test.beforeAll(async () => {
  board = await Board.start();
});

test.afterAll(async () => {
  await board.stop();
});

/** Markup that would run if the page ever treated an input as HTML. */
const INJECTED = `<img src=x onerror="window.__pwned='img'"><script>window.__pwned='script'</script><b>bold?</b>`;

/** Record CSP violations and console errors, and any script the test did not expect. */
async function watch(page: Page): Promise<{ violations: string[]; errors: string[] }> {
  const seen = { violations: [] as string[], errors: [] as string[] };
  await page.exposeFunction("__reportViolation", (what: string) => {
    seen.violations.push(what);
  });
  await page.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", (e) => {
      (window as unknown as { __reportViolation: (s: string) => void }).__reportViolation(
        `${e.violatedDirective} ${e.blockedURI}`,
      );
    });
  });
  page.on("console", (message) => {
    if (message.type() === "error") seen.errors.push(message.text());
  });
  page.on("pageerror", (error) => {
    seen.errors.push(error.message);
  });
  return seen;
}

async function signIn(page: Page, token: string): Promise<void> {
  await page.goto(`${board.url}/ui/`);
  await page.getByLabel("Your worker token").fill(token);
  await page.getByRole("button", { name: "Sign in" }).click();
}

test("the board serves the UI under a strict CSP", async ({ request }) => {
  const response = await request.get(`${board.url}/ui/`);
  expect(response.status()).toBe(200);
  const csp = response.headers()["content-security-policy"] ?? "";
  expect(csp).toContain("script-src 'self'");
  expect(csp).toContain("default-src 'none'");
  expect(csp).not.toContain("unsafe-inline");
  expect(csp).not.toContain("unsafe-eval");
  const html = await response.text();
  expect(html, "this board binary was built without the UI").toContain("/ui/assets/");
});

test("an agent's token is refused at sign-in", async ({ page }) => {
  await signIn(page, board.agentToken);
  await expect(page.getByRole("alert")).toContainText("only a person signs in");
  await expect(page.getByRole("heading", { name: "Sign in to the board" })).toBeVisible();
});

test("a copilot's token is refused at sign-in", async ({ page }) => {
  await signIn(page, board.copilotToken);
  await expect(page.getByRole("alert")).toContainText("only a person signs in");
});

test("a person signs in, creates a chore and finds it in the inbox", async ({ page }) => {
  const seen = await watch(page);
  await signIn(page, board.humanToken);
  await expect(page.getByRole("heading", { name: "Inbox" })).toBeVisible();
  await expect(page.getByRole("navigation", { name: "Main" })).toContainText("gautier");

  // The session cookie is HttpOnly: page script cannot read it.
  expect(await page.evaluate(() => document.cookie)).not.toContain("magent_session");
  const cookies = await page.context().cookies();
  const session = cookies.find((c) => c.name === "magent_session");
  expect(session?.httpOnly).toBe(true);
  expect(session?.sameSite).toBe("Strict");

  await page.getByRole("button", { name: "+ New task" }).click();
  const dialog = page.getByRole("dialog", { name: "New task" });
  await expect(dialog).toBeVisible();
  // Only types this person may create: chore, not the agents' types.
  await expect(dialog.getByRole("radio", { name: /chore/ })).toHaveAttribute("aria-checked", "true");
  await expect(dialog.getByRole("radio", { name: /summarise-pr/ })).toHaveCount(0);

  // The form refuses an empty title before the board sees it.
  await dialog.getByRole("button", { name: "Create task" }).click();
  await expect(dialog).toContainText("A title is required");

  await dialog.getByLabel("Title").fill("Tidy the README's install section");
  await dialog.getByLabel(/Description/).fill(`Rewrite it. ${INJECTED}`);
  await dialog.getByRole("button", { name: "Create task" }).click();
  await expect(dialog).toBeHidden();

  const row = page.locator("section", { hasText: "To claim" }).getByRole("link", {
    name: /Tidy the README's install section/,
  });
  await expect(row).toBeVisible();
  await expect(row).toContainText("chore · from gautier");

  const created = (await board.tasks()).filter((t) => t.title === "Tidy the README's install section");
  expect(created).toHaveLength(1);
  expect(created[0]?.source.system).toBe("web");

  // Task detail: the markup in the inputs is shown as text and never runs.
  await row.click();
  await expect(page.getByRole("heading", { name: "Tidy the README's install section" })).toBeVisible();
  const inputs = page.getByTestId("inputs");
  await expect(inputs).toContainText(`<script>window.__pwned='script'</script>`);
  await expect(inputs.locator("img, script, b")).toHaveCount(0);
  await expect(page.getByRole("heading", { name: /History/ })).toBeVisible();
  await expect(page.locator("[data-event=task_created]")).toContainText("Task created");
  expect(await page.evaluate(() => (window as unknown as { __pwned?: string }).__pwned)).toBeUndefined();

  // The task list finds it by state and by words, and not under another state.
  await page.getByRole("link", { name: "Tasks" }).click();
  await page.getByLabel("State").selectOption("queued");
  await expect(page.locator("table.tasks")).toContainText("Tidy the README's install section");
  await page.getByLabel("Search").fill("install README");
  await expect(page.locator("table.tasks tbody tr")).toHaveCount(1);
  await page.getByLabel("State").selectOption("done");
  await expect(page.getByText("No task matches")).toBeVisible();

  expect(seen.violations).toEqual([]);
  // The page's first GET /session, before sign-in, is a 401 the browser logs.
  expect(seen.errors.filter((e) => !e.includes("status of 401"))).toEqual([]);
});

test("a double click on Create makes one task", async ({ page }) => {
  await signIn(page, board.humanToken);
  await page.getByRole("button", { name: "+ New task" }).click();
  const dialog = page.getByRole("dialog", { name: "New task" });
  await dialog.getByLabel("Title").fill("Water the plants");
  await dialog.getByRole("button", { name: "Create task" }).dblclick();
  await expect(dialog).toBeHidden();
  await expect(page.getByRole("link", { name: /Water the plants/ })).toBeVisible();
  expect((await board.tasks()).filter((t) => t.title === "Water the plants")).toHaveLength(1);
});

test("signing out ends the session on the board", async ({ page }) => {
  await signIn(page, board.humanToken);
  await expect(page.getByRole("heading", { name: "Inbox" })).toBeVisible();
  await page.getByRole("button", { name: "Sign out" }).click();
  await expect(page.getByRole("heading", { name: "Sign in to the board" })).toBeVisible();
  await page.reload();
  await expect(page.getByRole("heading", { name: "Sign in to the board" })).toBeVisible();
});
