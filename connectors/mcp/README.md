# MCP server

Lets Claude Code and Claude Desktop work a MAgent board through the [Model Context Protocol](https://modelcontextprotocol.io) (week 5). Claude acts as your **copilot** worker: it sees and does what the board lets that worker see and do, and it can never approve a result. Like the GitHub intake, the server is only a client of the board's HTTP API, so the board's rules apply to it unchanged ([design decision 12](../../docs/design-decisions.md#12-claude-works-the-board-as-a-persons-copilot)).

Day 1 has the read tools over stdio. Claim, submit, create and comment come on day 2, and Streamable HTTP on day 4.

## Tools

| Tool | Board route | What it returns |
|---|---|---|
| `inbox` | `GET /inbox` | The queued tasks your copilot may claim, newest first, and the results awaiting review (always empty for a copilot: you review them yourself) |
| `list_tasks` | `GET /tasks` | Summaries (id, type, title, state, parent), newest first, filtered by `state` and `type`, paged with `offset` and `limit` (50 by default, 200 at most) |
| `get_task` | `GET /tasks/{id}`, `/events` | One task in full; with `events: true`, its newest `events_limit` events (50 by default) |
| `task_types` | `GET /policies` | Each type's autonomy rung and input schema |
| `run_tree` | `GET /tasks/{id}`, `GET /tasks` | The pipeline run a task belongs to, with every child under it |

All of them are marked read-only. A refusal comes back as a tool error that names the board's `rule` and `reason`, with a hint for 401, 403, 404 and a board that does not answer.

The server checks on its first call that `BOARD_TOKEN` belongs to a `copilot` worker and refuses every tool otherwise: an admin, agent, human or connector token would let Claude act as something other than your assistant.

## Set it up

1. Register a copilot worker for yourself, with the task types it may claim, and keep the token it prints:

   ```sh
   board worker register --id gautier-copilot --kind copilot --owner gautier --can chore
   ```

2. Build the server:

   ```sh
   cd connectors/mcp
   npm ci
   npm run build
   ```

3. Add it to Claude Code, from the repository root (PowerShell 5.1 takes the same line, with your own path):

   ```sh
   claude mcp add magent --env BOARD_URL=http://127.0.0.1:7700 --env BOARD_TOKEN=<token> -- node connectors/mcp/dist/main.js
   ```

   In Claude Desktop, add it to `claude_desktop_config.json`:

   ```json
   {
     "mcpServers": {
       "magent": {
         "command": "node",
         "args": ["/path/to/MAgent/connectors/mcp/dist/main.js"],
         "env": { "BOARD_URL": "http://127.0.0.1:7700", "BOARD_TOKEN": "<token>" }
       }
     }
   }
   ```

Then ask Claude "What's in my MAgent inbox?" or "Explain task 01K...".

The server speaks MCP on stdout and logs to stderr only. `node dist/main.js --help` prints its options.

## Tests

```sh
cargo build -p magent-cli   # the tests start a real board serve
npx tsc --noEmit && npx eslint . && npx vitest run
```

`test/tools.test.ts` drives each tool over an in-memory MCP connection against a real `board serve`. `test/stdio.test.ts` builds the server and runs it as Claude Code does, over stdio.
