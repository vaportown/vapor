-- Each approved change has one host-local committed result. Replicas receive
-- only the ordinary Forum task projection through its existing outbox.
CREATE TABLE IF NOT EXISTS _vapor_forum_claim_receipts (
    actor TEXT NOT NULL, request_id TEXT NOT NULL, request_hash TEXT NOT NULL,
    task TEXT NOT NULL, fence INTEGER NOT NULL,
    receipt TEXT NOT NULL,
    PRIMARY KEY(actor,request_id), UNIQUE(task,fence)
) WITHOUT ROWID;
