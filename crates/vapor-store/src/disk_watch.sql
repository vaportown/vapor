-- One optional watch per local installation. Change the incident and its
-- notification together so a crash cannot revive a dismissed warning.
CREATE TABLE IF NOT EXISTS disk_watch (
    slot INTEGER PRIMARY KEY CHECK (slot = 1),
    watch TEXT NOT NULL
);
