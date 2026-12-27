-- A mission is a brief, a log, one chat, and some workers. See missions.rs.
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
-- A mission can start at its own effort without changing new sessions.
CREATE TABLE IF NOT EXISTS mission_efforts (
    mission_id TEXT PRIMARY KEY REFERENCES missions(id) ON DELETE CASCADE,
    effort TEXT NOT NULL CHECK(effort IN ('low','medium','high','xhigh','max'))
) WITHOUT ROWID;

-- Project checks are opt-in. A pass authorizes exactly one new revision.
-- An older daemon that cannot check Field must not complete or auto-stop
-- a pinned mission, even if an earlier manager found it done.
CREATE TABLE IF NOT EXISTS mission_checks (
    mission_id TEXT PRIMARY KEY REFERENCES missions(id) ON DELETE CASCADE,
    pins TEXT NOT NULL,
    authorized_revision INTEGER
) WITHOUT ROWID;
-- Moving the mission requires the person to release or replace the pins
-- in the same transaction. An older daemon cannot do that.
CREATE TRIGGER IF NOT EXISTS mission_checks_before_move
BEFORE UPDATE OF folder ON missions
WHEN NEW.folder<>OLD.folder
AND EXISTS (SELECT 1 FROM mission_checks WHERE mission_id=OLD.id)
BEGIN
    SELECT RAISE(ABORT, 'Set the required project checks for the new folder.');
END;
CREATE TRIGGER IF NOT EXISTS mission_checks_before_completion
BEFORE UPDATE OF done ON missions
WHEN NEW.done=1 AND (OLD.done=0 OR (OLD.status='active' AND NEW.status='paused'))
AND EXISTS (SELECT 1 FROM mission_checks WHERE mission_id=OLD.id
            AND (authorized_revision IS NOT NEW.revision OR NEW.revision<=OLD.revision))
BEGIN
    SELECT RAISE(ABORT, 'Verify the required project checks before finishing this mission.');
END;

-- A version that cannot read a mission must leave the mission itself intact.
CREATE TABLE IF NOT EXISTS mission_read_failures (
    mission_id TEXT PRIMARY KEY REFERENCES missions(id) ON DELETE CASCADE,
    since INTEGER NOT NULL,
    warned INTEGER NOT NULL DEFAULT 0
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

-- One unresolved edit per mission. The notification and the edit close together.
CREATE TABLE IF NOT EXISTS mission_edits (
    mission_id TEXT PRIMARY KEY REFERENCES missions(id) ON DELETE CASCADE,
    notification TEXT NOT NULL UNIQUE,
    session TEXT NOT NULL,
    edit TEXT NOT NULL,
    base TEXT NOT NULL,
    host TEXT NOT NULL
) WITHOUT ROWID;
