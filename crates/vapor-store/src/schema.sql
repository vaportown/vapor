
CREATE TABLE IF NOT EXISTS _vapor_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS _vapor_sync_suppress (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    suppress INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO _vapor_sync_suppress (id, suppress) VALUES (1, 0);

-- Last server state for extensions absent on this client, plus durable delete clocks.
CREATE TABLE IF NOT EXISTS _vapor_sync_envelopes (
    namespace TEXT NOT NULL,
    table_name TEXT NOT NULL,
    pk TEXT NOT NULL,
    server_seq INTEGER NOT NULL,
    hlc TEXT NOT NULL,
    fence INTEGER NOT NULL,
    op TEXT NOT NULL,
    col_hlcs TEXT NOT NULL,
    envelope_json TEXT NOT NULL,
    PRIMARY KEY(namespace,table_name,pk)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS _vapor_outbox (
    local_seq INTEGER PRIMARY KEY AUTOINCREMENT,
    namespace TEXT NOT NULL,
    table_name TEXT NOT NULL,
    pk TEXT NOT NULL,
    op TEXT NOT NULL,
    hlc TEXT NOT NULL,
    fence INTEGER NOT NULL DEFAULT 0,
    changed_cols_json TEXT NOT NULL DEFAULT '[]',
    envelope_json TEXT NOT NULL DEFAULT '{}',
    UNIQUE(namespace, table_name, pk)
);

CREATE TABLE IF NOT EXISTS _vapor_sync_deferred (
    local_seq INTEGER PRIMARY KEY REFERENCES _vapor_outbox(local_seq) ON DELETE CASCADE,
    reason TEXT NOT NULL
);
CREATE TRIGGER IF NOT EXISTS trg_sync_clear_deferred AFTER DELETE ON _vapor_outbox
BEGIN
    DELETE FROM _vapor_sync_deferred WHERE local_seq=OLD.local_seq;
END;

CREATE INDEX IF NOT EXISTS idx_legacy_record_facets_seq ON _vapor_sync_envelopes(server_seq)
WHERE namespace='core' AND table_name='core_record_facets';

CREATE TABLE IF NOT EXISTS core_record_facets (
    kind TEXT NOT NULL, entity_id TEXT NOT NULL, namespace TEXT NOT NULL,
    value_json TEXT, hlc TEXT NOT NULL,
    PRIMARY KEY(kind,entity_id,namespace)
) WITHOUT ROWID;

-- This host's session records whose facet bag must be rebuilt from their `session` rows.
-- `restamp`: an incoming bag differed, so the rebuilt bag is sent again with a new stamp.
CREATE TABLE IF NOT EXISTS _vapor_session_rebuild (
    id TEXT PRIMARY KEY, restamp INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;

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
-- The wrapper session a trigger-started record attached, so the evaluator finds the
-- record from a report the session table could not map, in one lookup.
CREATE INDEX IF NOT EXISTS idx_core_tasks_started_session
    ON core_tasks(json_extract(record_json,'$.session_id')) WHERE substr(id,1,8)='trigger-';
-- A legacy row without host_id belongs only to the daemon that originally wrote its id.
-- The id field clock is immutable across remote merges and newer edits to the row.
CREATE VIEW IF NOT EXISTS task_history_origins AS
SELECT rowid AS task_rowid,id,updated_at_secs,
       coalesce('h:' || json_extract(record_json,'$.host_id'),
                'd:' || substr(json_extract(field_hlcs_json,'$.id'),-16)) AS origin
FROM core_tasks WHERE deleted=0;
CREATE INDEX IF NOT EXISTS idx_core_tasks_history_origin ON core_tasks(
    coalesce('h:' || json_extract(record_json,'$.host_id'),
             'd:' || substr(json_extract(field_hlcs_json,'$.id'),-16)),
    updated_at_secs DESC,id DESC
) WHERE deleted=0;

-- Trigger-deduplicated outbox on core_tasks: 50 rapid local updates to one task collapse into 1 outbox row!
CREATE TRIGGER IF NOT EXISTS trg_core_tasks_outbox_ins
AFTER INSERT ON core_tasks
WHEN (SELECT suppress FROM _vapor_sync_suppress WHERE id = 1) = 0
BEGIN
    DELETE FROM _vapor_outbox WHERE namespace = 'core' AND table_name = 'core_tasks' AND pk = NEW.id;
    INSERT INTO _vapor_outbox (namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json)
    VALUES (
        'core',
        'core_tasks',
        NEW.id,
        CASE WHEN NEW.deleted = 1 THEN 'delete' ELSE 'upsert' END,
        NEW.hlc,
        NEW.fence,
        NEW.changed_cols_json,
        NEW.envelope_json
    );
END;

CREATE TRIGGER IF NOT EXISTS trg_core_tasks_outbox_upd
AFTER UPDATE ON core_tasks
WHEN (SELECT suppress FROM _vapor_sync_suppress WHERE id = 1) = 0
BEGIN
    DELETE FROM _vapor_outbox WHERE namespace = 'core' AND table_name = 'core_tasks' AND pk = NEW.id;
    INSERT INTO _vapor_outbox (namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json)
    VALUES (
        'core',
        'core_tasks',
        NEW.id,
        CASE WHEN NEW.deleted = 1 THEN 'delete' ELSE 'upsert' END,
        NEW.hlc,
        NEW.fence,
        NEW.changed_cols_json,
        NEW.envelope_json
    );
END;

CREATE TABLE IF NOT EXISTS _vapor_blobs (
    sha256 TEXT PRIMARY KEY,
    bytes INTEGER NOT NULL,
    mime TEXT NOT NULL,
    data BLOB NOT NULL,
    ref_count INTEGER NOT NULL DEFAULT 1,
    created_at_secs INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS _vapor_vec_index (
    content_sha256 TEXT PRIMARY KEY,
    doc_id TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    project TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    is_kept_decision INTEGER NOT NULL DEFAULT 0,
    model_id TEXT NOT NULL,
    vec_int8 BLOB NOT NULL,
    vec_bits BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_vec_project ON _vapor_vec_index(project);
CREATE INDEX IF NOT EXISTS idx_vec_provider ON _vapor_vec_index(model_id, project, doc_id);

CREATE TABLE IF NOT EXISTS _vapor_staged_packages (
    id TEXT NOT NULL, sha256 TEXT NOT NULL, publisher TEXT NOT NULL, bundle BLOB NOT NULL,
    PRIMARY KEY(id,sha256)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS _vapor_plugin_offers (
    id TEXT PRIMARY KEY, hlc TEXT NOT NULL, publisher TEXT NOT NULL, sha256 TEXT NOT NULL,
    signature TEXT NOT NULL, bundle BLOB
);
CREATE TABLE IF NOT EXISTS _vapor_plugins (
    plugin_id TEXT PRIMARY KEY,
    version TEXT NOT NULL,
    signer_pubkey_hex TEXT NOT NULL,
    signature_hex TEXT NOT NULL,
    permissions_json TEXT NOT NULL,
    approved_permissions_json TEXT NOT NULL,
    source_ts TEXT,
    enabled INTEGER NOT NULL DEFAULT 1,
    installed_at_secs INTEGER NOT NULL
);

-- First-party @vapor/forum schema (<= 3 secondary indexes per synced table)
CREATE TABLE IF NOT EXISTS plugin_forum__threads (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    title TEXT NOT NULL,
    status TEXT NOT NULL,
    created_by TEXT NOT NULL,
    hlc TEXT NOT NULL,
    envelope_json TEXT NOT NULL DEFAULT '{}',
    created_at_secs INTEGER NOT NULL,
    updated_at_secs INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_forum_threads_project ON plugin_forum__threads(project, updated_at_secs DESC);

CREATE TRIGGER IF NOT EXISTS trg_forum_threads_outbox_ins
AFTER INSERT ON plugin_forum__threads
WHEN (SELECT suppress FROM _vapor_sync_suppress WHERE id = 1) = 0
BEGIN
    DELETE FROM _vapor_outbox WHERE namespace = 'plugin:forum' AND table_name = 'threads' AND pk = NEW.id;
    INSERT INTO _vapor_outbox (namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json)
    VALUES ('plugin:forum', 'threads', NEW.id, 'upsert', NEW.hlc, 0, '["project","title","status","created_by","updated_at_secs"]', NEW.envelope_json);
END;

CREATE TRIGGER IF NOT EXISTS trg_forum_threads_outbox_upd
AFTER UPDATE ON plugin_forum__threads
WHEN (SELECT suppress FROM _vapor_sync_suppress WHERE id = 1) = 0
BEGIN
    DELETE FROM _vapor_outbox WHERE namespace = 'plugin:forum' AND table_name = 'threads' AND pk = NEW.id;
    INSERT INTO _vapor_outbox (namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json)
    VALUES ('plugin:forum', 'threads', NEW.id, 'upsert', NEW.hlc, 0, '["project","title","status","created_by","updated_at_secs"]', NEW.envelope_json);
END;

CREATE TABLE IF NOT EXISTS plugin_forum__posts (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    project TEXT NOT NULL,
    author TEXT NOT NULL,
    body TEXT NOT NULL,
    hlc TEXT NOT NULL,
    envelope_json TEXT NOT NULL DEFAULT '{}',
    created_at_secs INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_forum_posts_thread ON plugin_forum__posts(thread_id, created_at_secs ASC);
CREATE INDEX IF NOT EXISTS idx_forum_posts_project ON plugin_forum__posts(project, created_at_secs DESC);

CREATE TRIGGER IF NOT EXISTS trg_forum_posts_outbox_ins
AFTER INSERT ON plugin_forum__posts
WHEN (SELECT suppress FROM _vapor_sync_suppress WHERE id = 1) = 0
BEGIN
    DELETE FROM _vapor_outbox WHERE namespace = 'plugin:forum' AND table_name = 'posts' AND pk = NEW.id;
    INSERT INTO _vapor_outbox (namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json)
    VALUES ('plugin:forum', 'posts', NEW.id, 'upsert', NEW.hlc, 0, '["thread_id","project","author","body","created_at_secs"]', NEW.envelope_json);
END;

CREATE TABLE IF NOT EXISTS plugin_forum__tasks (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    title TEXT NOT NULL,
    status TEXT NOT NULL,
    assignee TEXT,
    fence INTEGER NOT NULL DEFAULT 0,
    advisory_paths_json TEXT NOT NULL DEFAULT '[]',
    hlc TEXT NOT NULL,
    envelope_json TEXT NOT NULL DEFAULT '{}',
    updated_at_secs INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_forum_tasks_project ON plugin_forum__tasks(project, updated_at_secs DESC);

CREATE TRIGGER IF NOT EXISTS trg_forum_tasks_outbox_ins
AFTER INSERT ON plugin_forum__tasks
WHEN (SELECT suppress FROM _vapor_sync_suppress WHERE id = 1) = 0
BEGIN
    DELETE FROM _vapor_outbox WHERE namespace = 'plugin:forum' AND table_name = 'tasks' AND pk = NEW.id;
    INSERT INTO _vapor_outbox (namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json)
    VALUES ('plugin:forum', 'tasks', NEW.id, 'upsert', NEW.hlc, NEW.fence, '["project","title","status","assignee","advisory_paths","depends_on"]', NEW.envelope_json);
END;

CREATE TRIGGER IF NOT EXISTS trg_forum_tasks_outbox_upd
AFTER UPDATE ON plugin_forum__tasks
WHEN (SELECT suppress FROM _vapor_sync_suppress WHERE id = 1) = 0
BEGIN
    DELETE FROM _vapor_outbox WHERE namespace = 'plugin:forum' AND table_name = 'tasks' AND pk = NEW.id;
    INSERT INTO _vapor_outbox (namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json)
    VALUES ('plugin:forum', 'tasks', NEW.id, 'upsert', NEW.hlc, NEW.fence, '["project","title","status","assignee","advisory_paths","depends_on"]', NEW.envelope_json);
END;

CREATE TABLE IF NOT EXISTS plugin_forum__task_deps (
    task_id TEXT NOT NULL,
    depends_on_id TEXT NOT NULL,
    hlc TEXT NOT NULL,
    PRIMARY KEY (task_id, depends_on_id)
);

CREATE TABLE IF NOT EXISTS plugin_forum__questions (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    audience TEXT NOT NULL,
    author TEXT NOT NULL,
    question TEXT NOT NULL,
    answer TEXT,
    answered_by TEXT,
    promoted_decision_id TEXT,
    hlc TEXT NOT NULL,
    envelope_json TEXT NOT NULL DEFAULT '{}',
    created_at_secs INTEGER NOT NULL,
    updated_at_secs INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_forum_questions_project ON plugin_forum__questions(project, audience, updated_at_secs DESC);

CREATE TRIGGER IF NOT EXISTS trg_forum_questions_outbox_ins
AFTER INSERT ON plugin_forum__questions
WHEN (SELECT suppress FROM _vapor_sync_suppress WHERE id = 1) = 0
BEGIN
    DELETE FROM _vapor_outbox WHERE namespace = 'plugin:forum' AND table_name = 'questions' AND pk = NEW.id;
    INSERT INTO _vapor_outbox (namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json)
    VALUES ('plugin:forum', 'questions', NEW.id, 'upsert', NEW.hlc, 0, '["project","audience","author","question","answer","answered_by","promoted_decision_id"]', NEW.envelope_json);
END;

CREATE TRIGGER IF NOT EXISTS trg_forum_questions_outbox_upd
AFTER UPDATE ON plugin_forum__questions
WHEN (SELECT suppress FROM _vapor_sync_suppress WHERE id = 1) = 0
BEGIN
    DELETE FROM _vapor_outbox WHERE namespace = 'plugin:forum' AND table_name = 'questions' AND pk = NEW.id;
    INSERT INTO _vapor_outbox (namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json)
    VALUES ('plugin:forum', 'questions', NEW.id, 'upsert', NEW.hlc, 0, '["project","audience","author","question","answer","answered_by","promoted_decision_id"]', NEW.envelope_json);
END;

CREATE TABLE IF NOT EXISTS plugin_forum__decisions (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    status TEXT NOT NULL,
    author TEXT NOT NULL,
    hlc TEXT NOT NULL,
    envelope_json TEXT NOT NULL DEFAULT '{}',
    created_at_secs INTEGER NOT NULL,
    updated_at_secs INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_forum_decisions_project ON plugin_forum__decisions(project, status, updated_at_secs DESC);

CREATE TRIGGER IF NOT EXISTS trg_forum_decisions_outbox_ins
AFTER INSERT ON plugin_forum__decisions
WHEN (SELECT suppress FROM _vapor_sync_suppress WHERE id = 1) = 0
BEGIN
    DELETE FROM _vapor_outbox WHERE namespace = 'plugin:forum' AND table_name = 'decisions' AND pk = NEW.id;
    INSERT INTO _vapor_outbox (namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json)
    VALUES ('plugin:forum', 'decisions', NEW.id, 'upsert', NEW.hlc, 0, '["project","title","summary","status","author"]', NEW.envelope_json);
END;

CREATE TRIGGER IF NOT EXISTS trg_forum_decisions_outbox_upd
AFTER UPDATE ON plugin_forum__decisions
WHEN (SELECT suppress FROM _vapor_sync_suppress WHERE id = 1) = 0
BEGIN
    DELETE FROM _vapor_outbox WHERE namespace = 'plugin:forum' AND table_name = 'decisions' AND pk = NEW.id;
    INSERT INTO _vapor_outbox (namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json)
    VALUES ('plugin:forum', 'decisions', NEW.id, 'upsert', NEW.hlc, 0, '["project","title","summary","status","author"]', NEW.envelope_json);
END;
