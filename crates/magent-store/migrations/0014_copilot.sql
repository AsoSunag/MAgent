-- Week 7, day 7: copilot mode.
--
-- The projection's copy of each task's copilot request (JSON: the person,
-- when they asked, and the worker once one took it), and, while the
-- request waits for a worker, the time it was made in Unix nanoseconds, so
-- requests are taken in the order they were made. Every task before this
-- migration has no request, which is what replay folds for it too.
ALTER TABLE tasks ADD COLUMN copilot TEXT;
ALTER TABLE tasks ADD COLUMN copilot_waiting_ns INTEGER;

CREATE INDEX tasks_copilot_waiting ON tasks (copilot_waiting_ns, id)
    WHERE copilot_waiting_ns IS NOT NULL;

-- The chat between a person and the worker working their task as its
-- copilot. Operational state, like leases, not part of the event log: a
-- chat is read while its claim is live, and dropped when the claim ends.
-- The person may attach it to their submit as the claim's transcript.
CREATE TABLE lease_messages (
    seq       INTEGER PRIMARY KEY AUTOINCREMENT,
    lease_id  TEXT    NOT NULL,
    task_id   TEXT    NOT NULL,
    at        TEXT    NOT NULL,
    -- `person` or `worker`, and who: the person's id or the worker's.
    author    TEXT    NOT NULL CHECK (author IN ('person', 'worker')),
    name      TEXT    NOT NULL,
    body      TEXT    NOT NULL,
    -- A result the worker proposes, as JSON; NULL for a plain message.
    proposal  TEXT
);

CREATE INDEX lease_messages_by_lease ON lease_messages (lease_id, seq);
