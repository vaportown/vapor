-- The person authorizes one disclosure to an existing local wrapper. Nothing in this journal
-- is replicated, and neither its source address nor its receipt contains the selected text.
CREATE TABLE IF NOT EXISTS _vapor_selection_effects(
    host TEXT NOT NULL, request TEXT NOT NULL, args TEXT NOT NULL,
    project TEXT NOT NULL, quote TEXT NOT NULL, revision TEXT NOT NULL, task TEXT NOT NULL,
    incarnation TEXT NOT NULL, generation TEXT NOT NULL, wrapper TEXT NOT NULL, pid INTEGER NOT NULL,
    destination TEXT NOT NULL, receipt TEXT NOT NULL,
    phase TEXT NOT NULL CHECK(phase IN ('prepared','queued','outcome_unknown','delivered','refused')),
    expires INTEGER NOT NULL, listed_at INTEGER, started INTEGER, settled INTEGER,
    PRIMARY KEY(host,request)
) WITHOUT ROWID;
-- Optional references for financial selections. Existing Forum receipts keep their
-- exact original schema. Older readers look up an empty quote and fail closed.
CREATE TABLE IF NOT EXISTS _vapor_selection_marks(
    host TEXT NOT NULL, request TEXT NOT NULL, fuel_grant TEXT NOT NULL, mark TEXT NOT NULL,
    PRIMARY KEY(host,request)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_selection_listing ON _vapor_selection_effects(task,listed_at) WHERE listed_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_selection_expiry ON _vapor_selection_effects(listed_at) WHERE listed_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_selection_wrapper ON _vapor_selection_effects(host,wrapper,expires,request) WHERE phase='queued';
CREATE INDEX IF NOT EXISTS idx_selection_pending_task ON _vapor_selection_effects(task) WHERE phase IN ('prepared','queued');
CREATE INDEX IF NOT EXISTS idx_selection_pending_quote ON _vapor_selection_effects(host,quote) WHERE phase IN ('prepared','queued');

-- A receiver losing and regaining its old identifiers cannot inherit consent.
CREATE TRIGGER IF NOT EXISTS selection_source_removed AFTER DELETE ON _vapor_view_sources BEGIN
    UPDATE _vapor_selection_effects SET phase='refused' WHERE task=OLD.task AND phase IN ('prepared','queued');
END;
CREATE TRIGGER IF NOT EXISTS selection_receiver_changed AFTER UPDATE OF record_json ON core_tasks
WHEN json_extract(OLD.record_json,'$.session_id','$.pid','$.provider','$.account_id','$.model')
     IS NOT json_extract(NEW.record_json,'$.session_id','$.pid','$.provider','$.account_id','$.model')
  OR json_extract(NEW.record_json,'$.state') IN ('exited','failed')
BEGIN
    UPDATE _vapor_selection_effects SET phase='refused' WHERE task=OLD.id AND phase IN ('prepared','queued');
END;
CREATE TRIGGER IF NOT EXISTS selection_forgotten AFTER DELETE ON _vapor_forum_quotes BEGIN
    UPDATE _vapor_selection_effects SET phase='refused' WHERE host=OLD.host_id AND quote=OLD.request_id
      AND phase IN ('prepared','queued');
END;
CREATE TRIGGER IF NOT EXISTS selection_created AFTER INSERT ON _vapor_selection_effects BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS selection_advanced AFTER UPDATE OF phase,settled ON _vapor_selection_effects
WHEN OLD.phase!=NEW.phase OR OLD.settled IS NOT NEW.settled BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
