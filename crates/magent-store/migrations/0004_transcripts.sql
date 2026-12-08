-- Week 2, T6.1: session transcripts (D8). Both tables are operational
-- state, like leases and tokens: the log records only what a submit
-- confirmed (transcript_attached), never an upload or a token.

-- One upload token per human claim, scoped to that claim only. Only the
-- SHA-256 hash is kept. It works while its lease is live and before its
-- expiry; the sweeper deletes it once expired.
CREATE TABLE upload_tokens (
    hash           TEXT    PRIMARY KEY NOT NULL,
    lease_id       TEXT    NOT NULL,
    task_id        TEXT    NOT NULL,
    worker_id      TEXT    NOT NULL,
    created_at     TEXT    NOT NULL,
    expires_at_ns  INTEGER NOT NULL
);

CREATE INDEX upload_tokens_by_lease ON upload_tokens (lease_id);

-- Uploaded transcripts. The redacted file sits under the board's data dir
-- at `path`. A row with no attached_at waits for the submit's
-- confirmation; one the submit does not confirm is deleted with its file,
-- as is every waiting row of a lease that ends any other way. A second
-- upload of the same session on the same lease replaces the first.
CREATE TABLE transcripts (
    id           TEXT    PRIMARY KEY NOT NULL,
    task_id      TEXT    NOT NULL,
    lease_id     TEXT    NOT NULL,
    session_id   TEXT    NOT NULL,
    path         TEXT    NOT NULL,
    bytes        INTEGER NOT NULL CHECK (bytes >= 0),
    sha256       TEXT    NOT NULL,
    redactions   INTEGER NOT NULL CHECK (redactions >= 0),
    uploaded_at  TEXT    NOT NULL,
    attached_at  TEXT,
    UNIQUE (lease_id, session_id)
);

CREATE INDEX transcripts_by_task ON transcripts (task_id);
