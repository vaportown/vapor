-- A condition outlives a watch, but only as long as the message itself.
CREATE TABLE IF NOT EXISTS peer_conditions (
    message TEXT PRIMARY KEY REFERENCES session_inbox(id) ON DELETE CASCADE,
    host TEXT NOT NULL,
    url TEXT,
    work INTEGER REFERENCES work_records(id),
    resolution TEXT CHECK(resolution IN ('merged','finished','cancelled')),
    resolved_at INTEGER,
    CHECK((url IS NULL) <> (work IS NULL))
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS peer_pull ON peer_conditions(host,url,resolution) WHERE url IS NOT NULL;
CREATE INDEX IF NOT EXISTS peer_work ON peer_conditions(work) WHERE resolution IS NULL;
CREATE INDEX IF NOT EXISTS peer_replies ON session_inbox_meta(reply_to_id) WHERE reply_to_id IS NOT NULL;

-- Older hosts could leave a reply address open through a sender reset.
-- Only new questions register a wait. Never infer one from old messages.
CREATE TABLE IF NOT EXISTS peer_waits (
    message TEXT PRIMARY KEY REFERENCES session_inbox(id) ON DELETE CASCADE,
    sender TEXT NOT NULL,
    created INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS peer_waits_by_sender ON peer_waits(sender,created);
CREATE TRIGGER IF NOT EXISTS peer_claimed AFTER UPDATE OF state ON session_inbox
WHEN OLD.source='msg' AND OLD.state='queued' AND NEW.state<>'queued'
BEGIN
    DELETE FROM peer_waits WHERE message=NEW.id;
END;

-- Reuse the stored lines. A prompt too long to type names its first message.
CREATE TABLE IF NOT EXISTS peer_batches (
    message TEXT PRIMARY KEY REFERENCES session_inbox(id) ON DELETE CASCADE,
    batch TEXT NOT NULL,
    opened INTEGER,
    revoked INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS peer_members ON peer_batches(batch);
CREATE INDEX IF NOT EXISTS peer_unread ON peer_batches(message) WHERE opened IS NULL AND revoked IS NULL;

-- Match the reducer's own receipt. A queued merge, a cancelled watch,
-- and an old row without the actual merged head prove nothing.
CREATE VIEW IF NOT EXISTS peer_merges AS
SELECT id,host,url FROM landings
WHERE phase IN ('merged','advisory') AND length(head_sha) IN (40,64)
  AND head_sha NOT GLOB '*[^0-9a-f]*'
  AND substr(url,-length('/'||repo||'/pull/'||pr))='/'||repo||'/pull/'||pr
  AND CASE WHEN json_valid(state_json) THEN
    json_extract(state_json,'$.phase')=phase
    AND json_extract(state_json,'$.url')=url
    AND json_extract(state_json,'$.repo')=repo
    AND json_extract(state_json,'$.pr')=pr
    AND json_extract(state_json,'$.head_sha')=head_sha
    AND json_extract(state_json,'$.merged_head')=head_sha
  END;

-- The evidence and the resolution commit together, even on an older host.
CREATE TRIGGER IF NOT EXISTS peer_merged AFTER UPDATE OF phase ON landings
WHEN NEW.phase IN ('merged','advisory')
BEGIN
    UPDATE peer_conditions SET resolution='merged',resolved_at=NEW.updated
    WHERE host=NEW.host AND url=NEW.url AND resolution IS NULL
      AND EXISTS (SELECT 1 FROM peer_merges WHERE id=NEW.id);
END;

CREATE TRIGGER IF NOT EXISTS peer_closed AFTER UPDATE OF open ON work_records
WHEN OLD.open AND NOT NEW.open
BEGIN
    UPDATE peer_conditions SET
        resolution=CASE WHEN json_extract(NEW.state,'$.cancelled') THEN 'cancelled' ELSE 'finished' END,
        resolved_at=json_extract(NEW.state,'$.updated')
    WHERE work=NEW.id AND resolution IS NULL;
END;

-- A wrapper may already have typed a claim. Leave its receipt and any
-- companions intact. A lost claim will retire before it can be offered again.
CREATE TRIGGER IF NOT EXISTS peer_retire AFTER UPDATE OF resolution ON peer_conditions
WHEN NEW.resolution IS NOT NULL
BEGIN
    UPDATE session_inbox SET outcome='resolved',
        state=CASE WHEN state='queued' THEN 'failed' ELSE state END,
        settled_at=CASE WHEN state='queued' THEN max(created,NEW.resolved_at) ELSE settled_at END
    WHERE id=NEW.message AND state IN ('queued','claimed');
END;

-- A previous daemon can still take a reply or recover a timed-out
-- claim. Keep both operations subject to the original stopping point.
CREATE TRIGGER IF NOT EXISTS peer_reply AFTER INSERT ON session_inbox_meta
WHEN NEW.reply_to_id IS NOT NULL
BEGIN
    INSERT OR IGNORE INTO peer_conditions(message,host,url,work)
    SELECT NEW.message_id,host,url,work FROM peer_conditions WHERE message=NEW.reply_to_id;
    UPDATE peer_conditions SET
        (resolution,resolved_at)=(SELECT resolution,resolved_at FROM peer_conditions WHERE message=NEW.reply_to_id)
    WHERE message=NEW.message_id AND resolution IS NULL;
END;

CREATE TRIGGER IF NOT EXISTS peer_claim_expired AFTER UPDATE OF state ON session_inbox
WHEN OLD.state='claimed' AND NEW.state='queued' AND NEW.outcome='resolved'
BEGIN
    UPDATE session_inbox SET state='failed',
        settled_at=max(created,(SELECT resolved_at FROM peer_conditions WHERE message=NEW.id))
    WHERE id=NEW.id;
END;
