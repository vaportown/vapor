-- Additive host-local tables for courteous session messaging metadata
-- (session_inbox_meta) and pull request shepherding (tracked_prs).
-- Older daemons ignore these tables cleanly, and session_inbox's own schema
-- remains untouched for mission_effects compatibility.
CREATE TABLE IF NOT EXISTS session_inbox_meta (
    message_id TEXT PRIMARY KEY,
    from_session TEXT,
    correlation_id TEXT,
    delivery_mode TEXT NOT NULL DEFAULT 'main_turn',
    expects_reply INTEGER NOT NULL DEFAULT 0 CHECK(expects_reply IN (0, 1)),
    reply_to_id TEXT,
    created INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS session_inbox_meta_corr
    ON session_inbox_meta(correlation_id)
    WHERE correlation_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS tracked_prs (
    id TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    repo TEXT NOT NULL,
    pr INTEGER NOT NULL CHECK(pr > 0),
    url TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'internal',
    origin_session TEXT,
    head_sha TEXT NOT NULL DEFAULT '',
    is_draft INTEGER NOT NULL DEFAULT 0 CHECK(is_draft IN (0, 1)),
    conflicting INTEGER NOT NULL DEFAULT 0 CHECK(conflicting IN (0, 1)),
    checks_failed INTEGER NOT NULL DEFAULT 0 CHECK(checks_failed IN (0, 1)),
    state TEXT NOT NULL DEFAULT 'open',
    last_action TEXT NOT NULL DEFAULT 'none',
    last_notified_key TEXT,
    followup_json TEXT,
    created_at_secs INTEGER NOT NULL,
    updated_at_secs INTEGER NOT NULL,
    UNIQUE(host, repo, pr)
);
CREATE INDEX IF NOT EXISTS tracked_prs_host_state ON tracked_prs(host, state, updated_at_secs);
