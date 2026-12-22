-- A mission is a brief, a log, one chat, and some workers. See missions/record.rs.
CREATE TABLE IF NOT EXISTS missions (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    brief TEXT NOT NULL,
    folder TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('active','paused','archived')),
    status_line TEXT NOT NULL DEFAULT '',
    done INTEGER NOT NULL DEFAULT 0 CHECK(done IN (0,1)),
    check_at INTEGER,
    every_secs INTEGER CHECK(every_secs > 0),
    run_at INTEGER,
    max_workers INTEGER NOT NULL CHECK(max_workers > 0),
    models TEXT NOT NULL DEFAULT '[]',
    read_to INTEGER NOT NULL DEFAULT 0,
    -- What the manager keeps for itself, and whether that still has an open worker.
    manager TEXT NOT NULL DEFAULT '{}',
    busy INTEGER NOT NULL DEFAULT 0 CHECK(busy IN (0,1)),
    revision INTEGER NOT NULL DEFAULT 1,
    brief_revision INTEGER NOT NULL DEFAULT 1,
    created INTEGER NOT NULL,
    updated INTEGER NOT NULL,
    -- The next check is what keeps a mission from stopping.
    CHECK(status <> 'active' OR check_at IS NOT NULL),
    CHECK((every_secs IS NULL) = (run_at IS NULL)),
    CHECK(check_at IS NULL OR run_at IS NULL OR check_at <= run_at)
);
CREATE TABLE IF NOT EXISTS mission_log (
    mission_id TEXT NOT NULL REFERENCES missions(id),
    seq INTEGER NOT NULL,
    at INTEGER NOT NULL,
    author TEXT NOT NULL,
    kind TEXT NOT NULL,
    text TEXT NOT NULL,
    session_id TEXT,
    request_id TEXT,
    PRIMARY KEY(mission_id, seq)
) WITHOUT ROWID;
CREATE UNIQUE INDEX IF NOT EXISTS mission_log_request ON mission_log(request_id, mission_id)
WHERE request_id IS NOT NULL;
-- A session names its mission in its own record.
CREATE INDEX IF NOT EXISTS core_tasks_mission ON core_tasks(
    CASE WHEN json_valid(facets_json) THEN json_extract(facets_json,'$."vapor.mission".mission_id') END,
    CASE WHEN json_valid(facets_json) THEN json_extract(facets_json,'$."vapor.mission".role') END
);

-- This host is the sole writer of scheduling and accounting state. None of these
-- tables feed the replication outbox. Paired clients send conditional commands.
CREATE TABLE IF NOT EXISTS mission_records (
    id TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    project TEXT NOT NULL,
    data TEXT NOT NULL,
    due INTEGER,
    affordable_at INTEGER,
    waiting_question TEXT
);
-- A separate local projection avoids copying derived text into receipts,
-- earlier admissions, command responses, or the mission journal.
CREATE TABLE IF NOT EXISTS _vapor_mission_summaries (
    mission TEXT PRIMARY KEY REFERENCES mission_records(id) ON DELETE CASCADE,
    host TEXT NOT NULL,
    summary TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS mission_due ON mission_records(host, due, id) WHERE due IS NOT NULL;
CREATE INDEX IF NOT EXISTS mission_question ON mission_records(waiting_question, project) WHERE waiting_question IS NOT NULL;
CREATE INDEX IF NOT EXISTS mission_host ON mission_records(host, id);
CREATE TABLE IF NOT EXISTS mission_commands (
    host TEXT NOT NULL,
    request_id TEXT NOT NULL,
    command TEXT NOT NULL,
    response TEXT NOT NULL,
    PRIMARY KEY(host, request_id)
);
CREATE TABLE IF NOT EXISTS mission_runs (
    id TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    mission_id TEXT NOT NULL REFERENCES mission_records(id),
    reserve INTEGER NOT NULL CHECK(reserve > 0),
    started INTEGER NOT NULL,
    brief_generation INTEGER NOT NULL,
    admission TEXT NOT NULL,
    launch_claimed INTEGER NOT NULL DEFAULT 0,
    checkpoint TEXT,
    settled INTEGER NOT NULL DEFAULT 0,
    retry_count INTEGER NOT NULL DEFAULT 0,
    retry_at INTEGER NOT NULL DEFAULT 0,
    actual INTEGER CHECK(actual >= 0),
    price_basis TEXT CHECK(price_basis IS NULL OR actual IS NOT NULL)
);
CREATE UNIQUE INDEX IF NOT EXISTS mission_active_run ON mission_runs(mission_id) WHERE settled=0;
CREATE INDEX IF NOT EXISTS mission_run_history ON mission_runs(host,id);
CREATE INDEX IF NOT EXISTS mission_due_recovery ON mission_runs(host,retry_at,id) WHERE actual IS NULL;
CREATE INDEX IF NOT EXISTS mission_run_recovery ON mission_runs(host,id) WHERE actual IS NULL;
CREATE TABLE IF NOT EXISTS mission_question_receipts (
    mission_id TEXT NOT NULL REFERENCES mission_records(id),
    question TEXT NOT NULL,
    PRIMARY KEY(mission_id,question)
);
CREATE TRIGGER IF NOT EXISTS mission_forum_insert AFTER INSERT ON plugin_forum__questions
WHEN NEW.answer IS NOT NULL
BEGIN
    UPDATE mission_records SET due=affordable_at
    WHERE waiting_question=NEW.id AND project=NEW.project;
END;
CREATE TRIGGER IF NOT EXISTS mission_forum_answer AFTER UPDATE OF answer ON plugin_forum__questions
WHEN NEW.answer IS NOT NULL AND OLD.answer IS NOT NEW.answer
BEGIN
    UPDATE mission_records SET due=affordable_at
    WHERE waiting_question=NEW.id AND project=NEW.project;
END;
CREATE TABLE IF NOT EXISTS mission_forum_wakes (
    effect TEXT PRIMARY KEY,
    post TEXT NOT NULL,
    seq INTEGER NOT NULL,
    at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS mission_forum_wake_post ON mission_forum_wakes(post);

CREATE INDEX IF NOT EXISTS forum_open_questions
ON plugin_forum__questions(project, updated_at_secs DESC, id) WHERE answer IS NULL;
CREATE INDEX IF NOT EXISTS forum_active_tasks
ON plugin_forum__tasks(project, updated_at_secs DESC, id) WHERE status IN ('claimed','in_progress');
-- Pass history reads newest first by (started, rowid); read backwards, this index gives
-- that order. It replaces mission_pass_history, which ordered same-second passes by id.
-- Rows in mission_runs are never deleted or rebuilt, so rowid is insertion order; a
-- retention job or table rebuild must keep that, or give runs an explicit sequence.
DROP INDEX IF EXISTS mission_pass_history;
CREATE INDEX IF NOT EXISTS mission_pass_order ON mission_runs(host, mission_id, started);

CREATE TABLE IF NOT EXISTS mission_fuel_pools (
    host TEXT NOT NULL, id TEXT NOT NULL, data TEXT NOT NULL, PRIMARY KEY(host,id)
);
CREATE TABLE IF NOT EXISTS mission_pool_commands (
    host TEXT NOT NULL, request TEXT NOT NULL, command TEXT NOT NULL, response TEXT NOT NULL,
    PRIMARY KEY(host,request)
);

CREATE TABLE IF NOT EXISTS mission_event_receipts (
    mission_id TEXT NOT NULL REFERENCES mission_records(id),
    event_id TEXT NOT NULL,
    event_key TEXT NOT NULL,
    PRIMARY KEY (mission_id, event_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS mission_capacity_holds (
    host TEXT NOT NULL, account TEXT NOT NULL, run_id TEXT NOT NULL REFERENCES mission_runs(id),
    finished_at INTEGER, PRIMARY KEY(host,account)
);
CREATE INDEX IF NOT EXISTS mission_hold_run ON mission_capacity_holds(run_id);

-- The stop survives a restart between measuring a crossing and notifying
-- the wrapper. Only the final receipt can promote a price to mission_runs.
CREATE TABLE IF NOT EXISTS mission_fuel_stops (
    run_id TEXT PRIMARY KEY REFERENCES mission_runs(id) ON DELETE CASCADE,
    observed INTEGER NOT NULL CHECK(observed>0)
) WITHOUT ROWID;

-- Keep a replayable allowance history only while a price is provisional.
CREATE TABLE IF NOT EXISTS mission_fuel_anchors (
    mission TEXT PRIMARY KEY REFERENCES mission_records(id), snapshot TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS mission_fuel_entries (
    seq INTEGER PRIMARY KEY, mission TEXT NOT NULL REFERENCES mission_records(id),
    at_secs INTEGER NOT NULL, event TEXT NOT NULL, run_id TEXT
);
CREATE INDEX IF NOT EXISTS mission_fuel_replay ON mission_fuel_entries(mission,seq);
CREATE UNIQUE INDEX IF NOT EXISTS mission_fuel_run ON mission_fuel_entries(run_id) WHERE run_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS mission_live_or_pricing_due ON mission_runs(host,settled,retry_at,id) WHERE actual IS NULL;
