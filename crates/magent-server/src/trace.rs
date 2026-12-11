//! Week 6, design decision 14: a run is one trace.
//!
//! Every task command the board runs becomes one OpenTelemetry span (but a
//! heartbeat after the first, which writes nothing), named
//! after the command as `board` logs it (`task.create`, `claim`, `submit`…), in the
//! trace of the task's run. A run's root task (a task with no parent)
//! starts the trace: the first span of the run (usually its `task.create`)
//! is the trace's root, and its W3C `traceparent` is kept for the root task
//! in the `trace_contexts` table. Spans on any task of the run, children
//! included, are children of that span. A claim's span is kept too, under
//! its lease, and `claim` answers with its `traceparent`, so a worker in
//! another process continues the same trace below its claim; that lease's
//! heartbeats, release and submit are children of the claim's span.
//!
//! A create or a submit may send its own `traceparent` header: a create
//! that starts a run then continues the caller's trace (the GitHub intake,
//! on day 7), and a submit in the run's trace is a child of the worker's
//! span. A header from another trace is ignored.
//!
//! What a span carries is ids, types, states, rules and counts, in the
//! [`attr`] names: never a title, inputs, a result, a comment, feedback, a
//! refusal's reason (which can quote inputs) or a token. The
//! `spans_carry_no_content` test scans exported spans for each of them.
//!
//! Tracing is off unless `board serve` finds `OTEL_EXPORTER_OTLP_ENDPOINT`
//! and passes a tracer in ([`App::with_tracer`]). Off, nothing here runs:
//! no span, no row, and every answer is as before. Events stay the source
//! of truth; spans only describe timing, and replay never reads them.

use std::time::SystemTime;

use magent_core::{Actor, Command, EventKind, Task, TaskId};
use opentelemetry::trace::{
    Span as _, SpanContext, SpanId, SpanKind, Status, TraceContextExt as _, TraceFlags, TraceId,
    TraceState, Tracer as _,
};
use opentelemetry::{Context, KeyValue};
use serde::Serialize;
use tokio::sync::OwnedMutexGuard;

use crate::app::{App, Outcome};

/// The header a W3C trace context travels in.
pub const TRACEPARENT: &str = "traceparent";

/// The attribute names of the board's spans, in one place: when the
/// conventions they follow change, only this module does.
pub mod attr {
    /// The service name the board's spans are exported under.
    pub const SERVICE: &str = "magent-board";
    /// The tracer's instrumentation scope.
    pub const SCOPE: &str = "magent-server";
    /// `accepted`, `existing` (a repeated create) or `refused`.
    pub const OUTCOME: &str = "magent.outcome";
    /// The refusal's rule, such as `invalid_state`; never its reason.
    pub const RULE: &str = "magent.rule";
    pub const TASK_ID: &str = "magent.task.id";
    pub const TASK_TYPE: &str = "magent.task.type";
    /// The task's state after the command.
    pub const TASK_STATE: &str = "magent.task.state";
    pub const TASK_VERSION: &str = "magent.task.version";
    /// The run's root task, when it is not the task itself.
    pub const RUN_ID: &str = "magent.run.id";
    pub const ACTOR_KIND: &str = "magent.actor.kind";
    pub const WORKER_ID: &str = "magent.worker.id";
    pub const LEASE_ID: &str = "magent.lease.id";
    /// How many events the command wrote on its task.
    pub const EVENTS: &str = "magent.events";
    /// How many tasks the command created besides its own: a run's
    /// children.
    pub const CHILDREN: &str = "magent.children";
}

/// A run's tree is a few levels deep (the spawn rule caps it); this only
/// stops a walk up a broken parent chain.
const MAX_RUN_DEPTH: usize = 64;

/// What a claim answers when tracing is on: the run's trace and the
/// claim's own context, for the worker's spans.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaimTrace {
    pub trace_id: String,
    pub traceparent: String,
}

/// A W3C `traceparent` (version `00`), or `None` if it is malformed or
/// names an all-zero trace or span.
pub fn parse_traceparent(value: &str) -> Option<SpanContext> {
    let mut parts = value.trim().split('-');
    let (Some(version), Some(trace), Some(span), Some(flags), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return None;
    };
    let hex = |s: &str, len: usize| {
        s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    if version != "00" || !hex(trace, 32) || !hex(span, 16) || !hex(flags, 2) {
        return None;
    }
    let trace_id = TraceId::from_hex(trace).ok()?;
    let span_id = SpanId::from_hex(span).ok()?;
    let flags = u8::from_str_radix(flags, 16).ok()?;
    let context = SpanContext::new(
        trace_id,
        span_id,
        TraceFlags::new(flags) & TraceFlags::SAMPLED,
        true,
        TraceState::NONE,
    );
    context.is_valid().then_some(context)
}

/// A span context as a W3C `traceparent`.
pub fn traceparent(context: &SpanContext) -> String {
    format!(
        "00-{:032x}-{:016x}-{:02x}",
        context.trace_id(),
        context.span_id(),
        context.trace_flags()
    )
}

impl App {
    /// Record one span for a task command that ran from `start` to now,
    /// in the trace of its task's run, and answer a claim's trace context.
    /// Only a command on a task gets a span; a registry or policy command,
    /// and a claim that found nothing, get none. A failure here is logged
    /// and changes nothing else: tracing never fails a command.
    pub(crate) async fn trace_command(
        &self,
        command: &Command,
        outcome: &Outcome,
        actor: &Actor,
        start: SystemTime,
        incoming: Option<SpanContext>,
        root: Option<OwnedMutexGuard<()>>,
    ) -> Option<ClaimTrace> {
        self.tracer.as_ref()?;
        match self
            .record_span(command, outcome, actor, start, incoming, root)
            .await
        {
            Ok(trace) => trace,
            Err(err) => {
                tracing::warn!(error = %err, "could not record the command's trace context");
                None
            }
        }
    }

    async fn record_span(
        &self,
        command: &Command,
        outcome: &Outcome,
        actor: &Actor,
        start: SystemTime,
        incoming: Option<SpanContext>,
        mut root: Option<OwnedMutexGuard<()>>,
    ) -> Result<Option<ClaimTrace>, magent_store::StoreError> {
        let Some(tracer) = self.tracer.as_ref() else {
            return Ok(None);
        };
        let (task, events, children, refused) = match outcome {
            // A heartbeat after the first only moves the lease's expiry: a
            // long task would fill its trace with them.
            Outcome::Accepted { events, .. }
                if events.is_empty() && matches!(command, Command::Heartbeat { .. }) =>
            {
                return Ok(None);
            }
            Outcome::Accepted {
                events,
                task: Some(task),
                cascade,
            } => {
                let children = cascade
                    .iter()
                    .filter(|e| matches!(e.kind, EventKind::TaskCreated { .. }))
                    .count();
                (task.clone(), events.as_slice(), children, None)
            }
            Outcome::Existing { task } => (task.clone(), &[][..], 0, None),
            Outcome::Refused { refusal, event } => {
                let Some(id) = event.task_id else {
                    return Ok(None);
                };
                let Some(task) = self.store().task(id).await? else {
                    return Ok(None);
                };
                (task, &[][..], 0, Some(refusal.rule().to_owned()))
            }
            _ => return Ok(None),
        };
        let claimed = events.iter().find_map(|e| match e.kind {
            EventKind::TaskClaimed { lease, .. } => Some(lease),
            _ => None,
        });
        let lease = claimed.or_else(|| command.lease());

        let run = self.run_of(&task).await?;
        let mut run_context = self.run_context(run).await?;
        // This span may start the run's trace: hold `trace_roots` until it
        // is kept, so two commands on a new run (a create and a claim that
        // lands just after its commit) cannot each start one. A kept
        // context never changes, so a run that has one needs no lock.
        if run_context.is_none() && root.is_none() {
            root = Some(self.trace_roots.clone().lock_owned().await);
            run_context = self.run_context(run).await?;
        }
        // A heartbeat, a release or a submit continues its claim's span.
        let claim_context = match (command.lease(), lease) {
            (Some(_), Some(lease)) => self
                .store()
                .trace_context(task.id, Some(lease))
                .await?
                .as_deref()
                .and_then(parse_traceparent),
            _ => None,
        };
        let same_trace = |c: &SpanContext| {
            run_context
                .as_ref()
                .is_none_or(|run| run.trace_id() == c.trace_id())
        };
        let parent = incoming
            .filter(same_trace)
            .or(claim_context)
            .or_else(|| run_context.clone());
        let parent = match parent {
            Some(context) => Context::new().with_remote_span_context(context),
            None => Context::new(),
        };

        let mut attributes = vec![
            KeyValue::new(
                attr::OUTCOME,
                match (outcome, &refused) {
                    (_, Some(_)) => "refused",
                    (Outcome::Existing { .. }, _) => "existing",
                    _ => "accepted",
                },
            ),
            KeyValue::new(attr::TASK_ID, task.id.to_string()),
            KeyValue::new(attr::TASK_TYPE, task.task_type.clone()),
            KeyValue::new(attr::TASK_STATE, task.state.as_str()),
            KeyValue::new(
                attr::TASK_VERSION,
                i64::try_from(task.version).unwrap_or(i64::MAX),
            ),
            KeyValue::new(attr::ACTOR_KIND, actor.kind().as_str()),
            KeyValue::new(
                attr::EVENTS,
                i64::try_from(events.len()).unwrap_or(i64::MAX),
            ),
        ];
        if run != task.id {
            attributes.push(KeyValue::new(attr::RUN_ID, run.to_string()));
        }
        if let Some(worker) = actor.worker() {
            attributes.push(KeyValue::new(attr::WORKER_ID, worker.to_string()));
        }
        if let Some(lease) = lease {
            attributes.push(KeyValue::new(attr::LEASE_ID, lease.to_string()));
        }
        if children > 0 {
            attributes.push(KeyValue::new(
                attr::CHILDREN,
                i64::try_from(children).unwrap_or(i64::MAX),
            ));
        }
        if let Some(rule) = &refused {
            attributes.push(KeyValue::new(attr::RULE, rule.clone()));
        }
        let mut span = tracer
            .span_builder(command.name())
            .with_kind(SpanKind::Server)
            .with_start_time(start)
            .with_attributes(attributes)
            .start_with_context(tracer, &parent);
        if let Some(rule) = refused {
            span.set_status(Status::error(rule));
        }
        let context = span.span_context().clone();
        span.end();
        if !context.is_valid() {
            return Ok(None);
        }

        let mine = traceparent(&context);
        // The run's first span starts its trace.
        if run_context.is_none() {
            self.store().keep_trace_context(run, None, &mine).await?;
        }
        drop(root);
        let Some(lease) = claimed else {
            return Ok(None);
        };
        let kept = self
            .store()
            .keep_trace_context(task.id, Some(lease), &mine)
            .await?;
        Ok(Some(ClaimTrace {
            trace_id: format!("{:032x}", context.trace_id()),
            traceparent: kept,
        }))
    }

    /// The `traceparent` kept for a run, if its trace has started.
    async fn run_context(
        &self,
        run: TaskId,
    ) -> Result<Option<SpanContext>, magent_store::StoreError> {
        Ok(self
            .store()
            .trace_context(run, None)
            .await?
            .as_deref()
            .and_then(parse_traceparent))
    }

    /// The root task of a task's run: up its parents to one with none.
    pub(crate) async fn run_of(&self, task: &Task) -> Result<TaskId, magent_store::StoreError> {
        let mut id = task.id;
        let mut parent = task.parent;
        for _ in 0..MAX_RUN_DEPTH {
            let Some(up) = parent else { break };
            id = up;
            parent = match self.store().task(up).await? {
                Some(task) => task.parent,
                None => None,
            };
        }
        Ok(id)
    }

    /// The trace of a task's run, if tracing kept one: the run's root task
    /// and its trace id, for task detail's link (`GET /tasks/{id}/trace`).
    pub async fn run_trace(
        &self,
        task: &Task,
    ) -> Result<(TaskId, Option<String>), magent_store::StoreError> {
        let run = self.run_of(task).await?;
        let trace = self
            .store()
            .trace_context(run, None)
            .await?
            .as_deref()
            .and_then(parse_traceparent)
            .map(|c| format!("{:032x}", c.trace_id()));
        Ok((run, trace))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_traceparent_round_trips_and_bad_ones_are_refused() {
        let good = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let context = parse_traceparent(good).expect("valid");
        assert!(context.is_sampled());
        assert!(context.is_remote());
        assert_eq!(traceparent(&context), good);
        for bad in [
            "",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7",
            "01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
            "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra",
            "00-4bf92f3577b34da6a3ce929d0e0e473g-00f067aa0ba902b7-01",
        ] {
            assert!(parse_traceparent(bad).is_none(), "{bad}");
        }
        // Flags other than sampled are dropped.
        let unsampled =
            parse_traceparent("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-02")
                .expect("valid");
        assert!(!unsampled.is_sampled());
    }
}
