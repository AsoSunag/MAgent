# The web UI

`board serve` serves a web UI at `/ui`, from the same port as the API (week 6, design decision 13). People sign in with their own worker's token, then work their inbox, create tasks, approve or reject results, follow runs, manage task types and their rungs on the autonomy ladder, and see the workers. The UI is only a client of the board's HTTP API: the approval gate and the policy checks stay in the board, so the UI can do nothing the CLI could not.

![The web UI: the inbox, a draft rejected with feedback, its resubmission approved from the diff, the run reaching done and its trace in Jaeger](web-ui.gif)

## Open it with Docker Compose

The commands are the same in Windows PowerShell 5.1 and in sh.

1. Start the board, if it is not running yet:

   ```sh
   docker compose up -d --wait
   ```

   Compose publishes the board on this machine's loopback only, at <http://127.0.0.1:7700>. Set `MAGENT_BOARD_PORT` in `.env` if port 7700 is taken.

2. Register yourself as a person. Only a `human` worker's token signs in: the admin token, an agent's, a copilot's and a connector's are refused. Replace `me` with your name if you like:

   ```sh
   docker compose exec board sh -c 'board worker register --token $(cat /var/lib/magent/admin.token) --id me --kind human --owner me --can chore'
   ```

   It prints your token once, on the line `token (shown once, keep it safe): mgt_...`. Don't use the id `gautier` next to the demo: the demo signs off as that person and rotates its token at every start, which ends any web UI session opened with it.

3. Open <http://127.0.0.1:7700/ui> and paste the token. The board swaps it for a session cookie that page script cannot read, and the page does not keep the token. The session lasts 12 hours, or until you sign out.

To manage task types and rungs, and to invite, rotate or disable workers from the UI, you must be an **admin person**. Name yourself, by the owner your human worker acts as, in a file named `.env` at the root of the clone, then restart the board:

```
MAGENT_ADMINS=me
```

```sh
docker compose up -d --wait
```

Several people are comma-separated: `MAGENT_ADMINS=me,alex`.

## Open it without Compose

```sh
cd web && npm ci && npm run build && cd ..   # the page, embedded in the binary at build time
cargo run -p magent-cli -- serve --admin me    # http://127.0.0.1:7700/ui
```

```powershell
Set-Location web; npm.cmd ci; npm.cmd run build; Set-Location ..
cargo run -p magent-cli -- serve --admin me
```

Then register your human worker with the admin token the first start printed: `board worker register --token <admin token> --id me --kind human --owner me --can chore`. A board built without `web/dist` answers `/ui` with a page that says so; the API works as before.

## What it shows

- **Inbox.** What you may do next: results waiting for your review, and the queued tasks you may claim. A result you submitted, yourself or through your copilot, shows without buttons, because someone else approves it.
- **Tasks.** Every task, filtered by state and type, with a title search. *New task* offers the types you may create, with a form built from each type's input schema. A double click creates one task.
- **Task.** The inputs, the latest result and the full history, refusals included. Approve, or reject with feedback. A resubmitted result opens on a line diff against the submission before it. Issue bodies, comments and results show as plain text, never as markup.
- **Copilot.** On a queued task you may claim, *Claim a worker as copilot* holds the task for you until an agent whose labels meet its requirements takes the request, and says where it stands: how many requests are ahead of yours, the limit holding a pool back, or that nothing can take it, with *Cancel request*. Once one has, you chat with it on the task page; it proposes a result, and *Submit this result* submits it as yours, with the chat attached as the transcript, so another person approves it. *Hand back to the queue* ends the session. A worker that hears nothing from you for its idle time asks once, then hands the task back.
- **Runs.** Every task with children, as a tree, with each step's state and how many are done.
- **Ladder.** Each task type's rung beside its approval and rework rates, per worker version. An admin person moves a type to another rung, with a reason, and creates a type from the chore template with *New type*. *Recent changes* lists every rung change and new type, made in the UI, at the CLI or through Claude.
- **Workers.** Every worker with its kind, owner, where it runs, its version and when it was last seen, and its current and past tasks. An admin person invites a worker, which shows the one-time `board worker join` command, rotates its token or disables it; disabling puts its claims back in the queue.

Light or dark follows the system setting.

## Task types and rungs

A task type is a policy: who may create it, who may claim it, who approves its results, its input and output schemas, and its rung on the autonomy ladder. Since v1.2.0 the board keeps policies as events (design decision 16): the YAML files in `policies/` seed a new board, and from then on the event log is the policy, so a running board picks up a new type or a rung change at once. `board policy export` writes the current set back to YAML for git.

Only admin people change them, in one of three ways, each recorded with who made it, the channel, the reason and the type's rates at that moment:

- **The web UI:** the Ladder's rungs and *New type*.
- **The CLI:** `board policy create <type> --reason "..."` and `board policy rung <type> <rung> --reason "..."`, with your human worker's token.
- **Claude:** the MCP tools `create_task_type` and `set_rung` act as you, through your copilot, and show the change for you to confirm in the session before anything is sent.

A new type starts from the chore template: people create it, a person or their copilot claims it, and another person approves its results. A type above L2 applies results without a person, so it needs an output schema. No agent ever changes a rung: agent and connector tokens get 403 on the policy routes, and nothing raises a rung automatically, however good the rates.

## Traces

When the board records traces ([tracing.md](tracing.md)) and knows where to view them, a task page links to its run's trace: *Trace ↗* in the task's header opens it in Jaeger. Under Compose, `docker compose --profile otel up -d` turns both on. Without Compose, start the board with `--trace-ui http://127.0.0.1:16686` (or `BOARD_TRACE_UI`), the address of your Jaeger UI; the link opens `<that address>/trace/<trace id>`.

## Security

- Only people sign in, and only with a live token of an active `human` worker. Unknown tokens count against the rate limit for guessed tokens: after five in a minute from one address, that address gets 429 until the oldest leaves the minute. Loopback is exempt, but under Compose the board sees the browser and CLI on this machine as Docker's gateway address, not loopback, so five mistyped tokens lock them all out for up to a minute.
- The session is an `HttpOnly`, `SameSite=Strict` cookie, marked `Secure` behind a TLS proxy. Every write also sends a CSRF token.
- The page runs under a strict Content Security Policy: no inline script or style, and nothing loaded from another origin.
- Rotating your token or disabling your worker ends your sessions.

The board is meant for one machine or a LAN. To reach it from other machines, put it behind TLS as [remote-workers.md](remote-workers.md) shows; OAuth and SSO for people come later.
