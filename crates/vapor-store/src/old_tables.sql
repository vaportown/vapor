-- For tests: some of what 0.7.84 made and this version leaves alone, with triggers that write
-- there at every change.
CREATE TABLE _vapor_outbox(pk TEXT NOT NULL);
CREATE TABLE plugin_forum__threads(
    id TEXT PRIMARY KEY, project TEXT NOT NULL, title TEXT NOT NULL, status TEXT NOT NULL,
    created_by TEXT NOT NULL, hlc TEXT NOT NULL, envelope_json TEXT NOT NULL DEFAULT '{}',
    created_at_secs INTEGER NOT NULL, updated_at_secs INTEGER NOT NULL);
CREATE TABLE plugin_forum__posts(
    id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, project TEXT NOT NULL, author TEXT NOT NULL,
    body TEXT NOT NULL, hlc TEXT NOT NULL, envelope_json TEXT NOT NULL DEFAULT '{}',
    created_at_secs INTEGER NOT NULL);
CREATE TABLE plugin_forum__questions(
    id TEXT PRIMARY KEY, project TEXT NOT NULL, audience TEXT NOT NULL, author TEXT NOT NULL,
    question TEXT NOT NULL, answer TEXT, answered_by TEXT, promoted_decision_id TEXT,
    hlc TEXT NOT NULL, envelope_json TEXT NOT NULL DEFAULT '{}',
    created_at_secs INTEGER NOT NULL, updated_at_secs INTEGER NOT NULL);
CREATE TABLE mission_records(
    id TEXT PRIMARY KEY, host TEXT NOT NULL, project TEXT NOT NULL, data TEXT NOT NULL,
    due INTEGER, affordable_at INTEGER, waiting_question TEXT);
CREATE TABLE mission_runs(
    id TEXT PRIMARY KEY, host TEXT NOT NULL,
    mission_id TEXT NOT NULL REFERENCES mission_records(id),
    reserve INTEGER NOT NULL CHECK(reserve > 0), started INTEGER NOT NULL,
    brief_generation INTEGER NOT NULL, admission TEXT NOT NULL,
    launch_claimed INTEGER NOT NULL DEFAULT 0, checkpoint TEXT,
    settled INTEGER NOT NULL DEFAULT 0, retry_count INTEGER NOT NULL DEFAULT 0,
    retry_at INTEGER NOT NULL DEFAULT 0, actual INTEGER CHECK(actual >= 0),
    price_basis TEXT CHECK(price_basis IS NULL OR actual IS NOT NULL));
CREATE TABLE mission_question_receipts(
    mission_id TEXT NOT NULL REFERENCES mission_records(id), question TEXT NOT NULL,
    PRIMARY KEY(mission_id,question));
CREATE TRIGGER trg_core_tasks_outbox_ins AFTER INSERT ON core_tasks
BEGIN INSERT INTO _vapor_outbox VALUES(NEW.id); END;
CREATE TRIGGER trg_core_tasks_outbox_upd AFTER UPDATE ON core_tasks
BEGIN INSERT INTO _vapor_outbox VALUES(NEW.id); END;
CREATE TRIGGER mission_forum_insert AFTER INSERT ON plugin_forum__questions
BEGIN UPDATE mission_records SET due=1; END;
CREATE TRIGGER mission_forum_answer AFTER UPDATE OF answer ON plugin_forum__questions
BEGIN UPDATE mission_records SET due=1; END;
CREATE TRIGGER vapor_mission_mailbox_changed AFTER UPDATE OF state ON notifications
BEGIN UPDATE mission_records SET due=1; END;
