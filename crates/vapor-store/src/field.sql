-- Only authored records. A chapter reference stores no words from the chapter.
CREATE TABLE IF NOT EXISTS field_entries (
    id INTEGER PRIMARY KEY,
    project TEXT NOT NULL,
    session TEXT,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('decision','note','work')),
    topic TEXT NOT NULL,
    file TEXT,
    source TEXT,
    body TEXT NOT NULL,
    replaces INTEGER REFERENCES field_entries(id),
    expires INTEGER,
    ended INTEGER
);
CREATE UNIQUE INDEX IF NOT EXISTS field_decision ON field_entries(project,topic)
    WHERE kind='decision' AND ended IS NULL;
CREATE INDEX IF NOT EXISTS field_topic ON field_entries(project,topic,id DESC);
CREATE INDEX IF NOT EXISTS field_file ON field_entries(project,file,id DESC);
CREATE INDEX IF NOT EXISTS field_source ON field_entries(project,source,id DESC);
CREATE INDEX IF NOT EXISTS field_recent ON field_entries(project,id DESC);
