-- Created on first local Field memory use. These tables are outside the sync outbox.
CREATE TABLE IF NOT EXISTS _field_memory_grants (
    host TEXT NOT NULL, project TEXT NOT NULL, run TEXT NOT NULL,
    mission TEXT NOT NULL, policy TEXT, used INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(host, project, run)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _field_memory_live_run ON _field_memory_grants(host,run)
    WHERE policy IS NOT NULL;
CREATE INDEX IF NOT EXISTS _field_memory_live_mission ON _field_memory_grants(host,mission)
    WHERE policy IS NOT NULL;
CREATE TABLE IF NOT EXISTS _field_memory_revisions (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    host TEXT NOT NULL, project TEXT NOT NULL, ref TEXT NOT NULL, rev INTEGER NOT NULL,
    actor TEXT NOT NULL, run TEXT, operation TEXT NOT NULL, digest TEXT NOT NULL,
    scope TEXT NOT NULL, recorded INTEGER NOT NULL, effective INTEGER, expires INTEGER,
    data TEXT, quarantined INTEGER NOT NULL DEFAULT 0,
    UNIQUE(host,project,ref,rev),
    UNIQUE(host,project,actor,operation)
);
CREATE INDEX IF NOT EXISTS _field_memory_expiring ON _field_memory_revisions(expires)
    WHERE expires IS NOT NULL AND data IS NOT NULL;

-- The existing per-connection witness follows changes to the host epoch. A
-- change or forgotten source must also invalidate an older primary-only backup.
CREATE TRIGGER field_grant_issued AFTER INSERT ON _field_memory_grants BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER field_grant_changed AFTER UPDATE ON _field_memory_grants BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
-- A Mission transition retires just the affected issued grant. The policy
-- update advances the independent witness in this same transaction.
CREATE TRIGGER field_run_retired AFTER UPDATE OF id,host,mission_id,brief_generation,admission,launch_claimed,checkpoint,settled ON mission_runs
WHEN OLD.id IS NOT NEW.id OR OLD.host IS NOT NEW.host OR OLD.mission_id IS NOT NEW.mission_id
    OR OLD.brief_generation IS NOT NEW.brief_generation OR OLD.admission IS NOT NEW.admission
    OR OLD.launch_claimed IS NOT NEW.launch_claimed OR OLD.checkpoint IS NOT NEW.checkpoint OR OLD.settled IS NOT NEW.settled
BEGIN
    UPDATE _field_memory_grants SET policy=NULL WHERE host=OLD.host AND run=OLD.id AND policy IS NOT NULL;
END;
CREATE TRIGGER field_run_removed AFTER DELETE ON mission_runs BEGIN
    UPDATE _field_memory_grants SET policy=NULL WHERE host=OLD.host AND run=OLD.id AND policy IS NOT NULL;
END;
CREATE TRIGGER field_mission_changed AFTER UPDATE OF id,host,project,data ON mission_records
WHEN EXISTS(SELECT 1 FROM _field_memory_grants WHERE host=OLD.host AND mission=OLD.id AND policy IS NOT NULL)
    AND (OLD.id IS NOT NEW.id OR OLD.host IS NOT NEW.host OR OLD.project IS NOT NEW.project
         OR json_extract(OLD.data,'$.brief_generation','$.mission.active_run_id','$.mission.status')
            IS NOT json_extract(NEW.data,'$.brief_generation','$.mission.active_run_id','$.mission.status'))
BEGIN
    UPDATE _field_memory_grants SET policy=NULL WHERE host=OLD.host AND mission=OLD.id AND policy IS NOT NULL;
END;
CREATE TRIGGER field_mission_removed AFTER DELETE ON mission_records BEGIN
    UPDATE _field_memory_grants SET policy=NULL WHERE host=OLD.host AND mission=OLD.id AND policy IS NOT NULL;
END;
CREATE TRIGGER field_revision_committed AFTER INSERT ON _field_memory_revisions BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER field_retention_elapsed AFTER UPDATE OF data ON _field_memory_revisions
WHEN NEW.data IS NULL AND OLD.data IS NOT NULL BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER field_quote_forgotten AFTER DELETE ON _vapor_forum_quotes BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
-- An INSERT of the host epoch means the independent witness could not confirm
-- the old primary. Quarantine old records and withdraw old pass grants.
CREATE TRIGGER field_memory_epoch_reset_v1 AFTER INSERT ON _vapor_view_epoch BEGIN
    UPDATE _field_memory_grants SET policy=NULL WHERE policy IS NOT NULL;
    UPDATE _field_memory_revisions SET quarantined=1 WHERE quarantined=0;
END;
