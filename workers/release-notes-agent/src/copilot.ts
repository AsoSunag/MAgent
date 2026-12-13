// Copilot mode (week 7, day 7): a person asked for a copilot on a task, and
// this worker took the request. The two talk on the lease's chat; the worker
// proposes a result there, and only the person presses Submit. If the
// person goes quiet for the pool's idle time, the worker asks once, then
// hands the task back.

import type { BoardClient, Claim } from "./client.js";
import { ask } from "./claude.js";
import type { Role } from "./roles.js";
import type { ChatMessage, DepResult, Task } from "./schemas.js";

/** The board waits at most this long on a chat read. */
const MAX_WAIT_S = 25;

/** What a copilot sees on each turn: the task and the chat so far. */
export interface CopilotTurn {
  task: Task;
  depResults: DepResult[];
  /** Every message so far, oldest first; empty on the opening turn. */
  messages: ChatMessage[];
  signal: AbortSignal;
}

/** What the copilot says, and a result it proposes, if any. */
export interface Reply {
  body: string;
  proposal?: unknown;
}

export interface Copilot {
  /** Its opening message, then an answer to each thing the person says. */
  reply(turn: CopilotTurn): Promise<Reply>;
}

/** Answers the person in words, given the task, the proposal and the chat. */
export type Talk = (request: {
  task: Task;
  proposal: unknown;
  messages: ChatMessage[];
  signal: AbortSignal;
}) => Promise<string>;

/**
 * The reference copilot: it performs its role up front and proposes the
 * result, then answers what the person says with `talk` (a model), or with
 * a fixed line when it has none. A task of another type gets no proposal.
 */
export function roleCopilot(role: Role, talk?: Talk): Copilot {
  let proposal: unknown;
  return {
    async reply({ task, depResults, messages, signal }) {
      if (messages.length === 0) {
        const person = task.copilot?.person ?? "you";
        if (task.task_type !== role.taskType) {
          return {
            body: `Hello ${person}. I work ${role.taskType} tasks and can't propose a ${task.task_type} result on my own; tell me what you need.`,
          };
        }
        proposal = await role.perform({ task, depResults, signal });
        return {
          body: `Hello ${person}. Here is a first proposal for "${task.title}". Press Submit if it is right, or tell me what to change.`,
          proposal,
        };
      }
      if (talk === undefined) {
        return {
          body:
            proposal === undefined
              ? "Noted. I have nothing to propose for this task."
              : "Noted. Press Submit when the proposal looks right.",
        };
      }
      return { body: await talk({ task, proposal, messages, signal }) };
    },
  };
}

const TALK_PROMPT = `You are a worker on MAgent, a task board, acting as a person's copilot on one task.
You proposed a result already; the person reads it and presses Submit when it is right.
Answer the person's last message briefly and plainly, in their language. If they ask for a
change, say what you would change; never claim to have submitted anything.`;

/** A `Talk` that asks a Claude model, with no tools. */
export function claudeTalk(model: string): Talk {
  return async ({ task, proposal, messages, signal }) => {
    const chat = messages.map((m) => `${m.author === "person" ? "Person" : "You"}: ${m.body}`).join("\n");
    const prompt = [
      `Task: ${task.title} (${task.task_type})`,
      `Inputs: ${JSON.stringify(task.inputs)}`,
      `Your proposal: ${proposal === undefined ? "none" : JSON.stringify(proposal)}`,
      "",
      chat,
    ].join("\n");
    return ask({
      model,
      systemPrompt: TALK_PROMPT,
      prompt,
      signal,
      client: "magent-copilot",
    });
  };
}

/**
 * Talk with the person until the board ends the lease (the person
 * submitted or released it, or the task was cancelled), which throws the
 * board's error, or until the person stays quiet: then it asks once and,
 * after another `idleMs` of quiet, returns so the caller releases the task.
 */
export async function converse(
  client: BoardClient,
  copilot: Copilot,
  claim: Claim,
  idleMs: number,
  signal: AbortSignal,
  log: (line: string) => void,
): Promise<void> {
  const { task, lease, depResults } = claim;
  const messages: ChatMessage[] = [];
  let after = 0;
  let quietSince = Date.now();
  let asked = false;

  const say = async (reply: Reply) => {
    await client.say(lease.id, reply.body, reply.proposal);
  };
  await say(await copilot.reply({ task, depResults, messages: [], signal }));

  for (;;) {
    signal.throwIfAborted();
    const deadline = quietSince + (asked ? 2 : 1) * idleMs;
    const left = deadline - Date.now();
    if (left <= 0) {
      if (asked) {
        log(`${task.id}: the person went quiet; handing it back`);
        return;
      }
      asked = true;
      const minutes = Math.max(1, Math.round(idleMs / 60_000));
      await say({
        body: `Are you still there? If I hear nothing in ${String(minutes)} min, I'll hand the task back to the queue.`,
      });
      continue;
    }
    const wait = Math.min(MAX_WAIT_S, Math.max(1, Math.ceil(left / 1000)));
    const fresh = await client.messages(lease.id, after, wait, signal);
    if (fresh.length === 0) continue;
    messages.push(...fresh);
    after = fresh[fresh.length - 1]?.seq ?? after;
    if (!fresh.some((m) => m.author === "person")) continue;
    quietSince = Date.now();
    asked = false;
    await say(
      await copilot.reply({
        task,
        depResults,
        messages: [...messages],
        signal,
      }),
    );
  }
}
