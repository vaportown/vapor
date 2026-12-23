-- Which session a launch request started. The first version to have these tables also used
-- them for views that it shared, and it can still open this database, so they keep their names,
-- their columns, and the exact text of their triggers.
CREATE TABLE IF NOT EXISTS _vapor_view_sources(
    task TEXT PRIMARY KEY, incarnation TEXT NOT NULL, live INTEGER NOT NULL,
    project TEXT NOT NULL, origin TEXT NOT NULL, state TEXT NOT NULL, updated INTEGER NOT NULL
) WITHOUT ROWID;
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
-- The request stays spent even when its launch vanishes or a replica reuses the task ID.
-- No prompt, attachment path, or response is copied into this private index.
CREATE TABLE IF NOT EXISTS _vapor_dispatch_receipts(
    host TEXT NOT NULL, request_id TEXT NOT NULL, fingerprint TEXT NOT NULL,
    task TEXT NOT NULL, incarnation TEXT NOT NULL,
    PRIMARY KEY(host, request_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS vapor_dispatch_by_task ON _vapor_dispatch_receipts(task);
