-- Week 7, day 6: limits (design decision 19).
--
-- A pool's stream takes `pool_capped` and `pool_uncapped`, written once
-- when a limit starts and stops holding the pool below what its queue asks
-- for. Like `pool_scaled` they change no pool, so they take no version, and
-- a person's change based on a read of the pool is not made stale by them.
-- SQLite cannot change a CHECK constraint in place, so the table is rebuilt
-- by copy, as in 0002, 0006, 0011 and 0012, inside the transaction the
-- migrator runs this file in.

CREATE TABLE events_v6 (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    id         TEXT    NOT NULL UNIQUE,
    stream     TEXT    NOT NULL CHECK (stream IN ('task', 'worker', 'policy', 'pool')),
    -- The task id, the worker id, the task type or the pool's name. NULL
    -- only for a refused command on a task that does not exist (a refused
    -- create).
    stream_id  TEXT,
    -- The stream's version after this event; NULL for command_rejected and
    -- the scaler's records.
    version    INTEGER CHECK (version IS NULL OR version >= 1),
    kind       TEXT    NOT NULL,
    schema     INTEGER NOT NULL,
    payload    TEXT    NOT NULL,
    actor      TEXT    NOT NULL,
    at         TEXT    NOT NULL,
    UNIQUE (stream, stream_id, version),
    CHECK ((version IS NULL) = (kind IN ('command_rejected', 'pool_scaled', 'pool_capped', 'pool_uncapped'))),
    CHECK (kind NOT IN ('pool_scaled', 'pool_capped', 'pool_uncapped') OR stream = 'pool'),
    CHECK (version IS NULL OR stream_id IS NOT NULL),
    CHECK (stream = 'task' OR stream_id IS NOT NULL)
);

INSERT INTO events_v6 (seq, id, stream, stream_id, version, kind, schema, payload, actor, at)
SELECT seq, id, stream, stream_id, version, kind, schema, payload, actor, at
FROM events ORDER BY seq;

DROP TRIGGER events_no_update;
DROP TRIGGER events_no_delete;
DROP INDEX events_by_stream;
DROP TABLE events;
ALTER TABLE events_v6 RENAME TO events;

CREATE INDEX events_by_stream ON events (stream, stream_id, seq);

CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;

CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;
