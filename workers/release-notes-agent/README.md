# release-notes-agent

MAgent's reference worker, in TypeScript. By default it claims `release-notes.draft` tasks from the board, drafts the notes for the task's git range with the [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk), and submits them for a person to approve or reject. With `--role` it works the other steps of the release-notes pipeline (week 3, D11): the planner, the PR summariser and the translator; and since week 6 it suggests a type for a plan step (`classify-task`). It talks to the board over HTTP only: no database, no shared files.

## The demo roles

A `release-notes.run` is a pipeline: the board turns its result, a plan, into children, and each child waits for its deps. Each role is its own registered worker, with its own token and version, so the board's metrics count each one apart.

| Role (`--role`) | Claims | Rung | Does | Model | Version |
|---|---|---|---|---|---|
| `planner` | `release-notes.run` | L4 | Lists the PRs merged in the range (`git log --merges --first-parent`, GitHub's `Merge pull request #N` commits) and returns the plan: one `summarise-pr` per PR, a `release-notes.draft` in French that deps on every summary, one `translate` per language that deps on the draft, and a `sign-off` that deps on every translation. Ignores the run's untrusted `description` | none: code | the package version |
| `summariser` | `summarise-pr` | L4 | Reads the PR's merge message, commit subjects and diffstat from git itself, and asks the model, which has no tools, for one or two sentences. Returns `{summary, pr, title}` | `SUMMARY_MODEL`, default `claude-haiku-5-5` | package version `+` model `.` prompt hash |
| `drafter` (default) | `release-notes.draft` | L2 | In a run, builds the notes from the summaries the claim's `dep_results` carry, in the task's `language` (French in the demo). On its own, with no deps, reads the range's history itself as in week 2. Same read-only tools either way | `RELEASE_NOTES_MODEL`, default `claude-opus-5-5` | same form |
| `translator` | `translate` | L3 | Translates the draft from its dep's result into the task's `language`; the model has no tools. Most results apply on submit; the type's first result, then one in every `review.sample_every`, waits for a person | `TRANSLATION_MODEL`, default the drafter's | same form |
| `classifier` | `classify-task` | L2 | Asks the model, which has no tools, which of the task's `candidates` a plan step (`title`, `description`) is, with a confidence from 0 to 1. Returns `{type, suggested, confidence, threshold, reason}`: `type` is the suggestion, or `chore` when the confidence is below the threshold or the suggestion names no candidate. Not part of a release-notes run: the MCP server's `create_plan` asks it about each step of a plan | `CLASSIFY_MODEL`, default `claude-haiku-5-5` | same form |
| `plan` | `plan` | L4 | Returns a plan made with Claude, as the user confirmed it in `create_plan`, as the run's plan: one `plan.step` per step, with its deps, its description, the plan's goal and the type `classify-task` suggested. Reads none of the text | none: code | the package version |

The `sign-off` (L0) is a person's: they claim it with their `human` worker record and submit `{"decision": "ship"}`; since nobody approves their own result, the admin token approves it (an admin may approve their own work).

Register one worker per role with the admin token (the draft's policy lets only `release-notes-agent` claim it):

```sh
board worker register --id release-notes-planner    --kind agent --owner gautier --can release-notes.run
board worker register --id pr-summariser            --kind agent --owner gautier --can summarise-pr
board worker register --id release-notes-agent      --kind agent --owner gautier --can release-notes.draft
board worker register --id release-notes-translator --kind agent --owner gautier --can translate
board worker register --id gautier --kind human --owner gautier --can sign-off
```

Then run each with its own token, from the repository the notes are about (or with `--repo`):

```sh
BOARD_TOKEN=<planner token>    node dist/main.js --role planner
BOARD_TOKEN=<summariser token> node dist/main.js --role summariser
BOARD_TOKEN=<drafter token>    node dist/main.js --role drafter
BOARD_TOKEN=<translator token> node dist/main.js --role translator

BOARD_TOKEN=<gautier's token> board task create --type release-notes.run \
  --title "Release notes for v0.2" --input range=v0.1..v0.2 --input-json 'languages=["en"]'
```

## Scoring classify-task

`eval/classify-steps.json` holds 20 steps from the MAgent week 1 to 6 plans, each labelled by hand with the type it should become: 11 chores, and 9 steps of the release-notes pipeline's types, with two chores that name a release to catch a classifier that matches on words. Score the classifier against them, after the threshold's fallback:

```sh
npm run eval:classify                          # with Claude; prints a table and "N of 20 right"
MAGENT_FAKE_MODELS=1 npm run eval:classify     # the keyword fakes: no model, no cost
npm run eval:classify -- --min-accuracy 0.8    # exits 1 below 80%
```

`CLASSIFY_MODEL` and `MAGENT_CLASSIFY_THRESHOLD` work as for the worker. The report counts the steps that fell back to `chore` and, apart, those put in a wrong type other than `chore`: the costly mistake, since a chore waits for a person anyway.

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
| `--role` | `drafter` | `planner`, `summariser`, `drafter`, `translator` or `classifier` |
| `RELEASE_NOTES_MODEL` | `claude-opus-5-5` | the Claude model that drafts |
| `SUMMARY_MODEL` | `claude-haiku-5-5` | the summariser's model |
| `TRANSLATION_MODEL` | the drafter's | the translator's model |
| `CLASSIFY_MODEL` | `claude-haiku-5-5` | the classifier's model |
| `MAGENT_CLASSIFY_THRESHOLD` | 0.7 | below this confidence, a plan step stays a `chore` |
| `RELEASE_NOTES_REPO`, `--repo` | the current directory | the git repository to read |
| `MAGENT_FAKE_MODELS` | off | `1`: every role answers with the fakes in `src/fakes.ts` instead of Claude and reports `<version>+fake`; for CI and a Quickstart with no API key |
| `--poll-ms` | 5000 | wait between claims when nothing is queued |
| `--once` | off | work one task (or find none) and exit |

The model needs Claude credentials the Agent SDK can use: `ANTHROPIC_API_KEY`, or a signed-in Claude Code. With `MAGENT_FAKE_MODELS=1` no model is called and none is needed.

## Tracing

With `OTEL_EXPORTER_OTLP_ENDPOINT` set, each claim's work is an `invoke_agent release-notes-agent/<role>` span in the run's trace, below the board's claim span, and the submit carries it, so the board's submit span is its child. It holds the task's id and type, the lease, the worker's version, the model and how the work ended, never a prompt, a title or a result. Unset, nothing is recorded. See [Tracing](../../docs/tracing.md).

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

`test/e2e.test.ts` starts a real `board serve` on a temp database with a 2-second lease and a fake drafter (`ts_worker_drafts_and_submits`, `ts_worker_stops_when_cancelled`, and the reject, failure and stop paths). `test/demo.test.ts` (`demo_run_reaches_done_with_fakes`) serves every policy in `policies/`, builds a throwaway repo with two PR merges, creates a run from the CLI and drives the four roles with fakes: the L4 plan and summaries apply on submit, the L2 draft gets every summary in `dep_results` and is approved, the first L3 translation is sampled and approved, and a person signs off with the admin token approving; every task in the tree ends `done`, each result carrying its own worker and version. `test/live.test.ts` drafts real notes for this repository's own history, and summarises a real PR and translates a short French text, with real models; it is skipped unless `MAGENT_LIVE=1`, costs money, and never runs in CI.
