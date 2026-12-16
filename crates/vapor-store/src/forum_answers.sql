-- One immutable record per authored answer. A selection carries the revision
-- ids the person compared. An unseen revision reopens the question for review.
CREATE TABLE IF NOT EXISTS plugin_forum__answer_revisions (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    question_id TEXT NOT NULL,
    answer_hlc TEXT NOT NULL,
    envelope_json TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_forum_answer_history
    ON plugin_forum__answer_revisions(project,question_id,answer_hlc DESC,id DESC);
CREATE INDEX IF NOT EXISTS idx_legacy_answer_revisions_seq
    ON _vapor_sync_envelopes(server_seq)
    WHERE namespace='plugin:forum' AND table_name='answer_revisions';

-- The answer register the relay last reported, before any local merge.
-- Store only its identity. The version a person sees can be an unsent edit.
CREATE TABLE IF NOT EXISTS _vapor_forum_answer_base (
    question_id TEXT PRIMARY KEY,
    server_seq INTEGER NOT NULL,
    stamp TEXT NOT NULL,
    revision TEXT
) WITHOUT ROWID;

-- Hide a broken pre-upgrade link without rewriting the old question or
-- decision. A matching decision delivered on a subsequent page lights it up.
CREATE VIEW IF NOT EXISTS _vapor_forum_questions AS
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

-- Raw Forum projections remain readable during review. A Mission may consume
-- only a coherent answer with no unseen alternatives.
CREATE VIEW IF NOT EXISTS _vapor_resolved_answers AS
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

-- spec[impl sync.sealed.companion-cutover]
-- Both a new selection and a waiting Mission need the same answer. A deferred
-- choice can reach the relay on retry. A choice for another account, or one
-- made local by a signed cutover, cannot.
CREATE VIEW IF NOT EXISTS _vapor_pending_questions AS
SELECT o.pk, coalesce(json_extract(o.envelope_json,'$._col_hlcs.answer'),o.hlc) AS stamp,
       NOT EXISTS (SELECT 1 FROM _vapor_upload_grant)
       OR (o.local_seq IN (SELECT local_seq FROM _vapor_upload_ready)
           AND a.value=(SELECT binding FROM _vapor_upload_grant)) AS ready
FROM _vapor_outbox o JOIN _vapor_meta a ON a.key='sync_account'
WHERE o.namespace='plugin:forum' AND o.table_name='questions'
  AND NOT EXISTS (SELECT 1 FROM _vapor_meta WHERE key='sync_legacy_off');

-- A user choosing between known alternatives on two devices can race a second
-- choice of the same revision. Wait for the relay's conditional write before a
-- bound host uses the local selection. Local-only stores need no receipt.
-- A reviewed store whose Forum uploads wait for a choice sends nothing, so a
-- held question counts as local until the person approves it. An approved
-- choice waits for the relay, also while its retry is deferred. Only an edit
-- in the ready index can be sent, and that lookup keeps this view small.
CREATE VIEW IF NOT EXISTS _vapor_mission_answers AS
SELECT a.id,a.project,a.answer FROM _vapor_resolved_answers a
JOIN plugin_forum__questions q ON q.id=a.id
WHERE json_extract(q.envelope_json,'$.answer_selection') IS NULL
   OR NOT EXISTS (SELECT 1 FROM _vapor_meta WHERE key='sync_account')
   OR NOT EXISTS (SELECT 1 FROM _vapor_pending_questions WHERE pk=q.id AND ready);
