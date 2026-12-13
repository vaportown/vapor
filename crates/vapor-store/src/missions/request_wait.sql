-- A wait belongs to the Mission pass that declared the host-local mailbox.
-- The command and pass tables retain the existing admission and accounting receipts.
CREATE TABLE IF NOT EXISTS _vapor_mission_request_waits (
    origin TEXT PRIMARY KEY REFERENCES mission_runs(id),
    key TEXT NOT NULL UNIQUE,
    host TEXT NOT NULL, mission TEXT NOT NULL, generation INTEGER NOT NULL,
    notification TEXT NOT NULL UNIQUE, seen INTEGER NOT NULL
) WITHOUT ROWID;
CREATE VIEW IF NOT EXISTS _vapor_mission_mailboxes AS
    SELECT b.*, n.state, json_extract(n.resolution,'$.reason') AS reason
    FROM _vapor_mission_request_waits b JOIN notifications n ON n.id=b.notification
    WHERE n.session=b.origin AND n.mission=b.mission AND n.updated=b.seen
      AND n.key GLOB 'session/' || b.origin || '/ask/*'
      AND n.origin='declared' AND n.kind='needs_you' AND n.need='question'
      AND json_extract(n.request,'$.answer_path')='mailbox'
      AND (json_extract(n.resolution,'$.action') IS NOT 'reply'
           OR json_type(n.resolution,'$.text')='text');
-- Both the committed disposition and the resulting eligibility survive event loss.
-- A paused, ended, busy, or unfunded Mission keeps its NULL scheduling deadline.
CREATE TRIGGER IF NOT EXISTS vapor_mission_mailbox_changed AFTER UPDATE OF state,updated,resolution ON notifications
WHEN NEW.state IS NOT OLD.state OR NEW.updated IS NOT OLD.updated OR NEW.resolution IS NOT OLD.resolution BEGIN
    UPDATE mission_records SET due=CASE WHEN EXISTS(
        SELECT 1 FROM _vapor_mission_mailboxes b
        WHERE b.notification=NEW.id AND b.reason IN ('answered','expired')
          AND b.host=mission_records.host AND b.mission=mission_records.id
          AND b.generation=json_extract(mission_records.data,'$.brief_generation')
    ) THEN affordable_at ELSE NULL END
    WHERE id=(SELECT mission FROM _vapor_mission_request_waits WHERE notification=NEW.id)
      AND json_extract(data,'$.mission.brief.wake.kind')='event'
      AND json_extract(data,'$.mission.brief.wake.key')=(SELECT key FROM _vapor_mission_request_waits WHERE notification=NEW.id)
      AND json_extract(data,'$.mission.status')='active' AND json_extract(data,'$.mission.active_run_id') IS NULL;
END;
