-- Week 6, day 3: remote workers join with a one-time code (design
-- decision 17). Operational state, like tokens and sessions: only the
-- SHA-256 hash of each code is kept, and nothing here is an event. A code
-- is deleted when it is used, so it works once, and a new invite for the
-- same worker replaces any code still waiting.
CREATE TABLE join_codes (
    hash           TEXT    PRIMARY KEY NOT NULL,
    worker_id      TEXT    NOT NULL UNIQUE,
    created_at     TEXT    NOT NULL,
    expires_at_ns  INTEGER NOT NULL
);

CREATE INDEX join_codes_by_expiry ON join_codes (expires_at_ns);
