-- The event log. It is host-local like the mission tables: nothing here feeds the
-- replication outbox, and other hosts read it through this host's daemon.
-- Additive only: an older daemon that opens this file ignores these tables.
CREATE TABLE IF NOT EXISTS events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT,
    source TEXT NOT NULL,
    type TEXT NOT NULL,
    class TEXT NOT NULL CHECK(class IN ('fact', 'state')),
    time INTEGER NOT NULL,
    received INTEGER NOT NULL,
    host TEXT NOT NULL,
    subject TEXT NOT NULL,
    session TEXT,
    mission TEXT,
    harness TEXT,
    project TEXT,
    cause INTEGER,
    depth INTEGER NOT NULL DEFAULT 0,
    trust TEXT NOT NULL,
    verified TEXT,
    data TEXT NOT NULL,
    UNIQUE(source, id)
);
CREATE INDEX IF NOT EXISTS events_type ON events(type, seq);
CREATE INDEX IF NOT EXISTS events_subject ON events(subject, seq);
CREATE INDEX IF NOT EXISTS events_received ON events(received, seq);
CREATE INDEX IF NOT EXISTS events_session ON events(session, seq) WHERE session IS NOT NULL;
CREATE INDEX IF NOT EXISTS events_mission ON events(mission, seq) WHERE mission IS NOT NULL;
CREATE INDEX IF NOT EXISTS events_harness ON events(harness, seq) WHERE harness IS NOT NULL;
CREATE INDEX IF NOT EXISTS events_project ON events(project, seq) WHERE project IS NOT NULL;
-- State rows by subject, for retention's "is this the newest state row" test; the
-- list must match KEPT_STATE in events.rs word for word for SQLite to use it.
CREATE INDEX IF NOT EXISTS events_state ON events(subject, seq)
    WHERE type IN ('harness.updated', 'harness.removed', 'session.updated', 'session.removed');
-- Identities a producer gave its events. They outlive pruned rows, so a producer
-- that re-sends an old change after retention removed it records nothing.
CREATE TABLE IF NOT EXISTS event_ids (
    source TEXT NOT NULL,
    id TEXT NOT NULL,
    seen INTEGER NOT NULL,
    PRIMARY KEY(source, id)
) WITHOUT ROWID;
-- The identity of this log, made once. A reader whose position came from another
-- log (this file was deleted and created again) sees it change.
INSERT OR IGNORE INTO _vapor_meta(key, value) VALUES ('events_log_id', lower(hex(randomblob(16))));
