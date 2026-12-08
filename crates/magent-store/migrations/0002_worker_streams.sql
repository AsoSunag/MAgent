-- Week 2, T1.1: the event log holds two kinds of stream, tasks and workers;
-- the workers table becomes their projection; issued tokens get a table.
--
-- The events table is rebuilt by copy (new table, copy every row with its
-- seq, drop the old, rename), all inside the transaction the migrator runs
-- this file in: if any step fails, the week 1 table is left as it was.

CREATE TABLE events_v2 (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    id         TEXT    NOT NULL UNIQUE,
    stream     TEXT    NOT NULL CHECK (stream IN ('task', 'worker')),
    -- The task or worker id. NULL only for a refused command on a task that
    -- does not exist (a refused create).
    stream_id  TEXT,
    -- The stream's version after this event; NULL for command_rejected.
    version    INTEGER CHECK (version IS NULL OR version >= 1),
    kind       TEXT    NOT NULL,
    schema     INTEGER NOT NULL,
    payload    TEXT    NOT NULL,
    actor      TEXT    NOT NULL,
    at         TEXT    NOT NULL,
    -- The concurrency guard: a second writer on the same stream version
    -- fails. SQLite lets many NULL versions through, as command_rejected
    -- needs.
    UNIQUE (stream, stream_id, version),
    CHECK ((version IS NULL) = (kind = 'command_rejected')),
    CHECK (version IS NULL OR stream_id IS NOT NULL),
    CHECK (stream = 'task' OR stream_id IS NOT NULL)
);

-- Week 1 had task streams only.
INSERT INTO events_v2 (seq, id, stream, stream_id, version, kind, schema, payload, actor, at)
SELECT seq, id, 'task', task_id, version, kind, schema, payload, actor, at
FROM events ORDER BY seq;

DROP TRIGGER events_no_update;
DROP TRIGGER events_no_delete;
DROP INDEX events_by_task;
DROP TABLE events;
ALTER TABLE events_v2 RENAME TO events;

CREATE INDEX events_by_stream ON events (stream, stream_id, seq);

CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;

CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;

-- The projection of the worker streams, written with their events and
-- rebuilt from them by rebuild_projection(). Week 1's rows were a dev seed
-- written at each start, with no events behind them, so they are not kept:
-- the next start seeds the dev workers again, through the log.
DROP TABLE workers;
CREATE TABLE workers (
    id            TEXT    PRIMARY KEY NOT NULL,
    kind          TEXT    NOT NULL CHECK (kind IN ('agent', 'human', 'copilot', 'connector')),
    owner         TEXT    NOT NULL,
    capabilities  TEXT    NOT NULL,
    version       TEXT    NOT NULL,
    status        TEXT    NOT NULL CHECK (status IN ('active', 'disabled')),
    revision      INTEGER NOT NULL CHECK (revision >= 1)
);

-- Issued bearer tokens. Operational state, like leases: only a SHA-256
-- hash of each token is kept, never the token. A worker token follows the
-- worker_token_rotated events; an admin token has no worker and no event.
CREATE TABLE tokens (
    id          TEXT PRIMARY KEY NOT NULL,
    hash        TEXT NOT NULL UNIQUE,
    role        TEXT NOT NULL CHECK (role IN ('admin', 'worker')),
    worker_id   TEXT,
    created_at  TEXT NOT NULL,
    revoked_at  TEXT,
    CHECK ((role = 'worker') = (worker_id IS NOT NULL))
);

CREATE INDEX tokens_by_worker ON tokens (worker_id);
