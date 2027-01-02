-- Notification records, their deliveries, and the requests that changed them.
CREATE TABLE IF NOT EXISTS notifications (
    id TEXT PRIMARY KEY,
    key TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('needs_you', 'report', 'problem')),
    need TEXT,
    -- origin.how: declared, detected, or extracted; the signal is beside it.
    origin TEXT NOT NULL,
    signal TEXT NOT NULL,
    urgency TEXT NOT NULL,
    session TEXT,
    mission TEXT,
    harness TEXT,
    title TEXT NOT NULL,
    body TEXT,
    detail TEXT,
    -- JSON: the request, the references, and the group a turn's items share.
    request TEXT,
    refs TEXT NOT NULL,
    grp TEXT,
    state TEXT NOT NULL CHECK(state IN ('open', 'acknowledged', 'resolved')),
    snoozed_until INTEGER,
    resolution TEXT,
    count INTEGER NOT NULL CHECK(count > 0),
    round INTEGER NOT NULL CHECK(round >= 0),
    remind_at INTEGER,
    -- When the record next needs the clock: expiry, snooze end, or reminder.
    due INTEGER,
    opened INTEGER NOT NULL,
    -- When the content last changed: the version an answer's seen_updated names.
    updated INTEGER NOT NULL,
    -- When anything about the record last changed.
    changed INTEGER NOT NULL
);
-- One unresolved record per key.
CREATE UNIQUE INDEX IF NOT EXISTS notifications_one_open ON notifications(key) WHERE state <> 'resolved';
CREATE INDEX IF NOT EXISTS notifications_due ON notifications(due) WHERE due IS NOT NULL;
CREATE INDEX IF NOT EXISTS notifications_session ON notifications(session, key) WHERE state <> 'resolved';
CREATE INDEX IF NOT EXISTS notifications_resolved ON notifications(changed) WHERE state = 'resolved';
CREATE INDEX IF NOT EXISTS notifications_key_opened ON notifications(key, opened DESC);
-- Requests on the fuel chart include resolved ones, without their text.
CREATE INDEX IF NOT EXISTS notifications_fuel ON notifications(opened, id)
    WHERE kind='needs_you' AND urgency<>'passive' AND (session IS NOT NULL OR mission IS NOT NULL);
-- Native answer forms page eligible records in stable creation order.
CREATE INDEX IF NOT EXISTS notifications_mailbox_opened ON notifications(opened DESC, id)
    WHERE state <> 'resolved' AND kind = 'needs_you' AND json_extract(request, '$.answer_path') = 'mailbox';
-- Each write through a route names a request id, so a repeat answers as the first did.
-- The writer is `user` or `session/<id>`: a repeat from another writer is refused.
CREATE TABLE IF NOT EXISTS notification_commands (
    request_id TEXT PRIMARY KEY,
    writer TEXT NOT NULL,
    notification TEXT NOT NULL,
    verb TEXT NOT NULL,
    response TEXT NOT NULL,
    created INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS notification_commands_created ON notification_commands(created);
-- One showing of a record on one surface. A round is one time the record was due
-- to be shown: its opening, then each reminder or snooze that ended.
CREATE TABLE IF NOT EXISTS notification_deliveries (
    notification TEXT NOT NULL,
    surface TEXT NOT NULL,
    device TEXT NOT NULL,
    round INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('pending', 'suppressed')),
    reason TEXT,
    firing TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(notification, surface, device, round)
) WITHOUT ROWID;

-- The answer and observed generation are one logical submission. Only their
-- fingerprint is needed in addition to the receipt kept by older hosts.
CREATE TABLE IF NOT EXISTS _vapor_notification_answer_inputs (
    request_id TEXT PRIMARY KEY, digest BLOB NOT NULL
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS vapor_forget_notification_input AFTER DELETE ON notification_commands BEGIN
    DELETE FROM _vapor_notification_answer_inputs WHERE request_id=OLD.request_id;
END;

-- [queue.person-answers] The record, event and command receipt never carry images or the
-- person's request for more evidence. Only an open decision needs those bytes.
CREATE TABLE IF NOT EXISTS _vapor_notification_decisions (
    notification TEXT PRIMARY KEY,
    revision BLOB NOT NULL,
    before_png BLOB,
    after_png BLOB,
    requested TEXT,
    requested_from INTEGER
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS vapor_close_decision AFTER UPDATE OF state ON notifications
WHEN NEW.state='resolved' AND OLD.signal IN ('decision','comparison') BEGIN
    UPDATE _vapor_notification_decisions
       SET before_png=NULL, after_png=NULL, requested=NULL, requested_from=NULL
     WHERE notification=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS vapor_forget_decision AFTER UPDATE OF title ON notifications
WHEN NEW.title='' AND OLD.signal IN ('decision','comparison') BEGIN
    DELETE FROM _vapor_notification_decisions WHERE notification=NEW.id;
END;
