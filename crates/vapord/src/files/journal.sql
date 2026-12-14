-- Pending facts and notifications commit with the file transition. The durable
-- id covers retries after the daemon crashes between delivery and acknowledgement.
CREATE TABLE IF NOT EXISTS local_file_intent (
 seq INTEGER PRIMARY KEY AUTOINCREMENT,
 once_key TEXT UNIQUE,
 kind TEXT NOT NULL,
 file_id TEXT NOT NULL,
 cycle INTEGER,
 data TEXT NOT NULL DEFAULT '{}',
 retry_at INTEGER NOT NULL DEFAULT 0,
 delivered INTEGER NOT NULL DEFAULT 0 CHECK(delivered IN (0,1))
);
CREATE INDEX IF NOT EXISTS local_file_pending ON local_file_intent(seq) WHERE delivered=0;
CREATE TRIGGER IF NOT EXISTS local_file_trashed AFTER UPDATE OF trash_cycle ON file_manifest
WHEN new.trash_cycle IS NOT NULL AND old.trash_cycle IS NOT new.trash_cycle
BEGIN
 INSERT INTO local_file_intent(kind,file_id,cycle,data)
 SELECT 'file.trashed',new.id,t.cycle,json_object('id',new.id,'reason',CASE WHEN t.rule IS NULL THEN 'person' ELSE 'rule' END)
 FROM file_trash t WHERE t.cycle=new.trash_cycle;
 INSERT INTO local_file_intent(kind,file_id,cycle) VALUES('purge-notice',new.id,new.trash_cycle);
END;
CREATE TRIGGER IF NOT EXISTS local_file_restored AFTER UPDATE OF trash_cycle ON file_manifest
WHEN new.trash_cycle IS NULL AND old.trash_cycle IS NOT NULL
BEGIN
 INSERT INTO local_file_intent(kind,file_id,cycle,data)
 VALUES('file.restored',new.id,old.trash_cycle,json_object('id',new.id));
END;
CREATE TRIGGER IF NOT EXISTS local_file_removed AFTER UPDATE OF purged_at ON file_manifest
WHEN new.purged_at IS NOT NULL AND old.purged_at IS NULL
BEGIN
 INSERT INTO local_file_intent(kind,file_id,data) VALUES('file.removed',new.id,json_object('id',new.id));
END;
CREATE TRIGGER IF NOT EXISTS local_file_paused AFTER UPDATE OF paused_through ON file_purge_pause
WHEN new.paused_through IS NOT NULL AND old.paused_through IS NOT new.paused_through
BEGIN
 INSERT INTO local_file_intent(kind,file_id,cycle,data)
 SELECT 'files.purge.paused','storage',new.paused_through,
        json_object('files',COUNT(*),'bytes',COALESCE(SUM(f.bytes),0))
 FROM file_pause_member p JOIN file_manifest f ON f.id=p.file_id;
 INSERT INTO local_file_intent(kind,file_id,cycle,data)
 SELECT 'pause-notice','storage',new.paused_through,
        json_set(data,'$.actor',new.actor,'$.host',new.host)
 FROM local_file_intent WHERE seq=last_insert_rowid();
END;
CREATE TRIGGER IF NOT EXISTS local_file_resumed AFTER UPDATE OF paused_through ON file_purge_pause
WHEN new.paused_through IS NULL AND old.paused_through IS NOT NULL
BEGIN
 INSERT INTO local_file_intent(kind,file_id,cycle) VALUES('pause-cleared','storage',old.paused_through);
END;
CREATE TABLE IF NOT EXISTS local_file_audit (
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), scanned_at INTEGER NOT NULL, unknown_entries INTEGER NOT NULL
);

-- Once-only screening decisions keep their key. Other intents are dispensable
-- as soon as the consumer has acknowledged them.
CREATE TRIGGER IF NOT EXISTS local_file_acknowledged AFTER UPDATE OF delivered ON local_file_intent
WHEN new.delivered=1 AND new.once_key IS NULL
BEGIN
 DELETE FROM local_file_intent WHERE seq=new.seq;
END;
CREATE TABLE IF NOT EXISTS local_file_quota_notice (
 id INTEGER PRIMARY KEY AUTOINCREMENT, day INTEGER NOT NULL, scope TEXT NOT NULL,
 subject TEXT NOT NULL, renewed INTEGER NOT NULL DEFAULT 0, UNIQUE(day,scope,subject)
);
CREATE INDEX IF NOT EXISTS local_file_due_by_subject ON local_file_intent(file_id,retry_at,seq) WHERE delivered=0;

CREATE TABLE IF NOT EXISTS local_file_grant (
 file_id TEXT NOT NULL,
 session TEXT NOT NULL,
 PRIMARY KEY(file_id,session)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS local_file_version (
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), revision INTEGER NOT NULL CHECK(revision>=0)
);
INSERT OR IGNORE INTO local_file_version VALUES(1,0);
CREATE TRIGGER IF NOT EXISTS local_version_file_manifest_insert AFTER INSERT ON file_manifest
BEGIN
 UPDATE local_file_version SET revision=revision+1 WHERE singleton=1;
END;
CREATE TRIGGER IF NOT EXISTS local_version_file_manifest_update AFTER UPDATE ON file_manifest
WHEN old.metadata IS NOT new.metadata OR old.kind IS NOT new.kind OR old.bytes IS NOT new.bytes OR old.purged_at IS NOT new.purged_at OR old.trash_cycle IS NOT new.trash_cycle
BEGIN
 UPDATE local_file_version SET revision=revision+1 WHERE singleton=1;
END;
CREATE TRIGGER IF NOT EXISTS local_version_file_manifest_delete AFTER DELETE ON file_manifest
BEGIN
 UPDATE local_file_version SET revision=revision+1 WHERE singleton=1;
END;
CREATE TRIGGER IF NOT EXISTS local_version_file_holder_insert AFTER INSERT ON file_holder
BEGIN
 UPDATE local_file_version SET revision=revision+1 WHERE singleton=1;
END;
CREATE TRIGGER IF NOT EXISTS local_version_file_holder_update AFTER UPDATE ON file_holder
WHEN old.active IS NOT new.active
BEGIN
 UPDATE local_file_version SET revision=revision+1 WHERE singleton=1;
END;
CREATE TRIGGER IF NOT EXISTS local_version_file_holder_delete AFTER DELETE ON file_holder
BEGIN
 UPDATE local_file_version SET revision=revision+1 WHERE singleton=1;
END;
CREATE TRIGGER IF NOT EXISTS local_version_file_pin_insert AFTER INSERT ON file_pin
BEGIN
 UPDATE local_file_version SET revision=revision+1 WHERE singleton=1;
END;
CREATE TRIGGER IF NOT EXISTS local_version_file_pin_delete AFTER DELETE ON file_pin
BEGIN
 UPDATE local_file_version SET revision=revision+1 WHERE singleton=1;
END;
CREATE TRIGGER IF NOT EXISTS local_version_file_trash_update AFTER UPDATE ON file_trash
WHEN old.noticed_at IS NOT new.noticed_at
BEGIN
 UPDATE local_file_version SET revision=revision+1 WHERE singleton=1;
END;
