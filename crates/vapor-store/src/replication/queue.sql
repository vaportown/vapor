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

-- A preview covers the edits at or below its sequence high-water, and `seen`
-- is the highest one issued. An edit queued later belongs to no preview, so
-- it leaves each one valid. An in-place repair or a reused sequence at or
-- below `seen` changes what a preview counted. Invalidate every preview and
-- withhold any previously reviewed version of that record.
CREATE TRIGGER IF NOT EXISTS trg_upload_repair AFTER UPDATE ON _vapor_outbox
WHEN EXISTS (SELECT 1 FROM _vapor_upload_grant)
BEGIN
    UPDATE _vapor_upload_grant SET changes=changes+1
        WHERE OLD.local_seq<=seen OR NEW.local_seq<=seen;
    INSERT OR IGNORE INTO _vapor_upload_skip
        SELECT json_array(NEW.namespace,NEW.table_name,NEW.pk) FROM _vapor_upload_grant
        WHERE OLD.local_seq<=through OR NEW.local_seq<=through;
    -- A withheld edit cannot be sent, so it leaves the scheduling index.
    DELETE FROM _vapor_upload_ready WHERE local_seq IN (OLD.local_seq,NEW.local_seq)
        AND EXISTS (SELECT 1 FROM _vapor_upload_grant
            WHERE OLD.local_seq<=through OR NEW.local_seq<=through);
END;
CREATE TRIGGER IF NOT EXISTS trg_upload_reuse AFTER INSERT ON _vapor_outbox
WHEN EXISTS (SELECT 1 FROM _vapor_upload_grant)
BEGIN
    INSERT OR IGNORE INTO _vapor_upload_skip
        SELECT json_array(NEW.namespace,NEW.table_name,NEW.pk) FROM _vapor_upload_grant
        WHERE NEW.local_seq<=through;
    UPDATE _vapor_upload_grant SET changes=changes+1 WHERE NEW.local_seq<=seen;
END;

-- Category bits are UploadKind in replication/uploads.rs. Unknown tables and
-- malformed facet keys have no bit. Each queue operation has one category.
CREATE VIEW IF NOT EXISTS _vapor_upload_categories AS
SELECT local_seq, namespace, table_name, pk, envelope_json,
    CASE
    WHEN local_seq<=0 OR typeof(pk)<>'text' OR length(CAST(pk AS BLOB)) NOT BETWEEN 1 AND 1024
        OR op NOT IN ('upsert','delete') THEN 0
    WHEN namespace='core' AND table_name='core_tasks' THEN 1
    WHEN namespace='plugin:forum' AND table_name IN
        ('threads','posts','tasks','questions','decisions','answer_revisions') THEN 2
    WHEN namespace='core' AND table_name='core_plugins' THEN 4
    WHEN namespace='core' AND table_name='core_record_facets'
        AND length(CAST(pk AS BLOB))<=320 AND json_valid(pk) THEN
        CASE WHEN json_array_length(pk)=3 AND json_type(pk,'$[1]')='text'
            AND json_type(pk,'$[2]')='text'
            AND length(CAST(json_extract(pk,'$[1]') AS BLOB)) BETWEEN 1 AND 192
            AND length(CAST(json_extract(pk,'$[2]') AS BLOB)) BETWEEN 1 AND 96
            AND pk=json_array(json_extract(pk,'$[0]'),
                json_extract(pk,'$[1]'),json_extract(pk,'$[2]')) THEN
            CASE json_extract(pk,'$[0]') WHEN 'session' THEN 1 WHEN 'forum_post' THEN 2
                WHEN 'account' THEN 4 WHEN 'project' THEN 4 ELSE 0 END
        ELSE 0 END
    ELSE 0 END AS category
FROM _vapor_outbox;

-- A new decision can repeat the text of a skipped question as its title.
-- Apply holds to the source record as well as the individual edit. Look
-- up the immutable answer and post locally. Orphaned children stay local.
CREATE VIEW IF NOT EXISTS _vapor_upload_sources AS
SELECT c.local_seq, c.category,
    CASE WHEN c.category<>0 THEN json_array(c.namespace,c.table_name,c.pk) END AS record,
    CASE
    WHEN c.category=0 THEN NULL
    WHEN c.category=1 AND c.table_name='core_record_facets'
        THEN json_array('core','core_tasks',json_extract(c.pk,'$[1]'))
    WHEN c.category=2 AND c.table_name IN ('posts','core_record_facets') THEN
        (SELECT json_array('plugin:forum','threads',thread_id) FROM plugin_forum__posts
         WHERE id=CASE c.table_name WHEN 'posts' THEN c.pk ELSE json_extract(c.pk,'$[1]') END)
    WHEN c.category=2 AND c.table_name='answer_revisions' THEN
        (SELECT json_array('plugin:forum','questions',question_id)
         FROM plugin_forum__answer_revisions WHERE id=c.pk)
    WHEN c.category=2 AND c.table_name='decisions' AND json_valid(c.envelope_json) THEN
        CASE WHEN json_extract(c.envelope_json,'$.answer_revision_id') IS NOT NULL THEN
            (SELECT json_array('plugin:forum','questions',question_id)
             FROM plugin_forum__answer_revisions
             WHERE id=json_extract(c.envelope_json,'$.answer_revision_id'))
        ELSE json_array(c.namespace,c.table_name,c.pk) END
    ELSE json_array(c.namespace,c.table_name,c.pk) END AS source
FROM _vapor_upload_categories c;

CREATE VIEW IF NOT EXISTS _vapor_upload_selection AS
SELECT q.local_seq, CASE WHEN q.source IS NULL THEN 0 ELSE q.category END AS category,
    ((q.category & CASE WHEN q.local_seq<=g.through THEN g.queued ELSE g.future END)<>0
        AND q.source IS NOT NULL
        AND q.record NOT IN (SELECT record FROM _vapor_upload_skip)
        AND q.source NOT IN (SELECT record FROM _vapor_upload_skip)
        -- A reply, answer, or facet waits while its parent's own queued edit
        -- waits, so the relay never receives a child without its parent.
        -- The store keeps no record of what the relay holds, so the wait
        -- also applies when an earlier form of the parent was sent: a reply
        -- queued after a choice of queued edits alone moves its thread past
        -- the choice and holds that thread's replies until the next choice.
        AND NOT EXISTS (SELECT 1 FROM _vapor_outbox p
            WHERE q.source<>q.record AND p.local_seq<>q.local_seq
            AND p.namespace=json_extract(q.source,'$[0]')
            AND p.table_name=json_extract(q.source,'$[1]')
            AND p.pk=json_extract(q.source,'$[2]')
            AND (q.category & CASE WHEN p.local_seq<=g.through THEN g.queued ELSE g.future END)=0)
        AND (q.local_seq<=g.through OR NOT EXISTS
            (SELECT 1 FROM _vapor_sync_conflicts WHERE rebase_seq=q.local_seq))) AS approved
FROM _vapor_upload_sources q JOIN _vapor_upload_grant g ON g.id=1;

CREATE VIEW IF NOT EXISTS _vapor_upload_dispatch AS
SELECT r.local_seq FROM _vapor_upload_ready r
CROSS JOIN _vapor_upload_selection s ON s.local_seq=r.local_seq
WHERE s.approved AND r.local_seq NOT IN (SELECT local_seq FROM _vapor_sync_deferred);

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
