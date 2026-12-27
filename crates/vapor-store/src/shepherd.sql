-- Additive host-local tables for courteous session messaging metadata
-- (session_inbox_meta), pull request shepherding (tracked_prs), and durable
-- revival packets (pr_revivals).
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
CREATE INDEX IF NOT EXISTS session_inbox_meta_created
    ON session_inbox_meta(created);

CREATE TABLE IF NOT EXISTS tracked_prs (
    id TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    forge TEXT NOT NULL DEFAULT 'github',
    forge_host TEXT NOT NULL DEFAULT '',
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
    last_review_notified_at INTEGER NOT NULL DEFAULT 0,
    followup_json TEXT,
    created_at_secs INTEGER NOT NULL,
    updated_at_secs INTEGER NOT NULL,
    UNIQUE(host, forge, forge_host, repo, pr)
);
CREATE INDEX IF NOT EXISTS tracked_prs_host_state ON tracked_prs(host, state, updated_at_secs);

CREATE TABLE IF NOT EXISTS pr_revivals (
    event_key TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    repo TEXT NOT NULL,
    pr INTEGER NOT NULL CHECK(pr > 0),
    packet_json TEXT NOT NULL,
    created_at_secs INTEGER NOT NULL,
    acked_at_secs INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS pr_revivals_host_open
    ON pr_revivals(host, acked_at_secs, created_at_secs);
