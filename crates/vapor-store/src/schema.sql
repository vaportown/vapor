CREATE TABLE IF NOT EXISTS _vapor_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS core_tasks (
    id TEXT PRIMARY KEY,
    record_json TEXT NOT NULL,
    facets_json TEXT NOT NULL DEFAULT '{}',
    field_hlcs_json TEXT NOT NULL DEFAULT '{}',
    hlc TEXT NOT NULL,
    fence INTEGER NOT NULL DEFAULT 0,
    changed_cols_json TEXT NOT NULL DEFAULT '[]',
    envelope_json TEXT NOT NULL DEFAULT '{}',
    updated_at_secs INTEGER NOT NULL,
    deleted INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_core_tasks_updated ON core_tasks(deleted, updated_at_secs DESC);
