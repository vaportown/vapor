-- Only authored records. A chapter reference stores no words from the chapter.
CREATE TABLE IF NOT EXISTS field_entries (
    id INTEGER PRIMARY KEY,
    project TEXT NOT NULL,
    session TEXT,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('decision','note','work')),
    topic TEXT NOT NULL,
    file TEXT,
    source TEXT,
    body TEXT NOT NULL,
    replaces INTEGER REFERENCES field_entries(id),
    expires INTEGER,
    ended INTEGER
);
CREATE UNIQUE INDEX IF NOT EXISTS field_decision ON field_entries(project,topic)
    WHERE kind='decision' AND ended IS NULL;
CREATE INDEX IF NOT EXISTS field_topic ON field_entries(project,topic,id DESC);
CREATE INDEX IF NOT EXISTS field_file ON field_entries(project,file,id DESC);
CREATE INDEX IF NOT EXISTS field_source ON field_entries(project,source,id DESC);
CREATE INDEX IF NOT EXISTS field_recent ON field_entries(project,id DESC);
-- Active work first, then decisions and notes. Stop at a page of matches
-- without sorting the project's entire history on every board read.
CREATE INDEX IF NOT EXISTS field_board_order
    ON field_entries(project,(kind='work') DESC,kind,id DESC);
-- A correction of the system clock must not put a new change before a
-- committed write, replacement, or finish. Expiry is a future deadline.
CREATE INDEX IF NOT EXISTS field_latest
    ON field_entries(project,coalesce(ended,at) DESC);
-- [field.project] Seek past elapsed deadlines without visiting finished work.
CREATE INDEX IF NOT EXISTS field_active ON field_entries(project,expires)
    WHERE kind='work' AND ended IS NULL;

-- Row numbers and absolute project paths are local. Give each board and
-- committed change a separate identity. Keep the text only in field_entries.
CREATE TABLE IF NOT EXISTS field_boards (
    project TEXT PRIMARY KEY NOT NULL,
    board TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16))))
);
CREATE TABLE IF NOT EXISTS field_changes (
    seq INTEGER PRIMARY KEY,
    event TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    entry INTEGER NOT NULL REFERENCES field_entries(id),
    op TEXT NOT NULL CHECK (op IN ('write','done')),
    author TEXT,
    at INTEGER NOT NULL,
    UNIQUE (entry, op)
);

-- A replacement is one change pointing at its predecessor through replaces.
-- Work expires by its deadline. Only an explicit finish needs a second event.
CREATE TRIGGER IF NOT EXISTS field_written AFTER INSERT ON field_entries
BEGIN
    INSERT INTO field_boards(project) VALUES(NEW.project) ON CONFLICT(project) DO NOTHING;
    INSERT INTO field_changes(entry,op,author,at) VALUES(NEW.id,'write',NEW.session,NEW.at);
END;

-- Adopt boards created by a development build before the journal.
INSERT INTO field_boards(project) SELECT DISTINCT project FROM field_entries WHERE true
    ON CONFLICT(project) DO NOTHING;
INSERT INTO field_changes(entry,op,author,at)
    SELECT id,'write',session,at FROM field_entries AS e
    WHERE NOT EXISTS (SELECT 1 FROM field_changes WHERE entry=e.id AND op='write')
    ORDER BY id;
INSERT INTO field_changes(entry,op,at)
    SELECT id,'done',ended FROM field_entries AS e
    WHERE kind='work' AND ended IS NOT NULL
    AND NOT EXISTS (SELECT 1 FROM field_changes WHERE entry=e.id AND op='done')
    ORDER BY ended,id;
