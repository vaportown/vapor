-- Number attempts when they start. A late finish cannot outrank a newer failure.
CREATE TABLE IF NOT EXISTS field_attempts (
    number INTEGER PRIMARY KEY,
    project TEXT NOT NULL,
    worktree TEXT NOT NULL,
    topic TEXT NOT NULL,
    revision TEXT NOT NULL,
    clean INTEGER NOT NULL,
    digest TEXT NOT NULL,
    decision INTEGER REFERENCES field_entries(id),
    author TEXT,
    started INTEGER NOT NULL,
    finished INTEGER,
    outcome TEXT NOT NULL DEFAULT 'incomplete' CHECK(outcome IN ('incomplete','failed','passed')),
    failed_case TEXT
);
CREATE INDEX IF NOT EXISTS field_attempt_order ON field_attempts(project,topic,number DESC);
