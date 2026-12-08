-- T2.1: the event log, its tasks projection, and the operational tables.
--
-- Ids are ULID strings, JSON columns hold serde_json text, and times are
-- RFC 3339 text, except lease expiry, which is Unix nanoseconds so the lease
-- sweeper (Day 5) can compare it with a plain integer comparison.

-- The only source of truth. Append-only: the triggers below refuse any
-- UPDATE or DELETE, so even a bug elsewhere cannot rewrite history.
CREATE TABLE events (
    seq      INTEGER PRIMARY KEY AUTOINCREMENT,
    id       TEXT    NOT NULL UNIQUE,
    -- NULL only for a refused command on a task that does not exist.
    task_id  TEXT,
    -- The task's version after this event; NULL for command_rejected.
    version  INTEGER CHECK (version IS NULL OR version >= 1),
    kind     TEXT    NOT NULL,
    schema   INTEGER NOT NULL,
    -- The whole EventKind as JSON, including its "type" tag.
    payload  TEXT    NOT NULL,
    actor    TEXT    NOT NULL,
    at       TEXT    NOT NULL,
    -- The concurrency guard: a second writer on the same version fails.
    -- SQLite lets many NULL versions through, as command_rejected needs.
    UNIQUE (task_id, version),
    CHECK ((version IS NULL) = (kind = 'command_rejected')),
    CHECK (version IS NULL OR task_id IS NOT NULL)
);

CREATE INDEX events_by_task ON events (task_id, seq);

CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;

CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;

-- The projection: exactly the fold of each task's events. Written in the
-- same transaction as the events, and rebuilt from them by
-- rebuild_projection().
CREATE TABLE tasks (
    id               TEXT    PRIMARY KEY NOT NULL,
    task_type        TEXT    NOT NULL,
    title            TEXT    NOT NULL,
    inputs           TEXT    NOT NULL,
    deps             TEXT    NOT NULL,
    parent           TEXT,
    state            TEXT    NOT NULL CHECK (state IN (
                         'blocked', 'queued', 'claimed', 'in_progress',
                         'awaiting_approval', 'done', 'cancelled')),
    priority         INTEGER NOT NULL,
    source           TEXT    NOT NULL,
    idempotency_key  TEXT    UNIQUE,
    created_by       TEXT    NOT NULL,
    holder           TEXT,
    version          INTEGER NOT NULL CHECK (version >= 1)
);

-- For "the next queued task of a type, by priority" (Day 5).
CREATE INDEX tasks_queue ON tasks (task_type, state, priority DESC, id);

-- One row per live claim. Operational state, not part of the projection:
-- heartbeats move expires_at without writing an event. UNIQUE(task_id)
-- means a task never has two holders.
CREATE TABLE leases (
    lease_id          TEXT    PRIMARY KEY NOT NULL,
    task_id           TEXT    NOT NULL UNIQUE,
    worker_id         TEXT    NOT NULL,
    expires_at_ns     INTEGER NOT NULL,
    last_heartbeat_ns INTEGER
);

CREATE INDEX leases_by_expiry ON leases (expires_at_ns);

-- Seeded from fixtures/workers.dev.yaml until D5 adds the registry.
CREATE TABLE workers (
    id            TEXT PRIMARY KEY NOT NULL,
    kind          TEXT NOT NULL,
    owner         TEXT NOT NULL,
    capabilities  TEXT NOT NULL DEFAULT '[]',
    version       TEXT NOT NULL,
    status        TEXT NOT NULL DEFAULT 'active'
);
