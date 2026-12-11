-- A local reader obtains a fresh source receipt before selecting any text.
CREATE TABLE IF NOT EXISTS _vapor_quote_sources (
    post_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    revision TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_vapor_quote_source_thread ON _vapor_quote_sources(thread_id);

-- A personal annotation is derived from one retained Forum source on this host.
-- The Forum outbox has no writer for this table.
CREATE TABLE IF NOT EXISTS _vapor_forum_quotes (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    request_id TEXT NOT NULL,
    host_id TEXT NOT NULL,
    surface_json TEXT NOT NULL,
    post_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    project TEXT NOT NULL,
    source_clock TEXT NOT NULL,
    source_revision TEXT NOT NULL,
    request_digest TEXT NOT NULL,
    body_sha256 TEXT NOT NULL,
    byte_start INTEGER NOT NULL,
    byte_end INTEGER NOT NULL,
    comment TEXT NOT NULL,
    UNIQUE(host_id, request_id)
);
CREATE INDEX IF NOT EXISTS idx_vapor_quotes_project_page ON _vapor_forum_quotes(host_id, project, seq DESC);
-- Older quotes without a Field origin remain in the project-wide index.
CREATE INDEX IF NOT EXISTS idx_vapor_quotes_origin_session
    ON _vapor_forum_quotes(host_id, project, json_extract(surface_json,'$.field.id'), seq DESC)
    WHERE json_valid(surface_json) AND json_extract(surface_json,'$.field.kind')='session';
CREATE INDEX IF NOT EXISTS idx_vapor_quotes_source ON _vapor_forum_quotes(post_id);
CREATE INDEX IF NOT EXISTS idx_vapor_quotes_thread ON _vapor_forum_quotes(thread_id);

CREATE TRIGGER IF NOT EXISTS trg_vapor_quotes_post_delete AFTER DELETE ON plugin_forum__posts
BEGIN
    DELETE FROM _vapor_quote_sources WHERE post_id = OLD.id;
    DELETE FROM _vapor_forum_quotes WHERE post_id = OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS trg_vapor_quotes_post_update
AFTER UPDATE ON plugin_forum__posts
WHEN OLD.id != NEW.id OR OLD.body != NEW.body OR OLD.thread_id != NEW.thread_id
    OR OLD.project != NEW.project OR OLD.hlc != NEW.hlc OR OLD.envelope_json != NEW.envelope_json
BEGIN
    DELETE FROM _vapor_quote_sources WHERE post_id = OLD.id;
    DELETE FROM _vapor_forum_quotes WHERE post_id = OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS trg_vapor_quotes_post_replace AFTER INSERT ON plugin_forum__posts
BEGIN
    DELETE FROM _vapor_quote_sources WHERE post_id = NEW.id;
    DELETE FROM _vapor_forum_quotes WHERE post_id = NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS trg_vapor_quotes_thread_delete AFTER DELETE ON plugin_forum__threads
BEGIN
    DELETE FROM _vapor_quote_sources WHERE thread_id = OLD.id;
    DELETE FROM _vapor_forum_quotes WHERE thread_id = OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS trg_vapor_quotes_thread_move AFTER UPDATE OF project, id ON plugin_forum__threads
WHEN OLD.id != NEW.id OR OLD.project != NEW.project
BEGIN
    DELETE FROM _vapor_quote_sources WHERE thread_id = OLD.id;
    DELETE FROM _vapor_forum_quotes WHERE thread_id = OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS trg_vapor_quotes_thread_replace AFTER INSERT ON plugin_forum__threads
BEGIN
    DELETE FROM _vapor_quote_sources WHERE thread_id = NEW.id;
    DELETE FROM _vapor_forum_quotes WHERE thread_id = NEW.id;
END;

-- A retry of a deleted selection cannot bring back its comment, even if an
-- identically named post later reappears. This marker carries no source or text.
CREATE TABLE IF NOT EXISTS _vapor_forgotten_quote_ids (
    request_digest TEXT PRIMARY KEY
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS trg_vapor_quotes_forget AFTER DELETE ON _vapor_forum_quotes
BEGIN
    INSERT OR IGNORE INTO _vapor_forgotten_quote_ids(request_digest) VALUES (OLD.request_digest);
END;
