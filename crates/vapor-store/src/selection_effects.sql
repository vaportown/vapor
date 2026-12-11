-- The person authorizes one disclosure to an existing local wrapper. Nothing in this journal
-- is replicated, and neither its source address nor its receipt contains the selected text.
CREATE TABLE IF NOT EXISTS _vapor_selection_effects(
    host TEXT NOT NULL, request TEXT NOT NULL, args TEXT NOT NULL,
    project TEXT NOT NULL, quote TEXT NOT NULL, revision TEXT NOT NULL, task TEXT NOT NULL,
    incarnation TEXT NOT NULL, generation TEXT NOT NULL, wrapper TEXT NOT NULL, pid INTEGER NOT NULL,
    destination TEXT NOT NULL, receipt TEXT NOT NULL,
    phase TEXT NOT NULL CHECK(phase IN ('prepared','queued','outcome_unknown','delivered','refused')),
    expires INTEGER NOT NULL, listed_at INTEGER, started INTEGER, settled INTEGER,
    PRIMARY KEY(host,request)
) WITHOUT ROWID;
-- Optional references for financial selections. Existing Forum receipts keep their
-- exact original schema. Older readers look up an empty quote and fail closed.
CREATE TABLE IF NOT EXISTS _vapor_selection_marks(
    host TEXT NOT NULL, request TEXT NOT NULL, fuel_grant TEXT NOT NULL, mark TEXT NOT NULL,
    PRIMARY KEY(host,request)
) WITHOUT ROWID;
