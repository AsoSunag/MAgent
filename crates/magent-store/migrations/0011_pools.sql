-- Week 7, day 3: pools as board state (design decision 19).
--
-- The event log gets a fourth kind of stream, one per pool, keyed by the
-- pool's name. SQLite cannot change a CHECK constraint in place, so the
-- events table is rebuilt by copy, as in 0002 and 0006, inside the
-- transaction the migrator runs this file in: if any step fails, the table
-- is left as it was.

CREATE TABLE events_v4 (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    id         TEXT    NOT NULL UNIQUE,
    stream     TEXT    NOT NULL CHECK (stream IN ('task', 'worker', 'policy', 'pool')),
    -- The task id, the worker id, the task type or the pool's name. NULL
    -- only for a refused command on a task that does not exist (a refused
    -- create).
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

INSERT INTO events_v4 (seq, id, stream, stream_id, version, kind, schema, payload, actor, at)
SELECT seq, id, stream, stream_id, version, kind, schema, payload, actor, at
FROM events ORDER BY seq;

DROP TRIGGER events_no_update;
DROP TRIGGER events_no_delete;
DROP INDEX events_by_stream;
DROP TABLE events;
ALTER TABLE events_v4 RENAME TO events;

CREATE INDEX events_by_stream ON events (stream, stream_id, seq);

CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;

CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;

-- The projection of the pool streams: one row per pool, the pool as JSON
-- in the shape of a pool file. Written with its events and rebuilt from
-- them, like tasks, workers and policies.
CREATE TABLE pools (
    name      TEXT    PRIMARY KEY NOT NULL,
    pool      TEXT    NOT NULL,
    revision  INTEGER NOT NULL CHECK (revision >= 1)
);
