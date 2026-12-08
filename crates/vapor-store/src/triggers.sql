-- Triggers, their firings, and the evaluator's place in the event log. Host-local
-- like the event log: nothing here feeds the replication outbox.
-- Additive only: an older daemon that opens this file ignores these tables.
CREATE TABLE IF NOT EXISTS trigger_records (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    -- Who the trigger belongs to, in the subject form: user, mission/<id>,
    -- plugin/<id>, or core. Taken from the token that wrote it.
    owner TEXT NOT NULL CHECK(owner <> ''),
    spec TEXT NOT NULL,
    enabled INTEGER NOT NULL CHECK(enabled IN (0, 1)),
    revision INTEGER NOT NULL CHECK(revision > 0),
    -- The log position of the trigger's creation, last change, or last enable. It
    -- matches only events after it.
    since INTEGER NOT NULL,
    created INTEGER NOT NULL,
    updated INTEGER NOT NULL
);
-- Each write names a request id, so a repeated request answers as the first did.
CREATE TABLE IF NOT EXISTS trigger_commands (
    request_id TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    command TEXT NOT NULL,
    response TEXT NOT NULL,
    created INTEGER NOT NULL
) WITHOUT ROWID;
-- Retention removes commands by age, oldest first.
CREATE INDEX IF NOT EXISTS trigger_commands_created ON trigger_commands(created);
-- One row per firing. The key is unique within its trigger: an event's position
-- for an event source, the caller's id for a firing by hand.
CREATE TABLE IF NOT EXISTS trigger_firings (
    id TEXT PRIMARY KEY,
    trigger_id TEXT NOT NULL,
    firing_key TEXT NOT NULL,
    source TEXT NOT NULL,
    revision INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('starting', 'done', 'suppressed', 'failed')),
    reason TEXT,
    count INTEGER NOT NULL CHECK(count > 0),
    first_event INTEGER,
    last_event INTEGER,
    first_at INTEGER NOT NULL,
    last_at INTEGER NOT NULL,
    -- The position of the trigger.fired or trigger.suppressed event that records it.
    recorded INTEGER,
    trust TEXT NOT NULL,
    depth INTEGER NOT NULL,
    -- The earliest event in the cause chain; firings are counted per root.
    root INTEGER,
    result TEXT,
    created INTEGER NOT NULL,
    updated INTEGER NOT NULL,
    UNIQUE(trigger_id, firing_key)
);
CREATE INDEX IF NOT EXISTS trigger_firings_starting ON trigger_firings(id) WHERE state = 'starting';
CREATE INDEX IF NOT EXISTS trigger_firings_recent ON trigger_firings(trigger_id, created);
CREATE INDEX IF NOT EXISTS trigger_firings_root ON trigger_firings(root) WHERE root IS NOT NULL;
-- How far each named reader of the event log has handled it.
CREATE TABLE IF NOT EXISTS event_cursors (
    consumer TEXT PRIMARY KEY,
    seq INTEGER NOT NULL,
    updated INTEGER NOT NULL
) WITHOUT ROWID;
