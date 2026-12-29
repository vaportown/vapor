-- Landings (pull requests `vapord` watches until they merge) and the messages it
-- holds for a session's wrapper to type.
CREATE TABLE IF NOT EXISTS landing_preferences (
    host TEXT NOT NULL,
    repository_url TEXT NOT NULL,
    base TEXT NOT NULL,
    preference TEXT NOT NULL,
    PRIMARY KEY(host, repository_url, base)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS landings (
    id TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    -- owner/name
    repo TEXT NOT NULL,
    pr INTEGER NOT NULL CHECK(pr > 0),
    url TEXT NOT NULL,
    -- Whether to queue the merge once the required checks pass. A zero
    -- from 0.7.85 overrides both person_merge and the sessions' wants_merge.
    merge INTEGER NOT NULL CHECK(merge IN (0, 1)),
    -- A merge requires both fields to match the current pull request.
    reviewed_head TEXT,
    reviewed_base TEXT,
    -- The wire name of the phase. Not checked here, so a later build can add one.
    phase TEXT NOT NULL,
    -- The head commit the checks were last read for.
    head_sha TEXT,
    -- The head commit a merge was last queued for.
    merge_sha TEXT,
    -- The enable event returned by GitHub for this request.
    merge_event TEXT DEFAULT NULL,
    -- First failure identifies the warning. Only failed attempts count.
    recall_started INTEGER DEFAULT NULL,
    recall_failures INTEGER NOT NULL DEFAULT 0,
    -- One warning per uninterrupted stay in the merge queue. A restart
    -- between assigning the ID and posting must reuse the same ID.
    queue_warning TEXT,
    queue_published INTEGER NOT NULL DEFAULT 0,
    -- What the landing reducer remembers between polls.
    state_json TEXT NOT NULL,
    created INTEGER NOT NULL,
    updated INTEGER NOT NULL,
    -- When to read the forge next, in seconds. NULL once the landing is over.
    next_poll INTEGER,
    -- A person can wait without registering a session.
    person_watch INTEGER NOT NULL DEFAULT 0,
    person_merge INTEGER NOT NULL DEFAULT 0,
    -- A session can leave while a registration waits on GitHub.
    withdrawals INTEGER NOT NULL DEFAULT 0,
    UNIQUE(host, repo, pr)
);
CREATE INDEX IF NOT EXISTS landings_due ON landings(host, next_poll) WHERE next_poll IS NOT NULL;
-- The session records registered on a landing, with the wrapper session each ran as.
CREATE TABLE IF NOT EXISTS landing_sessions (
    landing_id TEXT NOT NULL,
    session TEXT NOT NULL,
    wrapper_session TEXT,
    registered INTEGER NOT NULL,
    muted INTEGER NOT NULL DEFAULT 0,
    wants_merge INTEGER NOT NULL DEFAULT 0,
    -- Review warnings through this withdrawal predate this registration or approval.
    reviewed_through INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(landing_id, session)
) WITHOUT ROWID;
-- The waiter gets first chance to acknowledge a line. A restart loses
-- the lease, so the supervisor moves the line to the wrapper's inbox.
CREATE TABLE IF NOT EXISTS landing_wait_messages (
    host TEXT NOT NULL,
    landing_id TEXT NOT NULL,
    session TEXT NOT NULL,
    wrapper_session TEXT NOT NULL,
    message_id TEXT NOT NULL,
    text TEXT NOT NULL,
    seq INTEGER NOT NULL,
    merge_only INTEGER NOT NULL,
    created INTEGER NOT NULL,
    PRIMARY KEY(landing_id, session, message_id)
);
-- One row per message. The id is the sender's key: a message stored twice under
-- one key is sent once.
CREATE TABLE IF NOT EXISTS session_inbox (
    id TEXT PRIMARY KEY,
    -- The session record the message is for.
    session TEXT NOT NULL,
    -- The wrapper session that claims and types it.
    wrapper_session TEXT NOT NULL,
    text TEXT NOT NULL,
    source TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('queued', 'claimed', 'delivered', 'failed')),
    created INTEGER NOT NULL,
    claimed_at INTEGER,
    settled_at INTEGER,
    outcome TEXT
);
CREATE INDEX IF NOT EXISTS session_inbox_waiting ON session_inbox(wrapper_session, created)
    WHERE state IN ('queued', 'claimed');
CREATE INDEX IF NOT EXISTS session_inbox_created ON session_inbox(created);
CREATE INDEX IF NOT EXISTS session_inbox_session ON session_inbox(session, created);
-- The wrapper sessions that asked for their messages at least once. A wrapper
-- from before the inbox never asks, so a message for it would reach nobody.
CREATE TABLE IF NOT EXISTS session_inbox_readers (
    wrapper_session TEXT PRIMARY KEY,
    -- When the daemon last recorded it, in seconds.
    seen INTEGER NOT NULL
) WITHOUT ROWID;
