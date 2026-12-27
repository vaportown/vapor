-- What the limits that every model of a login shares have read. One row covers the time in
-- which they read the same. The speed and the forecast come from these rows, and nothing
-- sends them anywhere.
CREATE TABLE IF NOT EXISTS usage_readings (
    account_id TEXT NOT NULL,
    from_secs INTEGER NOT NULL,
    to_secs INTEGER NOT NULL,
    week_used_bp INTEGER NOT NULL,
    week_resets_secs INTEGER,
    week_secs INTEGER NOT NULL,
    five_used_bp INTEGER,
    five_resets_secs INTEGER,
    PRIMARY KEY (account_id, from_secs)
);
CREATE INDEX IF NOT EXISTS usage_readings_to ON usage_readings(to_secs);
