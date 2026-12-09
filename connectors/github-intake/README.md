# GitHub intake

Turns labelled GitHub issues into MAgent tasks (week 3, D10). It reads the issues of one repository as a GitHub App and talks to the board only through the task API with a `connector` token: it may create, update, cancel and comment, nothing else.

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
| The issue was opened by the App's bot account | nothing |
| The issue has two intake labels | treated as no intake label |

The title is the issue's title. The inputs come from the issue's text, which is untrusted:

- Issue form fields (`### Range` then the answer becomes `range`) and the keys of the first fenced `yaml` block, kept only when the type's `input_schema` declares the key. A YAML key wins over a form field. Form answers are turned into the schema's type (`en, de` into `["en", "de"]` for an array).
- The whole body as `inputs.description`, if the schema declares it.

So a body can never set the task type, its autonomy or any key the schema does not list, and the board checks what remains against the schema. An issue whose inputs the board refuses (no `range`, say) is logged and left; editing the issue retries it.

Before a cancel the intake reads the task again, and a 409 on an update or cancel makes it read the task and decide once more, so a task a worker claimed since the poll's snapshot gets a comment rather than a cancel or a dropped edit. A cancel takes no expected version, so a claim landing in the few milliseconds between that read and the cancel can still be cancelled.

Every action is safe to repeat: the create's idempotency key, an update or cancel only when the task differs from the issue, and a comment only if no comment with the same `[github-intake ...]` marker is on the task yet.

## Setting it up

1. Create a GitHub App with **Issues: read** permission (Day 5's write-back needs read and write), install it on the repository only, and download a private key.
2. Register the connector on the board with the admin token, and keep the token it prints:

   ```sh
   board worker register --id github --kind connector --owner gautier
   ```

3. Build and run it (Node 22.12 or later):

   ```sh
   cd connectors/github-intake
   npm ci && npm run build
   export BOARD_URL=http://127.0.0.1:7700 BOARD_TOKEN=<the connector's token>
   export GITHUB_REPO=AsoSunag/MAgent GITHUB_APP_ID=<app id> GITHUB_APP_PRIVATE_KEY_FILE=<key.pem>
   npm start               # polls every 180 s; --once polls once and exits
   ```

| Variable | |
|---|---|
| `BOARD_URL`, `BOARD_TOKEN` | the board, and the connector's token (required) |
| `GITHUB_REPO` | `owner/repo` (required) |
| `GITHUB_APP_ID` | the App's id (required) |
| `GITHUB_APP_PRIVATE_KEY` or `GITHUB_APP_PRIVATE_KEY_FILE` | the App's PEM key; `\n` in a one-line value is read as a newline (required) |
| `GITHUB_INSTALLATION_ID` | default: looked up from the repository |
| `GITHUB_API_URL` | default `https://api.github.com` |
| `GITHUB_BOT_LOGIN` | default `<app slug>[bot]`, from `GET /app` |
| `INTAKE_STATE` | the poll cursor's file, default `.github-intake-state.json` |

The cursor is the newest `updated_at` handled, saved after each issue. With no cursor the first poll reads every issue. If the board cannot be reached the poll stops where it was and the next one retries.

## Tests

```sh
cargo build -p magent-cli      # the tests start a real board serve
npm ci && npx tsc --noEmit && npx eslint . && npx vitest run
```

`test/intake.test.ts` runs the poller against a real board and a fake repository (`test/fake-github.ts`). `test/live.test.ts` polls the real repository once with the App's settings, only with `MAGENT_LIVE=1`; it reads issues and writes to a throwaway board.
