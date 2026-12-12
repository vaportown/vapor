-- Each host-local row covers one device, one immutable review and at most one committed answer.
CREATE TABLE IF NOT EXISTS _vapor_paired_answers(
    id TEXT PRIMARY KEY, host TEXT NOT NULL, issuer TEXT NOT NULL, audience TEXT NOT NULL,
    account TEXT NOT NULL, host_device TEXT NOT NULL, phone TEXT NOT NULL, notification TEXT NOT NULL,
    seen INTEGER NOT NULL, actions TEXT NOT NULL, form_digest BLOB NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('pending','active','spent','elsewhere','withdrawn')),
    request_id TEXT, input_digest BLOB
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS vapor_paired_answers_by_notification ON _vapor_paired_answers(notification);
CREATE TRIGGER IF NOT EXISTS vapor_paired_answer_created AFTER INSERT ON _vapor_paired_answers BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS vapor_paired_answer_changed AFTER UPDATE ON _vapor_paired_answers BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
CREATE TRIGGER IF NOT EXISTS vapor_paired_answer_removed AFTER DELETE ON _vapor_paired_answers BEGIN
    UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;
END;
-- Reminders and duplicate reports update delivery counters without replacing the form.
-- Compare nullable source fields too, even if the timestamp did not advance.
DROP TRIGGER IF EXISTS vapor_paired_answer_source_updated;
CREATE TRIGGER IF NOT EXISTS vapor_paired_answer_source_revision AFTER UPDATE ON notifications
WHEN (OLD.id,OLD.key,OLD.kind,OLD.need,OLD.origin,OLD.signal,OLD.urgency,OLD.session,OLD.mission,
      OLD.harness,OLD.title,OLD.body,OLD.detail,OLD.request,OLD.refs,OLD.grp,OLD.state,
      OLD.snoozed_until,OLD.resolution,OLD.opened,OLD.updated)
  IS NOT
     (NEW.id,NEW.key,NEW.kind,NEW.need,NEW.origin,NEW.signal,NEW.urgency,NEW.session,NEW.mission,
      NEW.harness,NEW.title,NEW.body,NEW.detail,NEW.request,NEW.refs,NEW.grp,NEW.state,
      NEW.snoozed_until,NEW.resolution,NEW.opened,NEW.updated)
BEGIN
    UPDATE _vapor_paired_answers SET state=CASE WHEN NEW.state='resolved' AND state='active'
        THEN 'elsewhere' ELSE 'withdrawn' END
        WHERE notification=OLD.id AND state IN ('pending','active');
END;
CREATE TRIGGER IF NOT EXISTS vapor_paired_answer_source_deleted AFTER DELETE ON notifications BEGIN
    UPDATE _vapor_paired_answers SET state='withdrawn'
        WHERE notification=OLD.id AND state IN ('pending','active','elsewhere');
END;
-- Also covers SQLite REPLACE with recursive delete triggers disabled.
CREATE TRIGGER IF NOT EXISTS vapor_paired_answer_source_inserted AFTER INSERT ON notifications BEGIN
    UPDATE _vapor_paired_answers SET state='withdrawn'
        WHERE notification=NEW.id AND state IN ('pending','active','elsewhere');
END;
