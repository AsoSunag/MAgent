-- Week 6, day 1: task types' policies become board state (design decision
-- 16), and people sign in to the web UI with a session (design decision 13).
--
-- The event log gets a third kind of stream, one per task type's policy,
-- keyed by the type's name. SQLite cannot change a CHECK constraint in
-- place, so the events table is rebuilt by copy, as in 0002, inside the
-- transaction the migrator runs this file in: if any step fails, the table
-- is left as it was.

CREATE TABLE events_v3 (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    id         TEXT    NOT NULL UNIQUE,
    stream     TEXT    NOT NULL CHECK (stream IN ('task', 'worker', 'policy')),
    -- The task id, the worker id or the task type. NULL only for a refused
    -- command on a task that does not exist (a refused create).
    stream_id  TEXT,
    -- The stream's version after this event; NULL for command_rejected.
    version    INTEGER CHECK (version IS NULL OR version >= 1),
    kind       TEXT    NOT NULL,
    schema     INTEGER NOT NULL,
    payload    TEXT    NOT NULL,
    actor      TEXT    NOT NULL,
    at         TEXT    NOT NULL,
    UNIQUE (stream, stream_id, version),
    CHECK ((version IS NULL) = (kind = 'command_rejected')),
    CHECK (version IS NULL OR stream_id IS NOT NULL),
    CHECK (stream = 'task' OR stream_id IS NOT NULL)
);

INSERT INTO events_v3 (seq, id, stream, stream_id, version, kind, schema, payload, actor, at)
SELECT seq, id, stream, stream_id, version, kind, schema, payload, actor, at
FROM events ORDER BY seq;

DROP TRIGGER events_no_update;
DROP TRIGGER events_no_delete;
DROP INDEX events_by_stream;
DROP TABLE events;
ALTER TABLE events_v3 RENAME TO events;

CREATE INDEX events_by_stream ON events (stream, stream_id, seq);

CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;

CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;

-- The projection of the policy streams: one row per task type, the policy
-- as JSON in the shape of a policy file. Written with its events and
-- rebuilt from them, like tasks and workers.
CREATE TABLE policies (
    task_type  TEXT    PRIMARY KEY NOT NULL,
    autonomy   TEXT    NOT NULL CHECK (autonomy IN ('L0', 'L1', 'L2', 'L3', 'L4')),
    policy     TEXT    NOT NULL,
    revision   INTEGER NOT NULL CHECK (revision >= 1)
);

-- Web UI sign-in sessions. Operational state, like tokens: only the
-- SHA-256 hash of the session's secret is kept. A session acts through the
-- token it was opened with, so revoking that token (a rotate or a disable)
-- ends the session too.
CREATE TABLE sessions (
    hash           TEXT    PRIMARY KEY NOT NULL,
    token_id       TEXT    NOT NULL,
    worker_id      TEXT    NOT NULL,
    created_at     TEXT    NOT NULL,
    expires_at_ns  INTEGER NOT NULL
);

CREATE INDEX sessions_by_expiry ON sessions (expires_at_ns);
