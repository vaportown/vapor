-- The most fuel that a mission may use in seven days. A mission without a row has no limit.
CREATE TABLE IF NOT EXISTS mission_limits (
    mission_id TEXT PRIMARY KEY REFERENCES missions(id),
    fuel INTEGER NOT NULL CHECK(fuel > 0)
) WITHOUT ROWID;
