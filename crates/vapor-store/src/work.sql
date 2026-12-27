-- An origin's start key survives handover. The next step can change, so
-- keep its initial value to distinguish a retry from a different request.
CREATE TABLE IF NOT EXISTS work_records (
    id INTEGER PRIMARY KEY,
    origin TEXT NOT NULL,
    start_key TEXT NOT NULL,
    initial_next TEXT NOT NULL,
    owner TEXT NOT NULL,
    open INTEGER NOT NULL CHECK(open IN (0,1)),
    state TEXT NOT NULL,
    UNIQUE(origin,start_key)
);
CREATE INDEX IF NOT EXISTS work_open ON work_records(owner) WHERE open=1;
-- Keep feed reads independent of closed work and unrelated pull requests.
CREATE INDEX IF NOT EXISTS work_open_order ON work_records(id) WHERE open=1;
CREATE INDEX IF NOT EXISTS work_landing ON landings(host,url);

-- An edit to revision n creates event n+1. Effect keys stay spent after
-- resolution, even when the event falls off the page returned by history.
CREATE TABLE IF NOT EXISTS work_events (
    work INTEGER NOT NULL REFERENCES work_records(id),
    revision INTEGER NOT NULL,
    at INTEGER NOT NULL,
    actor TEXT NOT NULL,
    edit TEXT NOT NULL,
    effect_key TEXT,
    PRIMARY KEY(work,revision)
) WITHOUT ROWID;
CREATE UNIQUE INDEX IF NOT EXISTS work_effect ON work_events(work,effect_key)
    WHERE effect_key IS NOT NULL;

-- Protect the work even when an older daemon writes to the same database.
CREATE TRIGGER IF NOT EXISTS work_before_completion
BEFORE UPDATE OF done ON missions
WHEN NEW.done=1 AND EXISTS (
    SELECT 1 FROM work_records WHERE open=1 AND owner='mission/'||OLD.id
)
BEGIN
    SELECT RAISE(ABORT, 'Resolve the open work before finishing this mission.');
END;

CREATE TRIGGER IF NOT EXISTS work_before_move
BEFORE UPDATE OF folder ON missions
WHEN NEW.folder<>OLD.folder AND EXISTS (
    SELECT 1 FROM work_records WHERE open=1 AND owner='mission/'||OLD.id
)
BEGIN
    SELECT RAISE(ABORT, 'Resolve or transfer the open work before moving this mission.');
END;

-- Earlier daemons must not strip a stopping condition they cannot interpret.
CREATE TRIGGER IF NOT EXISTS work_preserve_goal BEFORE UPDATE OF state ON work_records
WHEN json_extract(OLD.state,'$.until') IS NOT json_extract(NEW.state,'$.until')
BEGIN
    SELECT RAISE(ABORT, 'Use the matching daemon to update this request.');
END;

-- A daemon that predates upgrade claims must not lose a running job.
CREATE TRIGGER IF NOT EXISTS work_preserve_upgrade BEFORE UPDATE OF state ON work_records
WHEN json_type(OLD.state,'$.upgrade')='object' AND json_type(NEW.state,'$.upgrade') IS NULL
BEGIN
    SELECT RAISE(ABORT, 'Use the matching daemon to update this upgrade.');
END;

-- Retire queued starts at the pause itself, even when an immediate resume
-- happens before the next worker poll. Preserve already claimed jobs.
CREATE TRIGGER IF NOT EXISTS work_pause_upgrade
AFTER UPDATE OF status,brief_revision ON missions
WHEN NEW.status<>OLD.status OR NEW.brief_revision<>OLD.brief_revision
BEGIN
    INSERT INTO work_events(work,revision,at,actor,edit)
    SELECT id,json_extract(state,'$.revision')+1,max(NEW.updated,json_extract(state,'$.updated')),
           'vapor','{"upgrade":{"change":"revoke"}}'
    FROM work_records WHERE owner='mission/'||OLD.id AND open=1
      AND json_extract(state,'$.upgrade.phase') IN ('proposed','authorized');
    UPDATE work_records SET state=json_set(state,
      '$.revision',json_extract(state,'$.revision')+1,
      '$.updated',max(NEW.updated,json_extract(state,'$.updated')),
      '$.upgrade.phase','revoked',
      '$.upgrade.changed',max(NEW.updated,json_extract(state,'$.updated')))
    WHERE owner='mission/'||OLD.id AND open=1
      AND json_extract(state,'$.upgrade.phase') IN ('proposed','authorized');
END;
