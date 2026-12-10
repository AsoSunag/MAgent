// The MCP server: one McpServer per connection, with the board's read
// tools (week 5, day 1). Every tool goes through the board's HTTP API with
// the copilot token the server was started with, so the board's rules apply
// unchanged: the server adds no permission of its own (design decision 12).

import { McpServer } from "@modelcontextprotocol/server";
import { z } from "zod";

import { BoardError, type BoardClient } from "./board.js";
import { TaskState, type Task, type Worker } from "./schemas.js";

export const SERVER_NAME = "magent";
export const SERVER_VERSION = "0.1.0";

/** `list_tasks` answers at most this many tasks per call. */
export const MAX_PAGE = 200;
export const DEFAULT_PAGE = 50;
/** `get_task` answers at most this many of the newest events. */
export const MAX_EVENTS = 500;
export const DEFAULT_EVENTS = 50;
/** `run_tree` follows parents up at most this far. */
export const MAX_DEPTH = 32;

const INSTRUCTIONS = `MAgent is a task board shared by AI agents and people. You act as the
user's copilot worker: what you may see and do is what the board allows that
worker. Only people approve results, so there is no approve tool. Start with
\`inbox\` to see the tasks the user may claim and the results waiting for
review, \`get_task\` to read one, and \`task_types\` for what each type expects.`;

/** A tool's answer: the JSON as text, and as structured content. */
interface ToolResult {
  [key: string]: unknown;
  content: { type: "text"; text: string }[];
  structuredContent?: Record<string, unknown>;
  isError?: boolean;
}

function ok(value: Record<string, unknown>): ToolResult {
  return { content: [{ type: "text", text: JSON.stringify(value, null, 2) }], structuredContent: value };
}

/**
 * A refusal as a tool error Claude can act on: the board's rule and reason,
 * and what to do about the common ones.
 */
export function toolError(error: unknown): ToolResult {
  if (error instanceof BoardError) {
    const body: Record<string, unknown> = {
      error: { status: error.status, rule: error.rule, reason: error.reason },
    };
    const hint = hintFor(error);
    if (hint !== undefined) body.hint = hint;
    return { content: [{ type: "text", text: JSON.stringify(body, null, 2) }], isError: true };
  }
  if (error instanceof CopilotOnly) {
    return { content: [{ type: "text", text: error.message }], isError: true };
  }
  throw error;
}

function hintFor(error: BoardError): string | undefined {
  switch (error.status) {
    case 0:
      return "The board did not answer. Check that it is running at BOARD_URL, then try again.";
    case 401:
      return "The board does not know BOARD_TOKEN, or it was revoked. The user needs a new copilot token (board worker rotate-token <id>).";
    case 403:
      return "The board's policy refuses this for the user's copilot worker. Do not retry; tell the user.";
    case 404:
      return "No such task. Check the id with list_tasks or inbox.";
    default:
      if (error.rule === "unexpected_answer") {
        return "The board answered in a shape this server does not read: the board and magent-mcp versions may differ. Tell the user.";
      }
      return undefined;
  }
}

/** The server was started with a token that is not a copilot worker's. */
export class CopilotOnly extends Error {
  override readonly name = "CopilotOnly";
}

/** The fields Claude needs to pick a task from a list. */
export function summary(task: Task): Record<string, unknown> {
  return {
    id: task.id,
    task_type: task.task_type,
    title: task.title,
    state: task.state,
    parent: task.parent,
    ...(task.priority !== undefined ? { priority: task.priority } : {}),
    ...(task.holder ? { holder: task.holder } : {}),
  };
}

/** Newest first: task ids are monotonic ULIDs. */
function newestFirst(a: Task, b: Task): number {
  return a.id < b.id ? 1 : a.id > b.id ? -1 : 0;
}

interface TreeNode {
  id: string;
  task_type: string;
  title: string;
  state: string;
  deps: string[];
  children: TreeNode[];
}

/** The task `rootId` and everything under it, children in id order. */
export function buildTree(rootId: string, tasks: readonly Task[]): TreeNode | undefined {
  const byParent = new Map<string, Task[]>();
  const byId = new Map<string, Task>();
  for (const task of tasks) {
    byId.set(task.id, task);
    if (task.parent !== null) {
      const siblings = byParent.get(task.parent) ?? [];
      siblings.push(task);
      byParent.set(task.parent, siblings);
    }
  }
  const node = (task: Task, seen: Set<string>): TreeNode => {
    seen.add(task.id);
    const children = (byParent.get(task.id) ?? [])
      .filter((child) => !seen.has(child.id))
      .sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))
      .map((child) => node(child, seen));
    return {
      id: task.id,
      task_type: task.task_type,
      title: task.title,
      state: task.state,
      deps: task.deps ?? [],
      children,
    };
  };
  const root = byId.get(rootId);
  return root === undefined ? undefined : node(root, new Set());
}

const READ_ONLY = { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false };

/**
 * Checks once per server that the token is a copilot worker's, and keeps
 * the answer. Only a refusal is kept: any other failure (a board that did
 * not answer, or answered in a shape this server does not read) is not, so
 * the next call tries again.
 */
class Identity {
  private worker: Promise<Worker> | undefined;

  constructor(private readonly board: BoardClient) {}

  async check(): Promise<Worker> {
    this.worker ??= this.board.inbox().then((inbox) => {
      const worker = inbox.worker;
      if (worker?.kind !== "copilot") {
        throw new CopilotOnly(
          `BOARD_TOKEN must be a copilot worker's token, so that the board knows Claude is working for a person ` +
            `and never lets it approve. This one acts as ${worker === null ? "no worker (an admin token?)" : `a ${worker.kind} worker, ${worker.id}`}. ` +
            `Register one with: board worker register --id <you>-copilot --kind copilot --owner <you> --can <type>`,
        );
      }
      return worker;
    });
    try {
      return await this.worker;
    } catch (error) {
      if (!(error instanceof CopilotOnly)) this.worker = undefined;
      throw error;
    }
  }
}

/** A new server with the read tools, for one connection. */
export function createServer(board: BoardClient): McpServer {
  const server = new McpServer(
    { name: SERVER_NAME, version: SERVER_VERSION },
    { capabilities: { tools: {} }, instructions: INSTRUCTIONS },
  );
  const identity = new Identity(board);
  const guarded =
    <A>(handler: (args: A) => Promise<Record<string, unknown>>) =>
    async (args: A): Promise<ToolResult> => {
      try {
        await identity.check();
        return ok(await handler(args));
      } catch (error) {
        return toolError(error);
      }
    };

  server.registerTool(
    "inbox",
    {
      title: "Inbox",
      description:
        "What the user can do next on the board: queued tasks their copilot worker may claim, newest first, " +
        "and results awaiting a person's review. Through the copilot worker the review list is always empty, " +
        "because only the person may approve or reject, themselves, with the board CLI.",
      inputSchema: z.object({}),
      annotations: READ_ONLY,
    },
    guarded(async () => {
      const inbox = await board.inbox();
      return {
        worker: inbox.worker,
        claim: inbox.claim.map(summary),
        review: inbox.review.map(summary),
      };
    }),
  );

  server.registerTool(
    "list_tasks",
    {
      title: "List tasks",
      description:
        "Tasks on the board, newest first, as summaries (id, type, title, state, parent). " +
        `Filter by state or type; page with offset and limit (default ${DEFAULT_PAGE}, at most ${MAX_PAGE}). ` +
        "Use get_task for a task's inputs and history.",
      inputSchema: z.object({
        state: TaskState.optional().describe("Only tasks in this state"),
        type: z.string().min(1).optional().describe("Only tasks of this type, such as release-notes.draft"),
        offset: z.number().int().min(0).default(0).describe("Tasks to skip"),
        limit: z.number().int().min(1).max(MAX_PAGE).default(DEFAULT_PAGE).describe("Tasks to return"),
      }),
      annotations: READ_ONLY,
    },
    guarded(async ({ state, type, offset, limit }) => {
      const filter: { state?: TaskState; type?: string } = {};
      if (state !== undefined) filter.state = state;
      if (type !== undefined) filter.type = type;
      const tasks = (await board.tasks(filter)).sort(newestFirst);
      const page = tasks.slice(offset, offset + limit);
      const result: Record<string, unknown> = { total: tasks.length, offset, tasks: page.map(summary) };
      if (offset + page.length < tasks.length) result.next_offset = offset + page.length;
      return result;
    }),
  );

  server.registerTool(
    "get_task",
    {
      title: "Get a task",
      description:
        "One task in full: its inputs, state, deps, parent, holder, the result awaiting approval and the " +
        "latest feedback. With events: true, also its newest events (claims, submits, comments, approvals), " +
        `oldest first, at most events_limit (default ${DEFAULT_EVENTS}).`,
      inputSchema: z.object({
        id: z.string().min(1).describe("The task id"),
        events: z.boolean().default(false).describe("Also return the task's history"),
        events_limit: z.number().int().min(1).max(MAX_EVENTS).default(DEFAULT_EVENTS),
      }),
      annotations: READ_ONLY,
    },
    guarded(async ({ id, events, events_limit }) => {
      const task = await board.task(id);
      if (!events) return { task };
      const all = await board.events(id);
      return { task, events_total: all.length, events: all.slice(-events_limit) };
    }),
  );

  server.registerTool(
    "task_types",
    {
      title: "Task types",
      description:
        "Every task type on the board: its autonomy rung (L0 to L2 wait for a person's approval, L3 samples, " +
        "L4 applies on submit) and the JSON Schema its inputs must meet.",
      inputSchema: z.object({}),
      annotations: READ_ONLY,
    },
    guarded(async () => ({ task_types: await board.policies() })),
  );

  server.registerTool(
    "run_tree",
    {
      title: "Run tree",
      description:
        "The pipeline run a task belongs to, as a tree: the run at the top and every child under it, " +
        "with each one's type, title, state and deps. Give any task of the run, the run itself or a child. " +
        `It climbs at most ${MAX_DEPTH} parents: if the run is higher, the answer has truncated: true and the ` +
        "parent to call run_tree with next.",
      inputSchema: z.object({ id: z.string().min(1).describe("A task id in the run") }),
      annotations: READ_ONLY,
    },
    guarded(async ({ id }) => {
      let root = await board.task(id);
      for (let depth = 0; root.parent !== null && depth < MAX_DEPTH; depth++) {
        root = await board.task(root.parent);
      }
      const tree = buildTree(root.id, await board.tasks());
      const result: Record<string, unknown> = { run: tree ?? { ...summary(root), deps: root.deps ?? [], children: [] } };
      // Stopped climbing with a parent left: the top is not the run, so say so.
      if (root.parent !== null) {
        result.truncated = true;
        result.parent = root.parent;
      }
      return result;
    }),
  );

  return server;
}
