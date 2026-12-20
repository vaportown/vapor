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
SELECT c.local_seq, c.category, c.table_name, c.pk,
    CASE WHEN c.category<>0 THEN json_array(c.namespace,c.table_name,c.pk) END AS record,
    -- SQLite expands each reference to the category into a full key check.
    -- A simple CASE evaluates it once per source lookup.
    CASE c.category
    WHEN 0 THEN NULL
    WHEN 1 THEN CASE WHEN c.table_name='core_record_facets'
        THEN json_array('core','core_tasks',json_extract(c.pk,'$[1]'))
        ELSE json_array(c.namespace,c.table_name,c.pk) END
    WHEN 2 THEN CASE
        WHEN c.table_name IN ('posts','core_record_facets') THEN
            (SELECT json_array('plugin:forum','threads',thread_id) FROM plugin_forum__posts
             WHERE id=CASE c.table_name WHEN 'posts' THEN c.pk ELSE json_extract(c.pk,'$[1]') END)
        WHEN c.table_name='answer_revisions' THEN
            (SELECT json_array('plugin:forum','questions',question_id)
             FROM plugin_forum__answer_revisions WHERE id=c.pk)
        WHEN c.table_name='decisions' AND json_valid(c.envelope_json) THEN
            CASE WHEN json_extract(c.envelope_json,'$.answer_revision_id') IS NOT NULL THEN
                (SELECT json_array('plugin:forum','questions',question_id)
                 FROM plugin_forum__answer_revisions
                 WHERE id=json_extract(c.envelope_json,'$.answer_revision_id'))
            ELSE json_array(c.namespace,c.table_name,c.pk) END
        ELSE json_array(c.namespace,c.table_name,c.pk) END
    ELSE json_array(c.namespace,c.table_name,c.pk) END AS source
FROM _vapor_upload_categories c;

CREATE VIEW IF NOT EXISTS _vapor_upload_selection AS
SELECT q.local_seq, CASE WHEN q.source IS NULL THEN 0 ELSE q.category END AS category,
    p.local_seq AS parent, p.table_name AS parent_table,
    CASE WHEN q.category=2 AND q.table_name='core_record_facets' THEN
        (SELECT local_seq FROM _vapor_outbox WHERE namespace='plugin:forum'
         AND table_name='posts' AND pk=json_extract(q.pk,'$[1]')) END AS post,
    ((q.category & CASE WHEN q.local_seq<=g.through THEN g.queued ELSE g.future END)<>0
        AND q.source IS NOT NULL
        AND q.record NOT IN (SELECT record FROM _vapor_upload_skip)
        AND q.source NOT IN (SELECT record FROM _vapor_upload_skip)
        -- A reply, answer, or facet waits while its parent's own queued edit
        -- waits, so the relay never receives a child without its parent.
        -- A new title replaces the parent. A timestamp from a later
        -- reply leaves the reviewed parent in place (see keep_thread).
        AND (p.local_seq IS NULL OR
            (q.category & CASE WHEN p.local_seq<=g.through THEN g.queued ELSE g.future END)<>0)
        AND (q.local_seq<=g.through OR NOT EXISTS
            (SELECT 1 FROM _vapor_sync_conflicts WHERE rebase_seq=q.local_seq))) AS approved
FROM _vapor_upload_sources q JOIN _vapor_upload_grant g ON g.id=1
LEFT JOIN _vapor_outbox p ON q.source<>q.record
    AND p.namespace=json_extract(q.source,'$[0]')
    AND p.table_name=json_extract(q.source,'$[1]')
    AND p.pk=json_extract(q.source,'$[2]');

-- A deferred source keeps its approval but cannot accompany the child.
-- Coalescing can move a thread behind a whole page of its own posts. Let
-- the thread go first, then retry the posts against the remaining queue.
CREATE VIEW IF NOT EXISTS _vapor_upload_dispatch AS
SELECT r.local_seq, CASE WHEN s.parent_table='threads' THEN s.parent END AS thread, s.post
FROM _vapor_upload_ready r
CROSS JOIN _vapor_upload_selection s ON s.local_seq=r.local_seq
WHERE s.approved AND r.local_seq NOT IN (SELECT local_seq FROM _vapor_sync_deferred)
    AND (s.parent IS NULL OR (
        s.parent IN (SELECT local_seq FROM _vapor_upload_ready)
        AND s.parent NOT IN (SELECT local_seq FROM _vapor_sync_deferred)
        AND (s.parent_table<>'threads' OR s.parent<r.local_seq)))
    AND (s.post IS NULL OR (
        -- A facet follows both the post and its thread, even if a
        -- coalesced timestamp put the thread between them.
        (s.parent IS NULL OR s.parent<s.post)
        AND s.post<r.local_seq AND s.post IN (SELECT local_seq FROM _vapor_upload_ready)
        AND s.post NOT IN (SELECT local_seq FROM _vapor_sync_deferred)));
