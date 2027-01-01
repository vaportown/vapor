-- [field.project] Local counts only. A digest scopes reads even on an empty
-- board. Recording a lookup never creates a board or a change event.
CREATE TABLE IF NOT EXISTS field_stats (
    project_hash BLOB NOT NULL CHECK (length(project_hash) = 32),
    day INTEGER NOT NULL CHECK (day >= 0 AND day % 86400 = 0),
    dimensions TEXT NOT NULL CHECK (length(dimensions) <= 64 AND json_array_length(dimensions) = 2),
    counts TEXT NOT NULL CHECK (length(counts) <= 4096 AND json_valid(counts)),
    PRIMARY KEY (project_hash, day, dimensions)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS field_stats_age ON field_stats(day);
