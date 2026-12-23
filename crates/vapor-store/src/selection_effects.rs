// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The selection journal. Nothing is disclosed from it any more. The inbox and
//! session input share its transaction and its refusals.
use super::{SqliteConn, VaporStore, normalize_device_hex16, session_views::checked_epoch};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Refusal {
    Unavailable,
    Conflict,
    Storage,
}

impl From<String> for Refusal {
    fn from(_: String) -> Self {
        Self::Storage
    }
}
type Result<T> = std::result::Result<T, Refusal>;

pub(super) fn prune_listings(conn: &SqliteConn, now: u64) -> std::result::Result<(), String> {
    conn.execute_cached(
        "UPDATE _vapor_selection_effects SET listed_at=NULL WHERE listed_at<?1",
        &[now.saturating_sub(super::landings::INBOX_KEEP_SECS).into()],
    )?;
    Ok(())
}

pub(super) fn migrate(conn: &SqliteConn) -> std::result::Result<(), String> {
    // The general inbox always has a readable, possibly empty, journal.
    conn.exec_batch(&crate::schema::shared()?.selections)?;
    guard_filled_journal(conn)
}

/// Installs the journal's guards once it holds a selection, as the first selection's
/// own transaction does.
pub(super) fn guard_filled_journal(conn: &SqliteConn) -> std::result::Result<(), String> {
    if journal_has_rows(conn)? {
        conn.exec_batch(&crate::schema::shared()?.guards)?;
    }
    Ok(())
}

/// Whether the journal holds any selection.
pub(super) fn journal_has_rows(conn: &SqliteConn) -> std::result::Result<bool, String> {
    Ok(!conn
        .query("SELECT 1 FROM _vapor_selection_effects LIMIT 1", &[])?
        .is_empty())
}

impl VaporStore {
    // A refusal may itself write a terminal receipt, so commit successful SQL on a logical
    // refusal. A storage error must roll back partial effects (including the general inbox ref).
    pub(super) fn selection_tx<T>(
        &self,
        host: &str,
        work: impl FnOnce(&SqliteConn, &str) -> Result<T>,
    ) -> Result<T> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let device = db.clock.device_hex16();
        if device != normalize_device_hex16(host) {
            return Err(Refusal::Unavailable);
        }
        db.conn.with_tx(|tx| {
            if !checked_epoch(tx)? {
                return Ok(Err(Refusal::Unavailable));
            }
            match work(tx, device) {
                Err(Refusal::Storage) => Err("selection storage unavailable".to_owned()),
                result => Ok(result),
            }
        })?
    }
}
