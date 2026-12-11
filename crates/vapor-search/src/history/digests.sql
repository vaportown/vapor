CREATE TABLE IF NOT EXISTS digest_source (
    host TEXT NOT NULL,
    session TEXT NOT NULL,
    turn INTEGER NOT NULL CHECK(turn > 0),
    exchange TEXT NOT NULL,
    source_revision TEXT NOT NULL,
    member_hash TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation > 0),
    predecessor TEXT,
    digest_revision INTEGER,
    predecessor_revision INTEGER NOT NULL DEFAULT 0,
    chapter_first INTEGER,
    started INTEGER NOT NULL,
    project TEXT,
    PRIMARY KEY(host,session,turn),
    UNIQUE(host,session,exchange)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS digest_member (
    host TEXT NOT NULL,
    session TEXT NOT NULL,
    exchange TEXT NOT NULL,
    turn INTEGER NOT NULL,
    PRIMARY KEY(host,session,exchange),
    FOREIGN KEY(host,session,turn) REFERENCES digest_source(host,session,turn) ON DELETE CASCADE
) WITHOUT ROWID;
