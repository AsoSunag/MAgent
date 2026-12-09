// What every model-backed role shares: the worker version that names the
// model and the prompt, and a run with no tools at all for the roles that
// only turn text into text (the summariser and the translator).

import { createHash } from "node:crypto";

import { query, type CanUseTool } from "@anthropic-ai/claude-agent-sdk";

import { VERSION } from "./version.js";

/** The default model of the L4 summaries (decision of 8 December). */
export const DEFAULT_SUMMARY_MODEL = "claude-haiku-5-5";

/**
 * A model-backed worker's version: the package version, the model id and a
 * hash of the system prompt, such as `0.2.0+claude-haiku-5-5.1a2b3c4d`. A
 * new model or a changed prompt is a new version, so the board's metrics
 * count its results apart.
 */
export function modelVersion(model: string, systemPrompt: string): string {
  const hash = createHash("sha256").update(systemPrompt).digest("hex").slice(0, 8);
  return `${VERSION}+${model}.${hash}`;
}

/** Refuses every tool: a text-only run has none to call. */
const noTools: CanUseTool = (toolName) =>
  Promise.resolve({ behavior: "deny", message: `${toolName} is not available in this run.` });

export interface AskOptions {
  model: string;
  systemPrompt: string;
  prompt: string;
  signal: AbortSignal;
  /** Names the caller to the API, such as `magent-translator`. */
  client: string;
  maxBudgetUsd?: number;
}

/**
 * One model turn with no tools, no settings, hooks or MCP servers from
 * disk, and no session kept: the answer's text, trimmed. Aborting `signal`
 * stops the run.
 */
export async function ask(options: AskOptions): Promise<string> {
  const abortController = new AbortController();
  const stop = () => {
    abortController.abort(options.signal.reason);
  };
  if (options.signal.aborted) stop();
  options.signal.addEventListener("abort", stop, { once: true });
  try {
    const run = query({
      prompt: options.prompt,
      options: {
        model: options.model,
        abortController,
        systemPrompt: options.systemPrompt,
        tools: [],
        permissionMode: "default",
        canUseTool: noTools,
        settingSources: [],
        strictMcpConfig: true,
        persistSession: false,
        maxTurns: 2,
        ...(options.maxBudgetUsd === undefined ? {} : { maxBudgetUsd: options.maxBudgetUsd }),
        env: {
          ...process.env,
          CLAUDE_AGENT_SDK_CLIENT_APP: `${options.client}/${VERSION}`,
        },
      },
    });
    for await (const message of run) {
      if (message.type !== "result") continue;
      if (message.subtype === "success" && !message.is_error) {
        const text = message.result.trim();
        if (text === "") throw new Error("the model returned an empty answer");
        return text;
      }
      const detail = message.subtype === "success" ? message.result : message.errors.join("; ");
      throw new Error(`the model run failed (${message.subtype}): ${detail}`);
    }
    throw new Error("the model run ended without a result");
  } finally {
    options.signal.removeEventListener("abort", stop);
  }
}
