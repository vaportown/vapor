-- Session monitors owned by vapord that survive harness switches and daemon restarts.
CREATE TABLE IF NOT EXISTS session_monitors (
    id                   TEXT PRIMARY KEY,
    host                 TEXT NOT NULL,
    session_id           TEXT NOT NULL,
    kind                 TEXT NOT NULL,
    target_json          TEXT NOT NULL,
    phase                TEXT NOT NULL,
    label                TEXT NOT NULL DEFAULT '',
    prompt               TEXT NOT NULL DEFAULT '',
    dedup_key            TEXT,
    interval_secs        INTEGER NOT NULL,
    checks_fired         INTEGER NOT NULL DEFAULT 0,
    max_checks           INTEGER NOT NULL DEFAULT 1,
    created_at_secs      INTEGER NOT NULL,
    updated_at_secs      INTEGER NOT NULL,
    next_check_at_secs   INTEGER,
    expires_at_secs      INTEGER NOT NULL,
    last_checked_at_secs INTEGER,
    last_status          TEXT,
    last_conclusion      TEXT,
    last_error           TEXT,
    consecutive_errors   INTEGER NOT NULL DEFAULT 0,
    pending_message_id   TEXT,
    detail               TEXT
);
CREATE INDEX IF NOT EXISTS session_monitors_due
    ON session_monitors(host, next_check_at_secs)
    WHERE phase = 'active' AND next_check_at_secs IS NOT NULL;
CREATE INDEX IF NOT EXISTS session_monitors_session
    ON session_monitors(host, session_id, created_at_secs DESC);
CREATE UNIQUE INDEX IF NOT EXISTS session_monitors_active_key
    ON session_monitors(host, session_id, dedup_key)
    WHERE phase = 'active' AND dedup_key IS NOT NULL;
-- Includes attempts whose deadline is invisible to an older scheduler.
CREATE INDEX IF NOT EXISTS session_monitors_active_host
    ON session_monitors(host) WHERE phase = 'active';
