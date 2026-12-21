-- Host-local history of each harness's usage resets and reached limits, kept 400 days.
-- Additive only: nothing here feeds the replication outbox. Empty text stands for no
-- window or group, so the unique index below drops a repeated write of the same row.
CREATE TABLE IF NOT EXISTS harness_quota_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    kind TEXT NOT NULL,
    quota_window TEXT NOT NULL DEFAULT '',
    quota_group TEXT NOT NULL DEFAULT '',
    observed_at_secs INTEGER NOT NULL,
    previous_observed_at_secs INTEGER,
    scheduled_reset_at_secs INTEGER,
    used_before_bp INTEGER,
    used_after_bp INTEGER,
    early_by_secs INTEGER,
    cause TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_harness_quota_history_row
    ON harness_quota_history(account_id, kind, quota_window, quota_group, observed_at_secs);
CREATE INDEX IF NOT EXISTS idx_harness_quota_history_account_time
    ON harness_quota_history(account_id, observed_at_secs DESC);
CREATE INDEX IF NOT EXISTS idx_harness_quota_history_time
    ON harness_quota_history(observed_at_secs);
CREATE INDEX IF NOT EXISTS idx_harness_quota_history_scheduled
    ON harness_quota_history(account_id, kind, quota_window, quota_group, scheduled_reset_at_secs);
