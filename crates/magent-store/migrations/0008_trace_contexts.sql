-- Week 6, day 6: a run is one trace (design decision 14). The W3C
-- traceparent of the span that started a run's trace, kept for its root
-- task (lease_id ''), and of each claim's span (lease_id the claim's
-- lease), so a command on any task of the run, or on a claim, continues
-- the same trace. Not board state: the event log never reads it, replay
-- never writes it, and with tracing off (no OTEL_EXPORTER_OTLP_ENDPOINT)
-- the table stays empty. It holds ids only, never content.
CREATE TABLE trace_contexts (
    task_id      TEXT NOT NULL,
    lease_id     TEXT NOT NULL DEFAULT '',
    traceparent  TEXT NOT NULL,
    PRIMARY KEY (task_id, lease_id)
);
