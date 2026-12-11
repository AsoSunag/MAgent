// An MCP client on an in-memory connection to a fresh server, for the tool tests.

import { Client, InMemoryTransport } from "@modelcontextprotocol/client";

import { BoardClient } from "../src/board.js";
import { createServer, type ServerOptions } from "../src/server.js";

/** An MCP client connected to a fresh server holding `token`. */
export async function connect(
  url: string,
  token: string,
  fetch?: typeof globalThis.fetch,
  serverOptions: ServerOptions = {},
): Promise<Client> {
  const options: ConstructorParameters<typeof BoardClient>[0] = { url, token };
  if (fetch !== undefined) options.fetch = fetch;
  const server = createServer(new BoardClient(options), serverOptions);
  const [clientSide, serverSide] = InMemoryTransport.createLinkedPair();
  await server.connect(serverSide);
  const client = new Client({ name: "test", version: "0.0.0" });
  await client.connect(clientSide);
  return client;
}

export interface Answer {
  isError: boolean;
  json: Record<string, unknown>;
}

/** Call a tool; its answer parsed as JSON, or `{ text }` when it is not JSON. */
export async function call(client: Client, name: string, args: Record<string, unknown> = {}): Promise<Answer> {
  const result = await client.callTool({ name, arguments: args });
  const content = result.content as { type: string; text: string }[];
  const text = content[0]?.text ?? "";
  let json: Record<string, unknown>;
  try {
    json = JSON.parse(text) as Record<string, unknown>;
  } catch {
    json = { text };
  }
  return { isError: result.isError === true, json };
}
