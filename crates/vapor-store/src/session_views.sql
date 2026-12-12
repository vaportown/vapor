-- Local session view authority and compact projections. None of these tables are replicated.
CREATE TABLE IF NOT EXISTS _vapor_view_epoch(slot INTEGER PRIMARY KEY CHECK(slot=1), stamp TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS _vapor_view_grants(
    id TEXT PRIMARY KEY, host TEXT NOT NULL, project TEXT NOT NULL, instance TEXT NOT NULL,
    credential_hash TEXT, cursor TEXT NOT NULL
) WITHOUT ROWID;
CREATE UNIQUE INDEX IF NOT EXISTS idx_vapor_view_reader ON _vapor_view_grants(credential_hash);
CREATE TABLE IF NOT EXISTS _vapor_view_sources(
    task TEXT PRIMARY KEY, incarnation TEXT NOT NULL, live INTEGER NOT NULL,
    project TEXT NOT NULL, origin TEXT NOT NULL, state TEXT NOT NULL, updated INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS _vapor_view_members(
    id TEXT PRIMARY KEY, grant_id TEXT NOT NULL, task TEXT NOT NULL, incarnation TEXT NOT NULL,
    mode TEXT NOT NULL, name TEXT NOT NULL, project_label TEXT, status TEXT NOT NULL,
    revision TEXT NOT NULL, updated INTEGER NOT NULL, receipt TEXT UNIQUE,
    UNIQUE(grant_id,task)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_vapor_view_member_task ON _vapor_view_members(task);
CREATE INDEX IF NOT EXISTS idx_vapor_view_order ON _vapor_view_members(grant_id,updated DESC,id) WHERE receipt IS NULL;

-- Also catches SQLite REPLACE when recursive delete triggers are off.
CREATE TRIGGER IF NOT EXISTS vapor_view_task_insert AFTER INSERT ON core_tasks BEGIN
    DELETE FROM _vapor_view_sources WHERE task=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS vapor_view_task_delete AFTER DELETE ON core_tasks BEGIN
    DELETE FROM _vapor_view_sources WHERE task=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS vapor_view_task_update AFTER UPDATE ON core_tasks
WHEN EXISTS(SELECT 1 FROM _vapor_view_sources WHERE task=OLD.id)
BEGIN
    DELETE FROM _vapor_view_sources WHERE task=OLD.id AND
      (OLD.id IS NOT NEW.id OR OLD.deleted!=0 OR NEW.deleted!=0
       OR project IS NOT json_extract(NEW.record_json,'$.project')
       OR origin IS NOT coalesce('h:'||json_extract(NEW.record_json,'$.host_id'),
                                'd:'||substr(json_extract(NEW.field_hlcs_json,'$.id'),-16))
       OR json_extract(NEW.record_json,'$.state') IS NULL
       OR json_extract(NEW.record_json,'$.state') NOT IN ('launching','working','waiting','idle','exited','failed'));
    UPDATE _vapor_view_sources SET state=json_extract(NEW.record_json,'$.state'), updated=NEW.updated_at_secs
      WHERE task=NEW.id AND (state IS NOT json_extract(NEW.record_json,'$.state') OR updated!=NEW.updated_at_secs);
END;
CREATE TRIGGER IF NOT EXISTS vapor_view_source_deleted AFTER DELETE ON _vapor_view_sources BEGIN
    DELETE FROM _vapor_view_members WHERE task=OLD.task;
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS vapor_view_source_insert AFTER INSERT ON _vapor_view_sources BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS vapor_view_source_update AFTER UPDATE OF state,updated ON _vapor_view_sources BEGIN
    DELETE FROM _vapor_view_members WHERE task=NEW.task AND receipt IS NOT NULL AND status!=NEW.state;
    UPDATE _vapor_view_members
       SET revision=CASE WHEN status=NEW.state THEN revision ELSE 'v-'||lower(hex(randomblob(16))) END,
           status=NEW.state,updated=NEW.updated
     WHERE task=NEW.task AND mode='live' AND receipt IS NULL AND (status!=NEW.state OR updated!=NEW.updated);
END;
CREATE TRIGGER IF NOT EXISTS vapor_view_grant_insert AFTER INSERT ON _vapor_view_grants BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS vapor_view_grant_remove AFTER DELETE ON _vapor_view_grants BEGIN
    DELETE FROM _vapor_view_members WHERE grant_id=OLD.id;
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS vapor_view_grant_change AFTER UPDATE OF cursor ON _vapor_view_grants BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS vapor_view_member_change AFTER UPDATE ON _vapor_view_members
WHEN NEW.receipt IS NULL BEGIN
    UPDATE _vapor_view_grants SET cursor='c-'||lower(hex(randomblob(16))) WHERE id=NEW.grant_id;
END;
CREATE TRIGGER IF NOT EXISTS vapor_view_member_delete AFTER DELETE ON _vapor_view_members BEGIN
    UPDATE _vapor_view_grants SET cursor='c-'||lower(hex(randomblob(16))) WHERE id=OLD.grant_id AND OLD.receipt IS NULL;
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1 AND OLD.receipt IS NOT NULL;
END;
CREATE TRIGGER IF NOT EXISTS vapor_view_prepared AFTER INSERT ON _vapor_view_members BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS vapor_view_unused_capture AFTER DELETE ON _vapor_view_members BEGIN
    DELETE FROM _vapor_view_sources WHERE task=OLD.task AND live=0
      AND NOT EXISTS(SELECT 1 FROM _vapor_view_members WHERE task=OLD.task);
END;

-- The request stays spent even when its launch vanishes or a replica reuses the task ID.
-- No prompt, attachment path, or response is copied into this private index.
CREATE TABLE IF NOT EXISTS _vapor_dispatch_receipts(
    host TEXT NOT NULL, request_id TEXT NOT NULL, fingerprint TEXT NOT NULL,
    task TEXT NOT NULL, incarnation TEXT NOT NULL,
    PRIMARY KEY(host, request_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS vapor_dispatch_by_task ON _vapor_dispatch_receipts(task);
