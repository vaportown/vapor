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
DROP TRIGGER IF EXISTS vapor_mission_mailbox_changed;
