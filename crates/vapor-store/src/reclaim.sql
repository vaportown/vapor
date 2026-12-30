-- A copied database cannot turn cleanup on for a different host.
CREATE TABLE IF NOT EXISTS shepherd_reclaim (
    host TEXT PRIMARY KEY NOT NULL,
    settings TEXT NOT NULL
);
