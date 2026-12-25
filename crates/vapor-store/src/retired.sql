-- The version before this one can still open this database. So the tables of the features that
-- are gone stay, with their rows, and nothing here writes to them. These triggers did, at every
-- change of a session, a question, or a notification. That version makes them again when it
-- opens the database.
DROP TRIGGER IF EXISTS trg_core_tasks_outbox_ins;
DROP TRIGGER IF EXISTS trg_core_tasks_outbox_upd;
DROP TRIGGER IF EXISTS mission_forum_insert;
DROP TRIGGER IF EXISTS mission_forum_answer;
DROP TRIGGER IF EXISTS vapor_mission_mailbox_changed;
-- It kept a second copy of a session's facets for sync. Without this, it would put that older
-- copy back at the session's next change.
INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES('sync.session_facets','off');
