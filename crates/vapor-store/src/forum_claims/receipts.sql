-- Each approved change has one host-local committed result. Replicas receive
-- only the ordinary Forum task projection through its existing outbox.
CREATE TABLE IF NOT EXISTS _vapor_forum_claim_receipts (
    actor TEXT NOT NULL, request_id TEXT NOT NULL, request_hash TEXT NOT NULL,
    task TEXT NOT NULL, fence INTEGER NOT NULL,
    receipt TEXT NOT NULL,
    PRIMARY KEY(actor,request_id), UNIQUE(task,fence)
) WITHOUT ROWID;

-- An older replica kept the sender's status. Only the originating store
-- committed a receipt at that fence. Resolve it on read so reopening from
-- a helper process or replaying the same change never writes to the outbox.
CREATE VIEW IF NOT EXISTS _vapor_forum_tasks AS
SELECT t.id, t.project, t.title,
       CASE WHEN json_extract(t.envelope_json,'$.claim_protocol')='host-v1'
                 AND NOT EXISTS (
                   SELECT 1 FROM _vapor_forum_claim_receipts r
                   WHERE r.task=t.id AND r.fence=t.fence
                 )
            THEN 'unconfirmed' ELSE t.status END AS status,
       t.assignee, t.fence, t.advisory_paths_json, t.hlc, t.envelope_json, t.updated_at_secs
FROM plugin_forum__tasks t;
