# GitHub intake

Turns labelled GitHub issues into MAgent tasks and writes each task's status back to its issue (week 3, D10). It reads and writes the issues of one repository with a fine-grained token or as a GitHub App, and talks to the board only through the task API with a `connector` token: it may create, update, cancel and comment, nothing else.

## How an issue maps to a task

A task type takes issues through its policy's `intake` block; the connector reads them from `GET /policies` at each poll.

```yaml
# policies/release-notes.run.yaml
intake:
  github:
    label: "task:release-notes"
```

| On GitHub | On the board |
|---|---|
| An open issue gets the label | `task.create` of that type, `idempotency_key` `github:<owner>/<repo>#<number>`, `source` `{system: github, external_id: <owner>/<repo>#<number>, url}` |
| The issue is edited | `task.update` (title, inputs) while the task is blocked or queued; once it is claimed, one comment saying the edit was not applied |
| The label is removed, or the issue is closed | `task.cancel` while the task is blocked or queued, or done with open children (they are cancelled with it); otherwise one comment |
| The label is added again after the intake cancelled the task | a new task, keyed `...#<number>~2` (then `~3`) |
| Anything other than the intake cancelled the task (a person, a pipeline, the system) | nothing: the issue starts no new task, whatever happens to it next |
| The label changes to another type's | the old task is retired as above, and a task of the new type is created unless the old one is still being worked |
| The issue was opened by the App's bot account, or a delivery was sent by it | nothing |
| The connector's own status comment or `magent:` label comes back as a delivery | nothing |
| The issue has two intake labels | treated as no intake label |

The title is the issue's title. The inputs come from the issue's text, which is untrusted:

- Issue form fields (`### Range` then the answer becomes `range`) and the keys of the first fenced `yaml` block, kept only when the type's `input_schema` declares the key. A YAML key wins over a form field. Form answers are turned into the schema's type (`en, de` into `["en", "de"]` for an array).
- The whole body as `inputs.description`, if the schema declares it.

So a body can never set the task type, its autonomy or any key the schema does not list, and the board checks what remains against the schema. An issue whose inputs the board refuses (no `range`, say) is logged and left; editing the issue retries it.

Before a cancel the intake reads the task again, and both an update and a cancel name the version that read returned (`expected_version`). If the task moved since (a worker claimed it, a result came in, someone commented), the board refuses with 409 and writes nothing; the intake then reads the task again and decides once more, so a task a worker claimed at any moment before the cancel lands gets a comment rather than a cancel, and an edit is never dropped.

## The webhook

With `WEBHOOK_PORT` (or `--webhook-port`) set, the connector also serves `POST /github/webhook`:

- It checks `X-Hub-Signature-256` (HMAC-SHA256 of the raw body under `WEBHOOK_SECRET`, compared in constant time) before parsing anything. A missing or bad signature gets 401 and nothing happens.
- A body is capped at 1 MiB and a request must arrive within 10 s, since both come before the signature can be checked.
- Each `X-GitHub-Delivery` id is kept for 7 days in `WEBHOOK_DELIVERIES`; a repeat answers 200 `duplicate` without touching the board. An id is kept only once its delivery was handled, so a delivery that failed (500, the board down) can be redelivered from the webhook's page.
- An `issues` delivery only says which issue changed: the connector reads the issue again from GitHub and hands it to the same intake as the poller, so a late or out-of-order delivery cannot undo a newer change. A deleted issue counts as closed.
- `issue_comment` deliveries change no task. `ping`, other events and other repositories are answered 200 and ignored.
- The poller keeps running alongside, as the safety net for missed deliveries. The poller, the webhook and the write-back take turns, never at once; the write-back takes one turn per issue, so a delivery waits for one issue's writes at most. Every board and GitHub request times out after 30 seconds, and a turn that runs past 60 seconds is given up: its requests in flight are aborted, and it stops before it next changes the task snapshot or the poll cursor. The next turn starts once it has stopped, so turns never overlap. A delivery caught in a given-up turn gets a 500 and is not recorded, so GitHub can redeliver it. A poll or write-back pass caught in one is tried again at its next interval.

## The write-back

Every 30 seconds (`--write-back-seconds`, 0 turns it off) the connector reads the board's tasks and, for each issue that started one (its newest task):

- keeps one status comment on the issue, found by its first line `<!-- magent:status task=<id> -->` and its author, the account the connector writes as (the token's user from `GET /user`, or the App's bot), edited in place: the task's link (`BOARD_PUBLIC_URL/tasks/<id>`), its state, and a table of its children and their states. Child titles are escaped so they cannot break the table or mention anyone;
- sets one `magent:<state>` label (`magent:queued`, `magent:in_progress`, `magent:awaiting_approval`, `magent:done`, `magent:cancelled`...) and removes any other `magent:` label. Once the run is done, the state follows its children: awaiting approval if any waits for a person, in progress while any is open, done when all are;
- closes the issue when every `sign-off` child was approved with `decision: ship`. A `hold` leaves it open and says so.

It reads the board only (`GET /tasks`, and a done sign-off's `GET /tasks/{id}/events` for its decision). The label and the close come before the comment, so a crash in between redoes them on the next pass; once the comment is as wanted the issue is left alone, so a person who reopens it or changes the label is not overruled until the task moves again. The connector remembers what it last wrote to each issue and makes no GitHub call while nothing moves, so a status comment or label deleted by hand comes back at the next state change or restart.

An intake label may not start with `magent:`: those are the write-back's, and the connector leaves such a policy label out.

Every action is safe to repeat: the create's idempotency key, an update or cancel only when the task differs from the issue, and a comment only if no comment with the same `[github-intake ...]` marker is on the task yet.

## Setting it up

1. Give the connector a way in, one of:
   - **A fine-grained personal access token** (the simplest): Settings, Developer settings, Fine-grained tokens, limited to this repository, with **Issues: read and write** (and Metadata: read, added automatically). Its writes appear under your account; the connector tells them apart by their markers, so your own label changes still count.
   - **A GitHub App** with **Issues: read and write**, installed on the repository only, and its private key. Its writes appear as `<app slug>[bot]`, and every event that account sends is skipped.
2. Register the connector on the board with the admin token, and keep the token it prints:

   ```sh
   board worker register --id github --kind connector --owner gautier
   ```

3. Build and run it (Node 22.12 or later):

   ```sh
   cd connectors/github-intake
   npm ci && npm run build
   export BOARD_URL=http://127.0.0.1:7700 BOARD_TOKEN=<the connector's token>
   export GITHUB_REPO=AsoSunag/MAgent GITHUB_TOKEN=<the fine-grained token>
   npm start               # polls every 180 s, writes back every 30 s; --once does both once and exits
   ```

4. For the webhook, pick a secret (`openssl rand -hex 32`), start the connector with it, and forward deliveries to it. On a laptop, `gh webhook forward` creates the repository webhook and relays it to localhost:

   ```sh
   export WEBHOOK_SECRET=<the secret> WEBHOOK_PORT=8787
   npm start
   gh extension install cli/gh-webhook   # once
   gh webhook forward --repo=AsoSunag/MAgent --events=issues,issue_comment \
     --url=http://127.0.0.1:8787/github/webhook --secret=<the secret>
   ```

   On a host with a public URL, add the webhook in the repository's Settings, Webhooks instead: payload URL `https://<host>/github/webhook`, content type `application/json`, the same secret, and the **Issues** and **Issue comments** events.

| Variable | |
|---|---|
| `BOARD_URL`, `BOARD_TOKEN` | the board, and the connector's token (required) |
| `BOARD_PUBLIC_URL` | the base of task links in status comments, default `BOARD_URL` |
| `GITHUB_REPO` | `owner/repo` (required) |
| `GITHUB_TOKEN` | a fine-grained token for the repository; or the App's settings below, not both |
| `GITHUB_APP_ID` | the App's id |
| `GITHUB_APP_PRIVATE_KEY` or `GITHUB_APP_PRIVATE_KEY_FILE` | the App's PEM key; `\n` in a one-line value is read as a newline |
| `GITHUB_INSTALLATION_ID` | default: looked up from the repository |
| `GITHUB_BOT_LOGIN` | the App's account, default `<app slug>[bot]`, from `GET /app`; not with a token |
| `GITHUB_API_URL` | default `https://api.github.com` |
| `INTAKE_STATE` | the poll cursor's file, default `.github-intake-state.json` |
| `WEBHOOK_PORT`, `WEBHOOK_HOST` | serve the webhook on this port and address (default `127.0.0.1`); no port, no webhook |
| `WEBHOOK_SECRET` or `WEBHOOK_SECRET_FILE` | the webhook's secret, at least 16 characters (required with a port) |
| `WEBHOOK_DELIVERIES` | the delivery ids' file, default `.github-intake-deliveries.json` |

The cursor is the newest `updated_at` handled, saved after each issue. With no cursor the first poll reads every issue. If the board cannot be reached the poll stops where it was and the next one retries.

## Tests

```sh
cargo build -p magent-cli      # the tests start a real board serve
npm ci && npx tsc --noEmit && npx eslint . && npx vitest run
```

`test/intake.test.ts` runs the poller, the webhook and the write-back against a real board and a fake repository (`test/fake-github.ts`), with webhook payloads in GitHub's shape under `test/payloads`, signed as GitHub signs them. `test/webhook.test.ts` covers the signature check, the HTTP server and the delivery ids. `test/live.test.ts` polls the real repository once with your token or App settings, only with `MAGENT_LIVE=1`; it reads issues, writes to a throwaway board and does not write back.
