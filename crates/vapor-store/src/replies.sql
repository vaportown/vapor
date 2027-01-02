-- [sessions.open] Only opaque read receipts belong here.
CREATE TABLE IF NOT EXISTS reply_reads (
    id BLOB PRIMARY KEY CHECK (typeof(id) = 'blob' AND length(id) = 32),
    revision INTEGER NOT NULL CHECK (typeof(revision) = 'integer' AND revision > 0)
) WITHOUT ROWID;
