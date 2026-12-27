-- Each assignment or review result has a separate receipt. Retire it when
-- the reviewer, owner, or result changes.
-- The session inbox queues the line. Its shorter retention cannot erase a read.
CREATE TABLE IF NOT EXISTS work_delivery (
    work INTEGER NOT NULL REFERENCES work_records(id),
    kind TEXT NOT NULL CHECK(kind IN ('review','transfer','result')),
    message TEXT NOT NULL UNIQUE,
    session TEXT NOT NULL,
    mission TEXT,
    opened INTEGER,
    PRIMARY KEY(work,kind)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS work_unread ON work_delivery(session) WHERE opened IS NULL;
