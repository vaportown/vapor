-- Host-local harness reliability, latency, and quota-yield telemetry.
-- Additive only: nothing here feeds the replication outbox.
CREATE TABLE IF NOT EXISTS harness_health_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    recorded_at_secs INTEGER NOT NULL,
    kind TEXT NOT NULL,
    value INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_harness_health_account_time
    ON harness_health_events(account_id, recorded_at_secs DESC);
CREATE INDEX IF NOT EXISTS idx_harness_health_time
    ON harness_health_events(recorded_at_secs);
