-- These private tables do not participate in sync, registration, or telemetry.
CREATE TABLE IF NOT EXISTS _field_feedback_final (
    project TEXT PRIMARY KEY, erase_at INTEGER NOT NULL, summary TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS _field_feedback_policy (
    project TEXT PRIMARY KEY, mode TEXT NOT NULL, until_sec INTEGER NOT NULL, seed BLOB NOT NULL,
    capacity_excluded INTEGER NOT NULL DEFAULT 0, observer_failed INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS _field_feedback_pass (
    project TEXT NOT NULL, run TEXT NOT NULL, pass_id TEXT NOT NULL, phase TEXT NOT NULL DEFAULT 'open',
    observed_unkeyed INTEGER NOT NULL DEFAULT 0, offered TEXT, response TEXT,
    PRIMARY KEY(project,run), UNIQUE(pass_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS _field_feedback_lookup (
    id TEXT PRIMARY KEY, pass_id TEXT NOT NULL, operation TEXT NOT NULL, fingerprint BLOB NOT NULL,
    policy_hash BLOB NOT NULL, profile TEXT NOT NULL, pages TEXT, result_count INTEGER NOT NULL, elapsed_ms INTEGER NOT NULL,
    until_sec INTEGER NOT NULL, ambiguous INTEGER NOT NULL DEFAULT 0,
    UNIQUE(pass_id, operation)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _field_feedback_expiry ON _field_feedback_lookup(until_sec) WHERE pages IS NOT NULL;
CREATE TABLE IF NOT EXISTS _field_feedback_day (slot INTEGER PRIMARY KEY CHECK(slot=1), utc_day INTEGER NOT NULL);
CREATE TRIGGER IF NOT EXISTS field_feedback_drop_pass AFTER DELETE ON _field_feedback_pass BEGIN
    DELETE FROM _field_feedback_lookup WHERE pass_id=OLD.pass_id;
END;
CREATE TRIGGER IF NOT EXISTS field_feedback_drop_project AFTER DELETE ON _field_feedback_policy BEGIN
    DELETE FROM _field_feedback_pass WHERE project=OLD.project;
END;
CREATE TRIGGER IF NOT EXISTS field_feedback_witness_lost AFTER INSERT ON _vapor_view_epoch BEGIN
    DELETE FROM _field_feedback_policy;
    DELETE FROM _field_feedback_final;
    -- Be conservative about the standard daily cap following rollback.
    INSERT OR REPLACE INTO _field_feedback_day VALUES(1,CAST(strftime('%s','now') AS INTEGER)/86400);
END;
CREATE TRIGGER IF NOT EXISTS field_feedback_policy_added AFTER INSERT ON _field_feedback_policy BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS field_feedback_policy_removed AFTER DELETE ON _field_feedback_policy BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS field_feedback_pass_changed AFTER UPDATE ON _field_feedback_pass BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS field_feedback_lookup_changed AFTER UPDATE ON _field_feedback_lookup BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS field_feedback_lookup_added AFTER INSERT ON _field_feedback_lookup BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS field_feedback_end_grant AFTER UPDATE OF policy ON _field_memory_grants
WHEN OLD.policy IS NOT NULL AND NEW.policy IS NOT OLD.policy BEGIN
    UPDATE _field_feedback_lookup SET pages=NULL WHERE pass_id=(
        SELECT pass_id FROM _field_feedback_pass WHERE project=OLD.project AND run=OLD.run);
END;
CREATE TRIGGER IF NOT EXISTS field_feedback_final_erased AFTER DELETE ON _field_feedback_final BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS field_feedback_quarantine_witness AFTER UPDATE OF capacity_excluded,observer_failed ON _field_feedback_policy
WHEN OLD.capacity_excluded<>NEW.capacity_excluded OR OLD.observer_failed<>NEW.observer_failed BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
