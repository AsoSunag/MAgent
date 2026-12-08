# release-notes-agent

MAgent's reference worker, in TypeScript. It claims `release-notes.draft` tasks from the board, drafts the notes for the task's git range with the [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk), and submits them for a person to approve or reject. It talks to the board over HTTP only: no database, no shared files.

## Running it

Node 22 or later. From this folder:

```sh
npm ci
npm run build
```

Register the worker with the admin token (the policy lets only `release-notes-agent` claim the type) and run it in the repository the notes are about:

```sh
board worker register --id release-notes-agent --kind agent --owner gautier --can release-notes.draft
export BOARD_URL=http://127.0.0.1:7700
export BOARD_TOKEN=<the token register printed>
node dist/main.js --repo /path/to/repo      # or run it from the repo, or set RELEASE_NOTES_REPO
```

| Setting | Default | Does |
|---|---|---|
| `BOARD_URL` | required | the board's base URL |
| `BOARD_TOKEN` | required | this worker's token |
| `RELEASE_NOTES_MODEL` | `claude-opus-5-5` | the Claude model that drafts |
| `RELEASE_NOTES_REPO`, `--repo` | the current directory | the git repository to read |
| `--poll-ms` | 5000 | wait between claims when nothing is queued |
| `--once` | off | work one task (or find none) and exit |

The model needs Claude credentials the Agent SDK can use: `ANTHROPIC_API_KEY`, or a signed-in Claude Code.

## What it does

1. Claims the next queued `release-notes.draft` (`POST /tasks/claim`), reporting its version.
2. Heartbeats at once (which starts the task) and then every third of the lease the board granted.
3. Drafts the notes: one `query()` in the repository, with the Read, Grep, Glob and Bash tools only, no settings, hooks or MCP servers from disk, and a permission gate (`readOnly` in `src/claude-drafter.ts`) that lets Bash run single read-only git commands (`git log`, `show`, `diff`, `shortlog`, `tag --list`, ...) and refuses everything else. A rejected task comes back with the reviewer's feedback, which goes into the prompt.
4. Submits `{"markdown": "..."}`; the task waits in `awaiting_approval` for a person.

If the board takes the lease back (the task was cancelled: 410 `lease_cancelled`; or the lease expired), the next heartbeat's refusal aborts the model run through its `AbortController`, nothing is submitted, and the worker goes back to polling. If drafting fails, it releases the task and waits longer before each retry. Ctrl-C stops the run and releases the task.

## Tests

```sh
cargo build -p magent-cli   # from the repo root: the e2e tests start target/debug/board
npx tsc --noEmit && npx eslint . && npx vitest run
```

`test/e2e.test.ts` starts a real `board serve` on a temp database with a 2-second lease and a fake drafter (`ts_worker_drafts_and_submits`, `ts_worker_stops_when_cancelled`, and the reject, failure and stop paths). `test/live.test.ts` drafts real notes for this repository's own history with a real model; it is skipped unless `MAGENT_LIVE=1`, costs money, and never runs in CI.
