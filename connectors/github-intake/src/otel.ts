// Week 6, design decision 14: a run is one trace. This process's spans
// join the run's trace that the board started: a claim answers with its
// `traceparent`, the spans here are its children, and a submit or a create
// sends this process's own `traceparent` back, so the board's span for it
// is a child of ours.
//
// Tracing is off unless OTEL_EXPORTER_OTLP_ENDPOINT is set, as on the
// board: then nothing here records anything. Spans go over OTLP (HTTP and
// protobuf) in batches, and the standard OTEL_EXPORTER_OTLP_* and
// OTEL_SERVICE_NAME variables apply.
//
// A span carries ids, types, states, outcomes and model names, under the
// names in `attr`: never a title, inputs, a result, a prompt, a comment or a
// token. The GenAI conventions (`invoke_agent`, `execute_tool`, `gen_ai.*`)
// are still in Development, so their names live here only. This file is the
// same in the worker, the MCP server and the GitHub intake.

import {
  type Attributes,
  type Context,
  ROOT_CONTEXT,
  type Span,
  SpanKind,
  SpanStatusCode,
  TraceFlags,
  trace,
} from "@opentelemetry/api";
import { OTLPTraceExporter } from "@opentelemetry/exporter-trace-otlp-proto";
import { resourceFromAttributes } from "@opentelemetry/resources";
import { BatchSpanProcessor, type SpanExporter, type SpanProcessor, TracerProvider } from "@opentelemetry/sdk-trace";

/** The header a W3C trace context travels in. */
export const TRACEPARENT = "traceparent";

/** Span and attribute names, in one place: when the conventions change, only this module does. */
export const attr = {
  /** `invoke_agent` or `execute_tool`, from the GenAI conventions. */
  OPERATION: "gen_ai.operation.name",
  AGENT_NAME: "gen_ai.agent.name",
  PROVIDER: "gen_ai.provider.name",
  MODEL: "gen_ai.request.model",
  TOOL_NAME: "gen_ai.tool.name",
  TOOL_TYPE: "gen_ai.tool.type",
  TASK_ID: "magent.task.id",
  TASK_TYPE: "magent.task.type",
  RUN_ID: "magent.run.id",
  LEASE_ID: "magent.lease.id",
  WORKER_VERSION: "magent.worker.version",
  /** How the work ended: `submitted`, `lost`, `failed`, `stopped`, `accepted`, `declined`… */
  OUTCOME: "magent.outcome",
  /** A board refusal's rule, such as `invalid_state`; never its reason. */
  RULE: "magent.rule",
  /** How many steps or children a plan holds. */
  STEPS: "magent.plan.steps",
  /** The GitHub issue an intake span is about: its number, never its text. */
  ISSUE: "magent.github.issue",
} as const;

export const INVOKE_AGENT = "invoke_agent";
export const EXECUTE_TOOL = "execute_tool";

/** The parts of a W3C `traceparent` (version 00), or `undefined` if it is malformed. */
export function parseTraceparent(
  value: string | undefined,
): { traceId: string; spanId: string; traceFlags: number } | undefined {
  const m = /^00-([0-9a-f]{32})-([0-9a-f]{16})-([0-9a-f]{2})$/.exec(value?.trim() ?? "");
  if (m === null) return undefined;
  const [, traceId, spanId, flags] = m as unknown as [string, string, string, string];
  if (/^0+$/.test(traceId) || /^0+$/.test(spanId)) return undefined;
  return { traceId, spanId, traceFlags: parseInt(flags, 16) & TraceFlags.SAMPLED };
}

/** A span's context as a W3C `traceparent`. */
export function traceparentOf(span: Span): string | undefined {
  const c = span.spanContext();
  if (!trace.isSpanContextValid(c)) return undefined;
  return `00-${c.traceId}-${c.spanId}-${(c.traceFlags & TraceFlags.SAMPLED).toString(16).padStart(2, "0")}`;
}

export interface SpanOptions {
  /** The parent's `traceparent`: a claim's, or a caller's. Left out or malformed, the span starts a trace. */
  parent?: string | undefined;
  kind?: SpanKind;
  attributes?: Attributes;
  /** When the span started, if before now (a span opened once a claim answered). */
  startTime?: Date;
}

/** A span in progress; `end` once, with how the work ended. */
export interface OpenSpan {
  /** This span's `traceparent`, for the next request to the board; `undefined` when tracing is off. */
  readonly traceparent: string | undefined;
  set(attributes: Attributes): void;
  /** End it; an `error` marks it failed, with the rule (never the reason) when the board refused. */
  end(outcome?: string, error?: { rule?: string }): void;
}

const NOOP: OpenSpan = {
  traceparent: undefined,
  set: () => undefined,
  end: () => undefined,
};

/** The spans of one process, or none: `Tracing.off` records nothing. */
export class Tracing {
  static readonly off = new Tracing(undefined);

  private constructor(private readonly provider: TracerProvider | undefined) {}

  /**
   * Tracing as the environment says: on, exporting over OTLP, when
   * OTEL_EXPORTER_OTLP_ENDPOINT (or its traces variant) is set; off otherwise.
   * `exporter` replaces OTLP (tests); `service` is the default service name.
   */
  static fromEnv(
    env: Record<string, string | undefined>,
    service: string,
    exporter?: SpanExporter,
  ): Tracing {
    const endpoint =
      env.OTEL_EXPORTER_OTLP_TRACES_ENDPOINT?.trim() || env.OTEL_EXPORTER_OTLP_ENDPOINT?.trim();
    if (exporter === undefined && !endpoint) return Tracing.off;
    return Tracing.with(
      new BatchSpanProcessor({ exporter: exporter ?? new OTLPTraceExporter(), scheduledDelayMillis: 1000 }),
      env.OTEL_SERVICE_NAME?.trim() || service,
    );
  }

  /** Tracing through one span processor (tests pass a simple one over an in-memory exporter). */
  static with(processor: SpanProcessor, service: string): Tracing {
    return new Tracing(
      new TracerProvider({
        resource: resourceFromAttributes({ "service.name": service }),
        spanProcessors: [processor],
      }),
    );
  }

  get on(): boolean {
    return this.provider !== undefined;
  }

  /** Open a span; nothing when tracing is off. */
  start(name: string, options: SpanOptions = {}): OpenSpan {
    if (this.provider === undefined) return NOOP;
    const tracer = this.provider.getTracer("magent");
    const span = tracer.startSpan(
      name,
      {
        kind: options.kind ?? SpanKind.INTERNAL,
        ...(options.attributes === undefined ? {} : { attributes: options.attributes }),
        ...(options.startTime === undefined ? {} : { startTime: options.startTime }),
      },
      parentContext(options.parent),
    );
    let ended = false;
    return {
      traceparent: traceparentOf(span),
      set: (attributes) => {
        if (!ended) span.setAttributes(attributes);
      },
      end: (outcome, error) => {
        if (ended) return;
        ended = true;
        if (outcome !== undefined) span.setAttribute(attr.OUTCOME, outcome);
        if (error !== undefined) {
          if (error.rule !== undefined) span.setAttribute(attr.RULE, error.rule);
          // The rule only: a refusal's reason or an error's message can quote inputs.
          span.setStatus({ code: SpanStatusCode.ERROR, ...(error.rule === undefined ? {} : { message: error.rule }) });
        }
        span.end();
      },
    };
  }

  /** Send what is batched and stop; call before the process exits. */
  async shutdown(): Promise<void> {
    await this.provider?.shutdown();
  }
}

function parentContext(traceparent: string | undefined): Context {
  const parent = parseTraceparent(traceparent);
  if (parent === undefined) return ROOT_CONTEXT;
  return trace.setSpanContext(ROOT_CONTEXT, { ...parent, isRemote: true });
}

/** `invoke_agent <name>`: an agent working a claimed task, from the GenAI conventions. */
export function invokeAgent(
  tracing: Tracing,
  agent: string,
  options: SpanOptions & { model?: string | undefined },
): OpenSpan {
  return tracing.start(`${INVOKE_AGENT} ${agent}`, {
    ...options,
    attributes: {
      [attr.OPERATION]: INVOKE_AGENT,
      [attr.AGENT_NAME]: agent,
      ...(options.model === undefined ? {} : { [attr.PROVIDER]: "anthropic", [attr.MODEL]: options.model }),
      ...options.attributes,
    },
  });
}

/** `execute_tool <name>`: a tool Claude called, from the GenAI conventions. */
export function executeTool(tracing: Tracing, tool: string, options: SpanOptions = {}): OpenSpan {
  return tracing.start(`${EXECUTE_TOOL} ${tool}`, {
    ...options,
    attributes: {
      [attr.OPERATION]: EXECUTE_TOOL,
      [attr.TOOL_NAME]: tool,
      [attr.TOOL_TYPE]: "function",
      ...options.attributes,
    },
  });
}
