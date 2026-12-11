-- Authority for an explicitly reviewed paired-iOS view. All columns are host-local.
CREATE TABLE IF NOT EXISTS _vapor_view_paired(
    grant_id TEXT PRIMARY KEY, issuer TEXT NOT NULL, audience TEXT NOT NULL,
    account_id TEXT NOT NULL, host_device_id TEXT NOT NULL, device_id TEXT NOT NULL
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS vapor_view_paired_remove AFTER DELETE ON _vapor_view_grants BEGIN
    DELETE FROM _vapor_view_paired WHERE grant_id=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS vapor_view_paired_immutable BEFORE UPDATE ON _vapor_view_paired BEGIN
    SELECT RAISE(ABORT,'issue a new Sessions view for a different audience');
END;
