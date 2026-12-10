-- Definitions: content-addressed documents, the append-only history of each owner's
-- versions, and each owner's newest version. Host-local: nothing here feeds the
-- replication outbox. The columns are the kernel's, so its store adopts these rows.
-- Additive only: an older daemon that opens this file ignores these tables.
CREATE TABLE IF NOT EXISTS definitions (
    -- sha256: and 64 lowercase hex digits over `body`.
    hash TEXT PRIMARY KEY,
    -- definition or program.
    kind TEXT NOT NULL,
    -- The canonical bytes. Never changed once written.
    body BLOB NOT NULL,
    bytes INTEGER NOT NULL,
    created INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS definition_versions (
    -- mission/<id>, or global for this host's global definition.
    owner TEXT NOT NULL,
    revision INTEGER NOT NULL,
    hash TEXT NOT NULL,
    parent_hash TEXT,
    -- A reference to the writer.
    author TEXT NOT NULL,
    author_session TEXT,
    -- person, self, revert, default, convert, proposal, or engine_upgrade.
    cause TEXT NOT NULL,
    reason TEXT NOT NULL,
    -- The RFC 6902 patch from the parent, at most 32 KiB.
    diff TEXT,
    -- The Decision that approved the version, if any.
    decision TEXT,
    created INTEGER NOT NULL,
    PRIMARY KEY(owner, revision)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS definition_heads (
    owner TEXT PRIMARY KEY,
    revision INTEGER NOT NULL,
    hash TEXT NOT NULL
) WITHOUT ROWID;
