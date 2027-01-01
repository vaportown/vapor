-- [field.project] Keep the original claim in field_entries. One renewal
-- stores a deadline and revision. Only an explicit release writes a done event.
CREATE TABLE IF NOT EXISTS field_renewals (
    seq INTEGER PRIMARY KEY,
    project TEXT NOT NULL,
    entry INTEGER NOT NULL REFERENCES field_entries(id),
    revision INTEGER NOT NULL CHECK (revision >= 2),
    at INTEGER NOT NULL,
    expires INTEGER NOT NULL,
    initial_expires INTEGER, -- Before revision 2, including on upgraded boards.
    UNIQUE(entry,revision)
);
-- Seek to a historical cutoff. The rowid (seq) breaks same-second ties.
CREATE INDEX IF NOT EXISTS field_renewal_at ON field_renewals(entry,at);
CREATE INDEX IF NOT EXISTS field_renewal_time ON field_renewals(project,at);
CREATE INDEX IF NOT EXISTS field_available_conflict ON field_entries(project,file,expires)
    WHERE kind='work' AND ended IS NULL;

CREATE TABLE IF NOT EXISTS field_workers (
    entry INTEGER PRIMARY KEY REFERENCES field_entries(id),
    worker TEXT NOT NULL
);

-- Hash both the scoped key and the exact operation. The reply needs only the
-- original entry numbers, in request order. Never copy record text here.
CREATE TABLE IF NOT EXISTS field_retries (
    scope BLOB PRIMARY KEY,
    request BLOB NOT NULL,
    entries TEXT NOT NULL
) WITHOUT ROWID;

-- Older standalone writers release by number, then append the done event.
-- They can release an original claim, but cannot have seen a later revision.
-- A writer that verifies the revision appends done first in the same transaction.
CREATE TRIGGER IF NOT EXISTS field_renewed_release BEFORE UPDATE OF ended ON field_entries
WHEN OLD.kind='work' AND OLD.ended IS NULL AND NEW.ended IS NOT NULL
  AND EXISTS (SELECT 1 FROM field_renewals WHERE entry=OLD.id)
  AND NOT EXISTS (SELECT 1 FROM field_changes WHERE entry=OLD.id AND op='done' AND at=NEW.ended)
BEGIN
    SELECT RAISE(ABORT,'Update Vapor to release this reservation with its current revision.');
END;
