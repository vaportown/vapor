-- Copyright 2026 XTE Industries LLC
-- SPDX-License-Identifier: FSL-1.1-MIT

-- SQLite cannot extend an existing CHECK constraint with ALTER TABLE.
-- The caller has checked the source shape and holds the transaction throughout.
CREATE TABLE mission_inbox_upgrade (
    id TEXT PRIMARY KEY, session TEXT NOT NULL, wrapper_session TEXT NOT NULL,
    text TEXT NOT NULL, source TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('queued','claimed','delivered','failed','cancelled')),
    created INTEGER NOT NULL, claimed_at INTEGER, settled_at INTEGER, outcome TEXT,
    carrier TEXT, requeue INTEGER NOT NULL DEFAULT 1 CHECK(requeue IN (0,1))
);
INSERT INTO mission_inbox_upgrade(rowid,id,session,wrapper_session,text,source,state,
                                  created,claimed_at,settled_at,outcome,carrier)
    SELECT rowid,id,session,wrapper_session,text,source,state,created,claimed_at,
           settled_at,outcome,carrier FROM session_inbox;
DROP TABLE session_inbox;
ALTER TABLE mission_inbox_upgrade RENAME TO session_inbox;
CREATE INDEX session_inbox_waiting ON session_inbox(wrapper_session,created)
    WHERE state IN ('queued','claimed');
-- An older daemon can still open this database. Its ordinary claim timeout
-- cannot put an already claimed non-repeatable message back into circulation.
CREATE TRIGGER mission_inbox_never_repeat BEFORE UPDATE OF state ON session_inbox
    WHEN OLD.requeue=0 AND OLD.state='claimed' AND NEW.state='queued'
    BEGIN SELECT RAISE(IGNORE); END;
