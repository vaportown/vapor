// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Cloud sync is gone, so no other device's edit is left to merge.
use super::SqliteConn;
use vapor_proto::SyncChange;

pub(super) fn canonical_claim(_conn: &SqliteConn, _ch: &SyncChange) -> Result<bool, String> {
    Ok(false)
}

pub(super) fn merge(
    _conn: &SqliteConn,
    ch: &SyncChange,
    _canonical_claim: bool,
) -> Result<SyncChange, String> {
    Ok(ch.clone())
}

pub(super) fn rebase_title(_conn: &SqliteConn, _id: &str, _server_seq: i64) -> Result<(), String> {
    Ok(())
}
