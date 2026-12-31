-- A handoff can commit without the next login ever answering.
CREATE TABLE IF NOT EXISTS session_limit_history (
    session_id TEXT NOT NULL,
    seen_at_secs INTEGER NOT NULL,
    account_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    kind TEXT CHECK (kind IN ('session', 'week', 'model')),
    model TEXT,
    effort TEXT,
    action TEXT NOT NULL DEFAULT 'nothing'
        CHECK (action IN ('nothing', 'claimed_reset', 'moved', 'changed_client', 'waited')),
    moved_at_secs INTEGER,
    next_account_id TEXT,
    next_provider TEXT,
    next_model TEXT,
    next_effort TEXT,
    first_answer_at_secs INTEGER,
    outcome TEXT CHECK (outcome IN ('went_on', 'stood', 'person_stepped_in', 'closed')),
    person_typed INTEGER NOT NULL DEFAULT 0 CHECK (person_typed IN (0, 1)),
    PRIMARY KEY (session_id, seen_at_secs, account_id)
);

-- While a session waits, its client can report the same limit again and again.
CREATE UNIQUE INDEX IF NOT EXISTS idx_session_limit_waiting
    ON session_limit_history(session_id, account_id)
    WHERE moved_at_secs IS NULL AND outcome IS NULL;
CREATE INDEX IF NOT EXISTS idx_session_limit_seen ON session_limit_history(seen_at_secs);
CREATE INDEX IF NOT EXISTS idx_session_limit_unanswered
    ON session_limit_history(moved_at_secs) WHERE outcome IS NULL;
-- Charts include completed switches as well as those awaiting an answer.
CREATE INDEX IF NOT EXISTS idx_session_limit_fuel
    ON session_limit_history(moved_at_secs DESC, session_id)
    WHERE action IN ('moved','changed_client');
