-- Flags follow the exact queued revision. A replacement receives a new sequence.
CREATE TABLE IF NOT EXISTS _vapor_sync_flags (
    local_seq INTEGER PRIMARY KEY REFERENCES _vapor_outbox(local_seq) ON DELETE CASCADE,
    compact INTEGER NOT NULL DEFAULT 0,
    deferred_group INTEGER
);

-- The first desktop exchange adopts review with both sets empty. Each decision
-- replaces the entire policy. The sequence ceiling separates the queued edits
-- from future ones, even when the last sent row has left the outbox.
CREATE TABLE IF NOT EXISTS _vapor_upload_grant (
    id INTEGER PRIMARY KEY CHECK(id=1),
    binding TEXT,
    generation TEXT NOT NULL DEFAULT (hex(randomblob(32))),
    changes INTEGER NOT NULL DEFAULT 0 CHECK(typeof(changes)='integer'),
    through INTEGER NOT NULL DEFAULT 0 CHECK(through>=0),
    seen INTEGER NOT NULL DEFAULT 0,
    queued INTEGER NOT NULL DEFAULT 0 CHECK(queued BETWEEN 0 AND 7),
    future INTEGER NOT NULL DEFAULT 0 CHECK(future BETWEEN 0 AND 7)
);

-- A replacement carries the full row. Keep a skipped record local across
-- coalescing, deferred retries, and restarts, until the next decision.
CREATE TABLE IF NOT EXISTS _vapor_upload_skip (
    record TEXT PRIMARY KEY
) WITHOUT ROWID;

-- A scheduling index, never authority. A skipped backlog must not be walked
-- at every poll. Every read from this index rechecks the current selection.
CREATE TABLE IF NOT EXISTS _vapor_upload_ready (
    local_seq INTEGER PRIMARY KEY REFERENCES _vapor_outbox(local_seq) ON DELETE CASCADE
);

-- One small receipt per missing icon in this account. Keep neither payloads
-- nor session identifiers. Repeated pages do not restart the retry timer.
CREATE TABLE IF NOT EXISTS _vapor_icon_repairs (
    source TEXT NOT NULL CHECK(length(source)=64),
    sha256 TEXT NOT NULL CHECK(length(sha256)=64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    retry_at_ms INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts BETWEEN 0 AND 11),
    PRIMARY KEY(source,sha256)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_icon_repairs_due ON _vapor_icon_repairs(source,retry_at_ms);

-- Keep a bounded receipt history. A conflict keeps its original, scrubbed mutation
-- independently of this history and of any newer edits to the same row.
CREATE TABLE IF NOT EXISTS _vapor_sync_receipts (
    local_seq INTEGER PRIMARY KEY,
    status TEXT NOT NULL,
    server_seq INTEGER NOT NULL,
    fence INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS _vapor_sync_conflicts (
    local_seq INTEGER PRIMARY KEY,
    namespace TEXT NOT NULL,
    table_name TEXT NOT NULL,
    pk TEXT NOT NULL,
    reason TEXT NOT NULL,
    server_seq INTEGER NOT NULL,
    fence INTEGER NOT NULL,
    op_json TEXT NOT NULL,
    title_base TEXT,
    rebase_seq INTEGER UNIQUE
);
CREATE INDEX IF NOT EXISTS idx_sync_conflicts_row
    ON _vapor_sync_conflicts(namespace, table_name, pk);

-- Retain the title stamp from before the first local edit, even if the outbox
-- coalesces several changes. A restored v1 edit has no base and cannot auto-rebase.
CREATE TABLE IF NOT EXISTS _vapor_claim_title_base (
    pk TEXT PRIMARY KEY,
    stamp TEXT
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS trg_claim_title_base BEFORE UPDATE OF title ON plugin_forum__tasks
WHEN NEW.title <> OLD.title AND (SELECT suppress FROM _vapor_sync_suppress WHERE id=1)=0
    AND json_extract(NEW.envelope_json, '$.claim_protocol') IS NULL
    AND NOT EXISTS (SELECT 1 FROM _vapor_claim_title_base WHERE pk=OLD.id)
BEGIN
    INSERT OR IGNORE INTO _vapor_claim_title_base(pk, stamp) VALUES(OLD.id, (
        SELECT stamp FROM _vapor_forum_fields
        WHERE table_name='tasks' AND pk=OLD.id AND field='title'
    ));
END;
