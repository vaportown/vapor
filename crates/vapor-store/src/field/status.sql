-- [field.project] New entries advance the board's last id. An edit can
-- happen in the same second without inserting an entry. Index just the
-- latest edit of each affected entry, including edits by older clients.
-- Keep one small identity for each edit. After a restore the same sequence
-- can name a different change. Old cursors need the original identity even
-- after another renewal overwrites the latest edit for their reservation.
CREATE TABLE IF NOT EXISTS field_edit_ids (
    seq INTEGER PRIMARY KEY,
    event BLOB NOT NULL
);
-- Before the trigger existed, a release could leave the last write unchanged.
-- Use sequence zero to distinguish backups upgraded independently. Copies
-- made after installation inherit this identity together with their history.
INSERT OR IGNORE INTO field_edit_ids(seq,event) VALUES(0,randomblob(16));
CREATE TABLE IF NOT EXISTS field_edits (
    entry INTEGER PRIMARY KEY REFERENCES field_entries(id),
    project TEXT NOT NULL,
    seq INTEGER NOT NULL REFERENCES field_edit_ids(seq),
    UNIQUE(project,seq)
);
CREATE TRIGGER IF NOT EXISTS field_edited AFTER UPDATE OF ended,expires ON field_entries
BEGIN
    INSERT INTO field_edit_ids(event) VALUES(randomblob(16));
    INSERT INTO field_edits(entry,project,seq)
    VALUES (NEW.id, NEW.project, last_insert_rowid())
    ON CONFLICT(entry) DO UPDATE SET seq=excluded.seq;
END;

-- A file can have years of notes and expired reservations but no decision.
CREATE INDEX IF NOT EXISTS field_current_file ON field_entries(project,file,id DESC)
    WHERE kind='decision' AND ended IS NULL;
CREATE INDEX IF NOT EXISTS field_notes_file ON field_entries(project,file,id DESC)
    WHERE kind='note' AND file IS NOT NULL;
