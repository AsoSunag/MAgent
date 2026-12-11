# GitHub intake

Turns labelled GitHub issues into MAgent tasks and writes each task's status back to its issue (week 3, D10). It reads and writes the issues of one repository as a GitHub App (or, for a board one person runs, with a fine-grained token), and talks to the board only through the task API with a `connector` token: it may create, update, cancel and comment, nothing else.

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

- keeps one status comment on the issue, found by its first line `<!-- magent:status task=<id> -->` and its author, the account the connector writes as (the token's user from `GET /user`, or the App's bot), edited in place: the task's id, linked to `BOARD_PUBLIC_URL/tasks/<id>` only when `BOARD_PUBLIC_URL` is set to an address other people can open (with none, or a loopback one such as `http://127.0.0.1:7700`, the comment names the id with no link, since a loopback link would open on the reader's own machine), its state, and a table of its children and their states. Child titles are escaped so they cannot break the table or mention anyone;
- sets one `magent:<state>` label (`magent:queued`, `magent:in_progress`, `magent:awaiting_approval`, `magent:done`, `magent:cancelled`...) and removes any other `magent:` label. Once the run is done, the state follows its children: awaiting approval if any waits for a person, in progress while any is open, done when all are;
- closes the issue when every `sign-off` child was approved with `decision: ship`. A `hold` leaves it open and says so.

It reads the board only (`GET /tasks`, and a done sign-off's `GET /tasks/{id}/events` for its decision). The label and the close come before the comment, so a crash in between redoes them on the next pass; once the comment is as wanted the issue is left alone, so a person who reopens it or changes the label is not overruled until the task moves again. The connector remembers what it last wrote to each issue and makes no GitHub call while nothing moves, so a status comment or label deleted by hand comes back at the next state change or restart.

An intake label may not start with `magent:`: those are the write-back's, and the connector leaves such a policy label out.

Every action is safe to repeat: the create's idempotency key, an update or cancel only when the task differs from the issue, and a comment only if no comment with the same `[github-intake ...]` marker is on the task yet.

## Which sign-in

| | GitHub App | Fine-grained token |
|---|---|---|
| Use it for | any board other people use or see | a board one person runs for themselves |
| Writes appear as | `<app slug>[bot]` | the token's owner |
| Its own events | skipped by account: every event the bot sends | told apart by their markers, so the owner's own label changes still count |
| Expires | no; the key is revoked on the App's page | at the date set on the token |
| Settings | `GITHUB_APP_ID`, `GITHUB_APP_PRIVATE_KEY_FILE` | `GITHUB_TOKEN` |

Set one of the two, never both. On github.com every request asks for REST API version `2026-03-10` (`X-GitHub-Api-Version`), so GitHub's sunset of the 2022-11-28 default on 10 March 2028 does not touch the connector. A GitHub Enterprise Server keeps its own default unless `GITHUB_API_VERSION` says otherwise.

## Setting it up

1. Give the connector a way in, one of:
   - **A GitHub App**: see [Creating the GitHub App](#creating-the-github-app) below.
   - **A fine-grained personal access token**: Settings, Developer settings, Fine-grained tokens, limited to this repository, with **Issues: read and write** (and Metadata: read, added automatically).
2. Register the connector on the board with the admin token, and keep the token it prints:

   ```sh
   board worker register --id github --kind connector --owner gautier
   ```

3. Build and run it (Node 22.15 or later):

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
| `BOARD_PUBLIC_URL` | the base of task links in status comments, http(s) with no user name, password, query or fragment; unset, or a loopback address, the comments carry the task id and no link |
| `GITHUB_REPO` | `owner/repo` (required) |
| `GITHUB_TOKEN` | a fine-grained token for the repository; or the App's settings below, not both |
| `GITHUB_APP_ID` | the App's id |
| `GITHUB_APP_PRIVATE_KEY` or `GITHUB_APP_PRIVATE_KEY_FILE` | the App's PEM key; `\n` in a one-line value is read as a newline |
| `GITHUB_INSTALLATION_ID` | default: looked up from the repository |
| `GITHUB_BOT_LOGIN` | the App's account, default `<app slug>[bot]`, from `GET /app`; not with a token |
| `GITHUB_API_URL` | default `https://api.github.com` |
| `GITHUB_API_VERSION` | the REST API version every request asks for: default `2026-03-10` on github.com and GitHub Enterprise Cloud (`api.<subdomain>.ghe.com`); with another `GITHUB_API_URL` (GitHub Enterprise Server, which refuses a version it does not know) none is sent unless this is set |
| `INTAKE_STATE` | the poll cursor's file, default `.github-intake-state.json` |
| `WEBHOOK_PORT`, `WEBHOOK_HOST` | serve the webhook on this port and address (default `127.0.0.1`); no port, no webhook |
| `WEBHOOK_SECRET` or `WEBHOOK_SECRET_FILE` | the webhook's secret, at least 16 characters (required with a port) |
| `WEBHOOK_DELIVERIES` | the delivery ids' file, default `.github-intake-deliveries.json` |

`github-intake --check` signs in with these settings, prints the account it writes as and, for an App, the installation and its permissions, reads one page of issues and exits: 0 when all is well, 1 when the sign-in or the read fails or the App lacks **Issues: read and write**. It writes nothing and needs no board.

## Creating the GitHub App

About 15 minutes on github.com, then one check from a terminal. Commands are for Windows PowerShell 5.1, with `sh` after them.

1. **Create it.** Open [New GitHub App](https://github.com/settings/apps/new) (Settings, Developer settings, GitHub Apps, New GitHub App) and fill in:
   - **GitHub App name**: a name nobody has taken, such as `magent-intake-<you>`. Its slug becomes the bot account, `<slug>[bot]`.
   - **Homepage URL**: the repository's URL.
   - **Webhook**: clear **Active**. An App's webhook goes to one fixed URL, which a laptop does not have; the poller, and `gh webhook forward` on the repository's own webhook, keep working as before.
   - **Permissions**, under Repository permissions: **Issues: Read and write**. **Metadata: Read-only** is added by itself. Nothing else.
   - **Where can this GitHub App be installed?**: **Only on this account**.

   Then **Create GitHub App**.
2. **Note its App ID**, shown at the top of the App's General page (a number).
3. **Make a private key.** On the same page, under Private keys, **Generate a private key**. The browser downloads a `.pem` file. Move it next to your env file and keep it out of the repository:

   ```powershell
   Move-Item "$HOME\Downloads\<app slug>.*.private-key.pem" "$HOME\.magent\github-app.pem"
   ```

   ```sh
   mv ~/Downloads/<app slug>.*.private-key.pem ~/.magent/github-app.pem && chmod 600 ~/.magent/github-app.pem
   ```

4. **Install it.** In the App's left menu, **Install App**, then **Install** next to your account, choose **Only select repositories**, pick the repository, and **Install**.
5. **Switch the env file** (`$HOME\.magent\github-intake.env`, opened with `notepad`): put `#` before the `GITHUB_TOKEN=` line and add

   ```text
   GITHUB_APP_ID=<the App ID>
   GITHUB_APP_PRIVATE_KEY_FILE=C:\Users\<you>\.magent\github-app.pem
   ```

   Use the full path: the intake reads a relative one from its own folder (the demo scripts read it from the env file's folder). Keep `GITHUB_REPO`, and the webhook settings if you forward deliveries.
6. **Check it**, from `connectors/github-intake` after `npm.cmd run build` (`npm run build`). Node reads the env file itself:

   ```powershell
   node --env-file="$HOME\.magent\github-intake.env" dist\main.js --check
   ```

   ```sh
   node --env-file="$HOME/.magent/github-intake.env" dist/main.js --check
   ```

   It should print `signed in as the GitHub App <id>, writing as <slug>[bot]`, the installation with `issues: write, metadata: read`, and `ok`. `Integration not found` means a wrong App ID, a 401 a key that is not this App's, and a 404 on `/repos/.../installation` an App not installed on the repository. `set GITHUB_TOKEN or GITHUB_APP_ID, not both` means a `GITHUB_TOKEN` is still set, in the file or in the terminal (`Remove-Item Env:GITHUB_TOKEN`, `unset GITHUB_TOKEN`), since Node lets the terminal's variables win over the file's. Once it says `ok`, revoke the fine-grained token on GitHub's Fine-grained tokens page if no other board uses it.

The cursor is the newest `updated_at` handled, saved after each issue. With no cursor the first poll reads every issue. If the board cannot be reached the poll stops where it was and the next one retries.

## Tests

```sh
cargo build -p magent-cli      # the tests start a real board serve
npm ci && npx tsc --noEmit && npx eslint . && npx vitest run
```

`test/intake.test.ts` runs the poller, the webhook and the write-back against a real board and a fake repository (`test/fake-github.ts`), with webhook payloads in GitHub's shape under `test/payloads`, signed as GitHub signs them. `test/webhook.test.ts` covers the signature check, the HTTP server and the delivery ids. `test/github.test.ts` runs the GitHub client against a fake API: the App's bot login, the API version on every request (the close included) and `--check`'s report. `test/live.test.ts` polls the real repository once with your token or App settings, only with `MAGENT_LIVE=1`; it reads issues, writes to a throwaway board and does not write back.
