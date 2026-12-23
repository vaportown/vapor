-- For tests: a part of what 0.7.84 made in its database, word for word, that this version neither
-- makes nor drops. The triggers in it wrote at every change of a session or a notification.
CREATE TABLE _vapor_sync_suppress (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    suppress INTEGER NOT NULL DEFAULT 0
);
INSERT INTO _vapor_sync_suppress VALUES(1,0);
CREATE TABLE _vapor_outbox (
    local_seq INTEGER PRIMARY KEY AUTOINCREMENT,
    namespace TEXT NOT NULL,
    table_name TEXT NOT NULL,
    pk TEXT NOT NULL,
    op TEXT NOT NULL,
    hlc TEXT NOT NULL,
    fence INTEGER NOT NULL DEFAULT 0,
    changed_cols_json TEXT NOT NULL DEFAULT '[]',
    envelope_json TEXT NOT NULL DEFAULT '{}',
    UNIQUE(namespace, table_name, pk)
);
CREATE TRIGGER trg_core_tasks_outbox_ins
AFTER INSERT ON core_tasks
WHEN (SELECT suppress FROM _vapor_sync_suppress WHERE id = 1) = 0
BEGIN
    DELETE FROM _vapor_outbox WHERE namespace = 'core' AND table_name = 'core_tasks' AND pk = NEW.id;
    INSERT INTO _vapor_outbox (namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json)
    VALUES (
        'core',
        'core_tasks',
        NEW.id,
        CASE WHEN NEW.deleted = 1 THEN 'delete' ELSE 'upsert' END,
        NEW.hlc,
        NEW.fence,
        NEW.changed_cols_json,
        NEW.envelope_json
    );
END;
CREATE TRIGGER trg_core_tasks_outbox_upd
AFTER UPDATE ON core_tasks
WHEN (SELECT suppress FROM _vapor_sync_suppress WHERE id = 1) = 0
BEGIN
    DELETE FROM _vapor_outbox WHERE namespace = 'core' AND table_name = 'core_tasks' AND pk = NEW.id;
    INSERT INTO _vapor_outbox (namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json)
    VALUES (
        'core',
        'core_tasks',
        NEW.id,
        CASE WHEN NEW.deleted = 1 THEN 'delete' ELSE 'upsert' END,
        NEW.hlc,
        NEW.fence,
        NEW.changed_cols_json,
        NEW.envelope_json
    );
END;
CREATE TABLE plugin_forum__threads (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    title TEXT NOT NULL,
    status TEXT NOT NULL,
    created_by TEXT NOT NULL,
    hlc TEXT NOT NULL,
    envelope_json TEXT NOT NULL DEFAULT '{}',
    created_at_secs INTEGER NOT NULL,
    updated_at_secs INTEGER NOT NULL
);
CREATE TABLE plugin_forum__posts (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    project TEXT NOT NULL,
    author TEXT NOT NULL,
    body TEXT NOT NULL,
    hlc TEXT NOT NULL,
    envelope_json TEXT NOT NULL DEFAULT '{}',
    created_at_secs INTEGER NOT NULL
);
CREATE TABLE plugin_forum__questions (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    audience TEXT NOT NULL,
    author TEXT NOT NULL,
    question TEXT NOT NULL,
    answer TEXT,
    answered_by TEXT,
    promoted_decision_id TEXT,
    hlc TEXT NOT NULL,
    envelope_json TEXT NOT NULL DEFAULT '{}',
    created_at_secs INTEGER NOT NULL,
    updated_at_secs INTEGER NOT NULL
);
CREATE TABLE plugin_forum__decisions (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    status TEXT NOT NULL,
    author TEXT NOT NULL,
    hlc TEXT NOT NULL,
    envelope_json TEXT NOT NULL DEFAULT '{}',
    created_at_secs INTEGER NOT NULL,
    updated_at_secs INTEGER NOT NULL
);
CREATE TABLE _vapor_forum_fields (
    table_name TEXT NOT NULL, pk TEXT NOT NULL, field TEXT NOT NULL,
    value_json TEXT NOT NULL, stamp TEXT NOT NULL,
    PRIMARY KEY(table_name, pk, field)
) WITHOUT ROWID;
CREATE TABLE _vapor_upload_grant (
    id INTEGER PRIMARY KEY CHECK(id=1),
    binding TEXT,
    generation TEXT NOT NULL DEFAULT (hex(randomblob(32))),
    changes INTEGER NOT NULL DEFAULT 0 CHECK(typeof(changes)='integer'),
    through INTEGER NOT NULL DEFAULT 0 CHECK(through>=0),
    seen INTEGER NOT NULL DEFAULT 0,
    queued INTEGER NOT NULL DEFAULT 0 CHECK(queued BETWEEN 0 AND 7),
    future INTEGER NOT NULL DEFAULT 0 CHECK(future BETWEEN 0 AND 7)
);
CREATE TABLE _vapor_upload_ready (
    local_seq INTEGER PRIMARY KEY REFERENCES _vapor_outbox(local_seq) ON DELETE CASCADE
);
CREATE TABLE _vapor_sync_conflicts (
    local_seq INTEGER PRIMARY KEY,
    namespace TEXT NOT NULL,
    table_name TEXT NOT NULL,
    pk TEXT NOT NULL,
    reason TEXT NOT NULL,
    server_seq INTEGER NOT NULL,
    fence INTEGER NOT NULL,
    op_json TEXT NOT NULL,
    title_base TEXT,
    rebase_seq INTEGER UNIQUE
);
CREATE TABLE plugin_forum__answer_revisions (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    question_id TEXT NOT NULL,
    answer_hlc TEXT NOT NULL,
    envelope_json TEXT NOT NULL
) WITHOUT ROWID;
CREATE VIEW _vapor_forum_questions AS
SELECT q.id,q.project,q.audience,q.author,q.question,q.answer,q.answered_by,
       q.created_at_secs,q.updated_at_secs,q.hlc,q.envelope_json,
       q.promoted_decision_id AS requested_decision,
       CASE WHEN d.project=q.project AND d.title=q.question AND d.summary=q.answer
                 AND d.author=q.answered_by
                 AND (json_extract(d.envelope_json,'$.answer_revision_id') IS NULL
                      OR json_extract(d.envelope_json,'$.answer_revision_id')
                         =json_extract(q.envelope_json,'$.answer_revision_id'))
            THEN d.id END AS promoted_decision_id,
       coalesce(json_extract(q.envelope_json,'$.answer_revision_id'), (
           SELECT r.id FROM plugin_forum__answer_revisions r
           WHERE r.question_id=q.id AND r.project=q.project
             AND r.answer_hlc=coalesce((
                SELECT stamp FROM _vapor_forum_fields
                WHERE table_name='questions' AND pk=q.id AND field='answer'
             ),q.hlc)
             AND json_extract(r.envelope_json,'$.answer')=q.answer
             AND json_extract(r.envelope_json,'$.answered_by') IS q.answered_by
           ORDER BY r.id DESC LIMIT 1
       )) AS selected_id
FROM plugin_forum__questions q
LEFT JOIN plugin_forum__decisions d ON q.promoted_decision_id=d.id;
CREATE VIEW _vapor_resolved_answers AS
SELECT q.id,q.project,q.answer FROM _vapor_forum_questions q
WHERE q.answer IS NOT NULL AND q.requested_decision IS q.promoted_decision_id
  -- A rejected conditional choice needs review even when no newer
  -- relay page remains. The same rule drives the review list and the
  -- Mission, so selecting the displayed revision again is an explicit edit.
  AND (json_extract(q.envelope_json,'$.answer_selection') IS NULL OR NOT EXISTS (
        SELECT 1 FROM _vapor_sync_conflicts c
        WHERE c.namespace='plugin:forum' AND c.table_name='questions' AND c.pk=q.id
          AND json_extract(c.op_json,'$.hlc')=(
            SELECT stamp FROM _vapor_forum_fields
            WHERE table_name='questions' AND pk=q.id AND field='answer'
          )
    ))
  AND (q.selected_id IS NULL OR EXISTS (
    SELECT 1 FROM plugin_forum__answer_revisions r
    WHERE r.id=q.selected_id AND r.project=q.project AND r.question_id=q.id
      AND json_extract(r.envelope_json,'$.answer') IS json_extract(q.envelope_json,'$.answer')
      AND json_extract(r.envelope_json,'$.answered_by') IS json_extract(q.envelope_json,'$.answered_by')
      AND json_extract(r.envelope_json,'$.promoted_decision_id') IS q.promoted_decision_id
      AND json_extract(r.envelope_json,'$.updated_at_secs')=q.updated_at_secs
  ))
  AND NOT EXISTS (
    SELECT 1 FROM plugin_forum__answer_revisions r
    WHERE r.question_id=q.id AND r.project=q.project AND r.id IS NOT q.selected_id
      AND NOT EXISTS (
        SELECT 1 FROM json_each(q.envelope_json,'$.answer_selection.seen') s
        WHERE s.value=r.id
      )
  );
CREATE VIEW _vapor_pending_questions AS
SELECT o.pk, coalesce(json_extract(o.envelope_json,'$._col_hlcs.answer'),o.hlc) AS stamp,
       NOT EXISTS (SELECT 1 FROM _vapor_upload_grant)
       OR (o.local_seq IN (SELECT local_seq FROM _vapor_upload_ready)
           AND a.value=(SELECT binding FROM _vapor_upload_grant)) AS ready
FROM _vapor_outbox o JOIN _vapor_meta a ON a.key='sync_account'
WHERE o.namespace='plugin:forum' AND o.table_name='questions'
  AND NOT EXISTS (SELECT 1 FROM _vapor_meta WHERE key='sync_legacy_off');
CREATE VIEW _vapor_mission_answers AS
SELECT a.id,a.project,a.answer FROM _vapor_resolved_answers a
JOIN plugin_forum__questions q ON q.id=a.id
WHERE json_extract(q.envelope_json,'$.answer_selection') IS NULL
   OR NOT EXISTS (SELECT 1 FROM _vapor_meta WHERE key='sync_account')
   OR NOT EXISTS (SELECT 1 FROM _vapor_pending_questions WHERE pk=q.id AND ready);
CREATE TABLE mission_records (
    id TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    project TEXT NOT NULL,
    data TEXT NOT NULL,
    due INTEGER,
    affordable_at INTEGER,
    waiting_question TEXT
);
CREATE TABLE mission_runs (
    id TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    mission_id TEXT NOT NULL REFERENCES mission_records(id),
    reserve INTEGER NOT NULL CHECK(reserve > 0),
    started INTEGER NOT NULL,
    brief_generation INTEGER NOT NULL,
    admission TEXT NOT NULL,
    launch_claimed INTEGER NOT NULL DEFAULT 0,
    checkpoint TEXT,
    settled INTEGER NOT NULL DEFAULT 0,
    retry_count INTEGER NOT NULL DEFAULT 0,
    retry_at INTEGER NOT NULL DEFAULT 0,
    actual INTEGER CHECK(actual >= 0),
    price_basis TEXT CHECK(price_basis IS NULL OR actual IS NOT NULL)
);
CREATE TABLE mission_question_receipts (
    mission_id TEXT NOT NULL REFERENCES mission_records(id),
    question TEXT NOT NULL,
    PRIMARY KEY(mission_id,question)
);
CREATE TRIGGER mission_forum_insert AFTER INSERT ON plugin_forum__questions
WHEN NEW.answer IS NOT NULL
BEGIN
    UPDATE mission_records SET due=affordable_at
    WHERE waiting_question=NEW.id AND project=NEW.project;
END;
CREATE TRIGGER mission_forum_answer AFTER UPDATE OF answer ON plugin_forum__questions
WHEN NEW.answer IS NOT NULL AND OLD.answer IS NOT NEW.answer
BEGIN
    UPDATE mission_records SET due=affordable_at
    WHERE waiting_question=NEW.id AND project=NEW.project;
END;
CREATE TABLE _vapor_mission_request_waits (
    origin TEXT PRIMARY KEY REFERENCES mission_runs(id),
    key TEXT NOT NULL UNIQUE,
    host TEXT NOT NULL, mission TEXT NOT NULL, generation INTEGER NOT NULL,
    notification TEXT NOT NULL UNIQUE, seen INTEGER NOT NULL
) WITHOUT ROWID;
CREATE VIEW _vapor_mission_mailboxes AS
    SELECT b.*, n.state, json_extract(n.resolution,'$.reason') AS reason
    FROM _vapor_mission_request_waits b JOIN notifications n ON n.id=b.notification
    WHERE n.session=b.origin AND n.mission=b.mission AND n.updated=b.seen
      AND n.key GLOB 'session/' || b.origin || '/ask/*'
      AND n.origin='declared' AND n.kind='needs_you' AND n.need='question'
      AND json_extract(n.request,'$.answer_path')='mailbox'
      AND (json_extract(n.resolution,'$.action') IS NOT 'reply'
           OR json_type(n.resolution,'$.text')='text');
CREATE TRIGGER vapor_mission_mailbox_changed AFTER UPDATE OF state,updated,resolution ON notifications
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
