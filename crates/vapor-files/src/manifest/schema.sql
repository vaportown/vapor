-- Local whole-file metadata. Older daemons ignore these tables. No sync triggers.
CREATE TABLE IF NOT EXISTS file_manifest (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    bytes INTEGER NOT NULL CHECK(bytes >= 0),
    metadata TEXT NOT NULL,
    trash_cycle INTEGER,
    purged_at INTEGER,
    CHECK(purged_at IS NULL OR trash_cycle IS NOT NULL)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS file_manifest_digest ON file_manifest(json_extract(metadata,'$.sha256'));
CREATE INDEX IF NOT EXISTS file_manifest_listing ON file_manifest(kind,id);
CREATE TABLE IF NOT EXISTS file_holder (
    file_id TEXT NOT NULL REFERENCES file_manifest(id),
    holder TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0,1)),
    PRIMARY KEY(file_id,holder)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS file_by_holder ON file_holder(holder,file_id);
CREATE TABLE IF NOT EXISTS file_pin (
    file_id TEXT NOT NULL REFERENCES file_manifest(id),
    host TEXT NOT NULL,
    PRIMARY KEY(file_id,host)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS file_retention_rule (
    name TEXT PRIMARY KEY NOT NULL,
    setting TEXT NOT NULL,
    description TEXT NOT NULL,
    enabled INTEGER NOT NULL CHECK(enabled IN (0,1))
) WITHOUT ROWID;
-- Every transition into trash creates a fresh cycle, even within the same second.
CREATE TABLE IF NOT EXISTS file_trash (
    cycle INTEGER PRIMARY KEY AUTOINCREMENT,
    file_id TEXT NOT NULL REFERENCES file_manifest(id),
    at INTEGER NOT NULL CHECK(at >= 0),
    actor TEXT NOT NULL,
    host TEXT NOT NULL,
    rule TEXT,
    notice_id TEXT,
    noticed_at INTEGER,
    CHECK((notice_id IS NULL) = (noticed_at IS NULL))
);
CREATE INDEX IF NOT EXISTS file_trash_recent ON file_trash(at,cycle);
CREATE TABLE IF NOT EXISTS file_purge_pause (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    confirmed_through INTEGER NOT NULL DEFAULT 0,
    paused_through INTEGER,
    files INTEGER NOT NULL DEFAULT 0,
    bytes INTEGER NOT NULL DEFAULT 0,
    actor TEXT,
    host TEXT
);
INSERT OR IGNORE INTO file_purge_pause(singleton) VALUES(1);
-- Captured when a mass deletion pauses. The passage of time never acknowledges it.
CREATE TABLE IF NOT EXISTS file_pause_member (
    file_id TEXT PRIMARY KEY NOT NULL,
    cycle INTEGER NOT NULL
) WITHOUT ROWID;
-- Each authenticated logical admission is charged once per UTC day. Receipts
-- survive trash and restoration; deleting a row cannot free the daily allowance.
CREATE TABLE IF NOT EXISTS file_admission (
    day INTEGER NOT NULL CHECK(day >= 0),
    host TEXT NOT NULL,
    actor TEXT NOT NULL,
    file_id TEXT NOT NULL REFERENCES file_manifest(id),
    bytes INTEGER NOT NULL CHECK(bytes >= 0),
    PRIMARY KEY(day,host,actor,file_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS file_admission_by_actor ON file_admission(day,actor);
