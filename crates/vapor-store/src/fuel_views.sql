-- Device-local, excluded from replication. Only the atomic Mission launch can witness a pass.
CREATE TABLE IF NOT EXISTS _vapor_fuel_births(
    task TEXT PRIMARY KEY, incarnation TEXT NOT NULL
) WITHOUT ROWID;
-- Only passes that have had a reviewed price change need a new source revision.
CREATE TABLE IF NOT EXISTS _vapor_fuel_prices(
    task TEXT PRIMARY KEY, revision TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS _vapor_fuel_views(
    id TEXT PRIMARY KEY, parent TEXT NOT NULL, start INTEGER NOT NULL,
    width INTEGER NOT NULL, buckets INTEGER NOT NULL, salt BLOB NOT NULL,
    receipt TEXT, preview BLOB, credential_hash TEXT
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS fuel_views_parent ON _vapor_fuel_views(parent);
CREATE TABLE IF NOT EXISTS _vapor_fuel_members(
    view TEXT NOT NULL, member TEXT NOT NULL, reviewed_revision TEXT NOT NULL,
    PRIMARY KEY(view,member)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS fuel_views_member ON _vapor_fuel_members(member);

CREATE TRIGGER IF NOT EXISTS fuel_source_gone AFTER DELETE ON _vapor_view_sources BEGIN
    DELETE FROM _vapor_fuel_births WHERE task=OLD.task;
END;
CREATE TRIGGER IF NOT EXISTS fuel_run_gone AFTER DELETE ON mission_runs BEGIN
    DELETE FROM _vapor_fuel_births WHERE task=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS fuel_run_created AFTER INSERT ON mission_runs BEGIN
    DELETE FROM _vapor_fuel_births WHERE task=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS fuel_run_rebound AFTER UPDATE OF id,host,mission_id,started ON mission_runs
WHEN NEW.id IS NOT OLD.id OR NEW.host IS NOT OLD.host OR NEW.mission_id IS NOT OLD.mission_id OR NEW.started IS NOT OLD.started BEGIN
    DELETE FROM _vapor_fuel_births WHERE task=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS fuel_device_view_gone AFTER DELETE ON _vapor_view_grants BEGIN
    DELETE FROM _vapor_fuel_views WHERE parent=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS fuel_member_gone AFTER DELETE ON _vapor_view_members BEGIN
    -- A changed proposal must be reviewed again in full.
    DELETE FROM _vapor_fuel_views WHERE receipt IS NOT NULL AND id IN
        (SELECT view FROM _vapor_fuel_members WHERE member=OLD.id);
    DELETE FROM _vapor_fuel_members WHERE member=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS fuel_view_gone AFTER DELETE ON _vapor_fuel_views BEGIN
    DELETE FROM _vapor_fuel_members WHERE view=OLD.id;
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS fuel_view_created AFTER INSERT ON _vapor_fuel_views BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS fuel_view_admitted AFTER UPDATE OF credential_hash ON _vapor_fuel_views BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;

-- A withdrawn launch cannot regain its original financial provenance. Replaying
-- an older product database alone cannot restore a price or a retired birth.
CREATE TRIGGER IF NOT EXISTS fuel_launch_withdrawn AFTER UPDATE OF launch_claimed ON mission_runs
WHEN OLD.launch_claimed=1 AND NEW.launch_claimed!=1 BEGIN
    DELETE FROM _vapor_fuel_births WHERE task=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS fuel_birth_removed AFTER DELETE ON _vapor_fuel_births BEGIN
    DELETE FROM _vapor_fuel_prices WHERE task=OLD.task;
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS fuel_price_changed AFTER UPDATE OF actual ON mission_runs
WHEN OLD.actual IS NOT NEW.actual AND EXISTS(
    SELECT 1 FROM _vapor_view_members m JOIN _vapor_fuel_members f ON f.member=m.id WHERE m.task=NEW.id
) BEGIN
    INSERT OR REPLACE INTO _vapor_fuel_prices VALUES(NEW.id,lower(hex(randomblob(16))));
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;

-- No local display bearer exists for a paired grant, including while its preview is pending.
CREATE TABLE IF NOT EXISTS _vapor_fuel_paired(
    view TEXT PRIMARY KEY, issuer TEXT NOT NULL, audience TEXT NOT NULL, account_id TEXT NOT NULL,
    host_device_id TEXT NOT NULL, device_id TEXT NOT NULL
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS fuel_paired_gone AFTER DELETE ON _vapor_fuel_views BEGIN
    DELETE FROM _vapor_fuel_paired WHERE view=OLD.id;
END;
