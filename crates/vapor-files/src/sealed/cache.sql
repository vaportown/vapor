-- This local cache contains no plaintext file names, file IDs, or keys.
-- The authenticated companion supplies the root. A cache row grants no access.
-- A transfer's lock protects preparation and recovery. The manifest commit
-- consumes the entire list, so restart cannot discard committed blocks.
CREATE TABLE IF NOT EXISTS sealed_file_staging (
    transfer BLOB NOT NULL CHECK(length(transfer)=32),
    address BLOB NOT NULL CHECK(length(address)=32),
    PRIMARY KEY(transfer,address)
) WITHOUT ROWID;
-- A missing directory or a busy writer must not hide all later transfers.
CREATE TABLE IF NOT EXISTS sealed_file_staging_scan (
    id INTEGER PRIMARY KEY CHECK(id=1),
    after_transfer BLOB NOT NULL CHECK(length(after_transfer)=32)
);
CREATE TABLE IF NOT EXISTS sealed_file_transfer (
    root BLOB PRIMARY KEY CHECK(length(root)=32),
    group_id BLOB NOT NULL CHECK(length(group_id)=32),
    epoch BLOB NOT NULL CHECK(length(epoch)=32),
    transfer BLOB NOT NULL UNIQUE CHECK(length(transfer)=32),
    state TEXT NOT NULL CHECK(state IN ('staged','published','receiving','ready','evicted')),
    pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1))
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sealed_file_manifest (
    root BLOB NOT NULL REFERENCES sealed_file_transfer(root),
    address BLOB NOT NULL CHECK(length(address)=32),
    ciphertext BLOB NOT NULL CHECK(length(ciphertext) BETWEEN 28 AND 8192),
    refs BLOB NOT NULL CHECK(length(refs)<=2048 AND length(refs)%32=0),
    PRIMARY KEY(root,address)
) WITHOUT ROWID;
-- Preserve a damaged local page when replacing it from a verified root.
CREATE TABLE IF NOT EXISTS sealed_file_damaged_manifest (
    root BLOB NOT NULL, address BLOB NOT NULL,
    ciphertext BLOB NOT NULL, refs BLOB NOT NULL
);
-- Retain a sealed field destination until the signed local outbox commits.
CREATE TABLE IF NOT EXISTS sealed_file_target (
    root BLOB PRIMARY KEY REFERENCES sealed_file_transfer(root),
    ciphertext BLOB NOT NULL CHECK(length(ciphertext) BETWEEN 29 AND 2076),
    linked INTEGER NOT NULL DEFAULT 0 CHECK(linked IN (0,1))
) WITHOUT ROWID;
-- Keep a durable receipt for each local rotation. Neither transfer, its
-- encrypted destination, nor the original bytes are deleted on replacement.
CREATE TABLE IF NOT EXISTS sealed_file_restage (
    prior BLOB PRIMARY KEY REFERENCES sealed_file_transfer(root),
    replacement BLOB NOT NULL UNIQUE REFERENCES sealed_file_transfer(root),
    CHECK(prior<>replacement)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sealed_file_pending ON sealed_file_transfer(group_id,root)
    WHERE state IN ('staged','published');
