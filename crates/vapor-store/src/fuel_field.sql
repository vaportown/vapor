-- A person saves a citation and their comment. No budget, amount or display
-- credential is copied. These host-local tables have no replication writer.
CREATE TABLE IF NOT EXISTS _vapor_field_fuel (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    request_digest TEXT NOT NULL UNIQUE,
    receipt_hash TEXT NOT NULL,
    host TEXT NOT NULL,
    project TEXT NOT NULL,
    origin_session TEXT,
    grant_id TEXT NOT NULL,
    selection TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS field_fuel_project ON _vapor_field_fuel(host,project,seq DESC);
CREATE INDEX IF NOT EXISTS field_fuel_origin ON _vapor_field_fuel(host,project,origin_session,seq DESC);
CREATE INDEX IF NOT EXISTS field_fuel_grant ON _vapor_field_fuel(grant_id);
CREATE TABLE IF NOT EXISTS _vapor_field_fuel_forgotten (
    request_digest TEXT PRIMARY KEY
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS field_fuel_withdraw AFTER DELETE ON _vapor_fuel_views BEGIN
    DELETE FROM _vapor_field_fuel WHERE grant_id=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS field_fuel_removed AFTER DELETE ON _vapor_field_fuel BEGIN
    INSERT OR IGNORE INTO _vapor_field_fuel_forgotten VALUES(OLD.request_digest);
END;
CREATE TRIGGER IF NOT EXISTS field_fuel_saved AFTER INSERT ON _vapor_field_fuel BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS field_fuel_forgotten AFTER INSERT ON _vapor_field_fuel_forgotten BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
