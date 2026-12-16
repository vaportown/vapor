-- One journal per bound replica. No plaintext or plaintext digests are stored.
CREATE TABLE IF NOT EXISTS _vapor_sealed_head (
    id INTEGER PRIMARY KEY CHECK (id=1),
    binding TEXT NOT NULL,
    group_id TEXT NOT NULL,
    head TEXT NOT NULL,
    cursor INTEGER NOT NULL DEFAULT 0,
    clock INTEGER NOT NULL DEFAULT -1
);

-- Retain the public head hash separately. Replaying a database backup
-- alone cannot undo a removal that this replica already accepted.
CREATE TABLE IF NOT EXISTS view_witness.sealed_head_v1 (
    id INTEGER PRIMARY KEY CHECK (id=1),
    head TEXT NOT NULL
);

-- Keep every candidate. A removal can change the winner of an older field.
-- A missing server_seq means a local item whose receipt has not arrived.
CREATE TABLE IF NOT EXISTS _vapor_sealed_item (
    author TEXT NOT NULL,
    ictr INTEGER NOT NULL CHECK (ictr BETWEEN 1 AND 9007199254740991),
    digest TEXT NOT NULL UNIQUE,
    payload TEXT NOT NULL,
    server_seq INTEGER UNIQUE CHECK (server_seq BETWEEN 1 AND 9007199254740991),
    namespace TEXT NOT NULL,
    table_name TEXT NOT NULL,
    pk TEXT NOT NULL,
    col_name TEXT NOT NULL,
    col_hlc TEXT NOT NULL,
    stamp INTEGER NOT NULL,
    held INTEGER NOT NULL CHECK (held IN (0,1)),
    PRIMARY KEY (author, ictr),
    UNIQUE (namespace, table_name, pk, col_name, col_hlc)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_sealed_pending ON _vapor_sealed_item(author, ictr)
    WHERE server_seq IS NULL;
CREATE INDEX IF NOT EXISTS idx_sealed_held ON _vapor_sealed_item(stamp)
    WHERE held=1;
CREATE INDEX IF NOT EXISTS idx_sealed_clock ON _vapor_sealed_item(stamp)
    WHERE held=0;

-- The original stays pending until its own echo. A reviewed copy uses a
-- different author's counter and can never serve as the original's receipt.
CREATE TABLE IF NOT EXISTS _vapor_sealed_reissue (
    original TEXT PRIMARY KEY REFERENCES _vapor_sealed_item(digest),
    replacement TEXT NOT NULL UNIQUE REFERENCES _vapor_sealed_item(digest)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS _vapor_sealed_freeze (
    author TEXT PRIMARY KEY,
    ictr INTEGER NOT NULL,
    digest TEXT NOT NULL
) WITHOUT ROWID;

-- The signed terminal hash authenticates the entire predecessor chain. A
-- missing or different terminal hides that writer, including former winners.
CREATE VIEW IF NOT EXISTS _vapor_sealed_valid AS
SELECT i.* FROM _vapor_sealed_item AS i
LEFT JOIN _vapor_sealed_freeze AS f ON i.author=f.author
LEFT JOIN _vapor_sealed_item AS t ON t.author=f.author AND t.ictr=f.ictr
WHERE i.held=0 AND (f.author IS NULL OR (i.ictr<=f.ictr AND t.digest=f.digest));
