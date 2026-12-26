-- Auto-stop policy for finite missions. A mission without a row keeps checking until stopped.
CREATE TABLE IF NOT EXISTS mission_auto_stop (
    mission_id TEXT PRIMARY KEY REFERENCES missions(id),
    max_checks INTEGER CHECK(max_checks IS NULL OR max_checks > 0),
    until_secs INTEGER CHECK(until_secs IS NULL OR until_secs > 0)
) WITHOUT ROWID;
