// The one request-state codec of this process. A tool that asks the user in
// a form carries what the form showed to the confirm round in the request
// state, signed, because it comes back through the client. The SDK verifies
// every request's state with one verifier, so set_rung and create_plan share
// this codec; each checks that the state it reads is about its own call.
// The key is this process's own, as one process serves both rounds of a
// call (stdio, or the HTTP server's sessions).

import { createRequestStateCodec, type RequestStateCodec } from "@modelcontextprotocol/server";
import { randomBytes } from "node:crypto";

export const REQUEST_STATE: RequestStateCodec = createRequestStateCodec({ key: randomBytes(32) });

/** The codec, typed for one tool's state. */
export function stateCodec<T>(): RequestStateCodec<T> {
  return REQUEST_STATE as RequestStateCodec<T>;
}
