-- Week 7, day 4: the scaler (design decision 19).
--
-- A worker may be a `scaler`, and a pool's stream takes `pool_scaled`, the
-- scaler's record of the demand it saw and the size it chose. Like
-- `command_rejected`, `pool_scaled` takes no version: it changes no pool,
-- so a person's change based on a read of the pool is not made stale by a
-- scale step. SQLite cannot change a CHECK constraint in place, so both
-- tables are rebuilt by copy, as in 0002, 0006 and 0011, inside the
-- transaction the migrator runs this file in.

CREATE TABLE events_v5 (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    id         TEXT    NOT NULL UNIQUE,
    stream     TEXT    NOT NULL CHECK (stream IN ('task', 'worker', 'policy', 'pool')),
    -- The task id, the worker id, the task type or the pool's name. NULL
    -- only for a refused command on a task that does not exist (a refused
    -- create).
    stream_id  TEXT,
    -- The stream's version after this event; NULL for command_rejected and
    -- pool_scaled.
    version    INTEGER CHECK (version IS NULL OR version >= 1),
    kind       TEXT    NOT NULL,
    schema     INTEGER NOT NULL,
    payload    TEXT    NOT NULL,
    actor      TEXT    NOT NULL,
    at         TEXT    NOT NULL,
    UNIQUE (stream, stream_id, version),
    CHECK ((version IS NULL) = (kind IN ('command_rejected', 'pool_scaled'))),
    CHECK (kind <> 'pool_scaled' OR stream = 'pool'),
    CHECK (version IS NULL OR stream_id IS NOT NULL),
    CHECK (stream = 'task' OR stream_id IS NOT NULL)
);

INSERT INTO events_v5 (seq, id, stream, stream_id, version, kind, schema, payload, actor, at)
SELECT seq, id, stream, stream_id, version, kind, schema, payload, actor, at
FROM events ORDER BY seq;

DROP TRIGGER events_no_update;
DROP TRIGGER events_no_delete;
DROP INDEX events_by_stream;
DROP TABLE events;
ALTER TABLE events_v5 RENAME TO events;

CREATE INDEX events_by_stream ON events (stream, stream_id, seq);

CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;

CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;

CREATE TABLE workers_v2 (
    id            TEXT    PRIMARY KEY NOT NULL,
    kind          TEXT    NOT NULL CHECK (kind IN ('agent', 'human', 'copilot', 'connector', 'scaler')),
    owner         TEXT    NOT NULL,
    capabilities  TEXT    NOT NULL,
    version       TEXT    NOT NULL,
    status        TEXT    NOT NULL CHECK (status IN ('active', 'disabled')),
    revision      INTEGER NOT NULL CHECK (revision >= 1),
    labels        TEXT    NOT NULL DEFAULT '{}'
);

INSERT INTO workers_v2 (id, kind, owner, capabilities, version, status, revision, labels)
SELECT id, kind, owner, capabilities, version, status, revision, labels
FROM workers;

DROP TABLE workers;
ALTER TABLE workers_v2 RENAME TO workers;
