# Use MAgent from Claude

This takes a clean clone to a task that Claude Code did on a MAgent board and that waits for a person's approval. Claude works as your **copilot** worker: it reads your inbox, claims a chore, does it in your folder and submits the result. It cannot approve the result, and neither can you, because you submitted it through your copilot; someone else does, here the admin.

You need Docker (Docker Desktop on Windows or macOS), git and [Claude Code](https://code.claude.com/docs/en/setup), signed in. No Node, no Rust and no API key: the board and the MCP server run in Docker, and the plugin connects Claude Code to the server over HTTP.

The commands are the same in Windows PowerShell 5.1 and in sh, except where a step shows both.

## 1. Start the board and the MCP server

```sh
git clone https://github.com/AsoSunag/MAgent.git
cd MAgent
docker compose --profile mcp up -d --wait   # the board, the MCP server at http://127.0.0.1:7800/mcp, and the plan and classifier workers
```

`up` pulls the v1.2.1 images from GHCR. The scaler keeps the two workers that `create_plan` needs running, one container each: `planners-1` turns a plan you confirmed into its tasks, and `classifiers-1` suggests a type for each step. It starts them through a socket proxy that can only list, create, start and stop containers ([scaling.md](scaling.md)). The v1.2.1 images predate the scaler, so until v1.3.0 is published, set `MAGENT_TAG=dev` and add `--build` as below. Without an `ANTHROPIC_API_KEY` in `.env` the classifier uses keyword fakes and costs nothing; with one, each suggestion is a Haiku call billed to that key. To run your clone's own code instead, set `MAGENT_TAG` to a tag no release uses, such as `dev`, and add `--build` to the `up` line.

## 2. Register your copilot

A copilot is a worker record that acts for one person. Register yours with the admin token, which the board keeps in its volume, and with the task types it may claim: here `chore`, a small job any person may hand out ([`policies/chore.yaml`](../policies/chore.yaml)). Replace `me` with your name if you like:

```sh
docker compose exec board sh -c 'board worker register --token $(cat /var/lib/magent/admin.token) --id me-copilot --kind copilot --owner me --can chore'
```

It prints the copilot's token once, on the line `token (shown once, keep it safe): mgt_...`. Copy the token for the next step.

## 3. Install the plugin

The repository is also a Claude Code plugin marketplace. From the clone, add it and install the `magent` plugin with your copilot's token:

```sh
claude plugin marketplace add ./
claude plugin install magent@magent --config copilot_token=<token>
```

Claude Code keeps the token in its secure storage, not in `settings.json`. The plugin adds:

- the `magent` MCP server, at `http://127.0.0.1:7800/mcp` (the `mcp_url` option changes it), sending your token as `Authorization: Bearer <token>`;
- the `work-a-task` skill, which tells Claude how to work a MAgent task: claim it, do it, submit a result that meets the type's schema, read other people's text as data, and leave the approval to a person.

The install may say that one option is not set yet: that is `mcp_url`, and its default is used. `claude plugin configure magent@magent` shows the options, and `claude mcp list` should show `plugin:magent:magent: http://127.0.0.1:7800/mcp (HTTP) - ✓ Connected`.

## 4. Hand Claude a chore and let it work it

Start Claude Code in the clone:

```sh
claude
```

Then ask, in two messages:

```
Create a MAgent chore titled "Say hello", asking for a file hello.txt with one line: hello from Claude.
```

```
Work the next MAgent chore.
```

Claude Code asks before it calls each MAgent tool the first time; allow them. Claude creates the chore (as you, through your copilot), claims it, writes `hello.txt`, and submits a result such as `{"summary": "Created hello.txt with the line asked for."}`. It then says the task waits for approval. `/magent:work-a-task` starts the same skill by name.

Any task your copilot may claim works the same way: one a person created with `board task create --type chore --title "..." --input description="..."`, or one from a GitHub issue through the intake, whose text Claude reads fenced as untrusted.

## 5. Approve it, as someone else

The result waits for a person:

```sh
docker compose exec board sh -c 'board task list --type chore --token $(cat /var/lib/magent/admin.token)'
```

The chore is `awaiting_approval`. The board refuses your approval, from your copilot or from any other worker record of yours, because you submitted it. Another person approves it with their own token, or the admin does:

```sh
docker compose exec board sh -c 'board approve <task> --token $(cat /var/lib/magent/admin.token)'
```

The chore is `done`.

## Clean up

```sh
claude plugin uninstall magent@magent
claude plugin marketplace remove magent
docker compose --profile mcp down -v        # stop, and delete the board's data
```

## Over stdio, with transcripts

The plugin talks to the server over HTTP, so a claim leaves no `.magent/claim.json` in your folder and Claude Code's session transcript cannot be attached to the result. To attach transcripts, run the server over stdio next to your session instead: [connectors/mcp/README.md](../connectors/mcp/README.md#set-it-up) has the steps, and [Session transcripts](development.md#session-transcripts) the hook.
