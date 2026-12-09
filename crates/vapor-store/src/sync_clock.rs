//! Receive-time holding and bounded adoption of remote stamps.
//!
//! Both act only when the relay's hello announces [`CLOCK_BOUND_FEATURE`]. The relay turns
//! that on for an account only after its dry run shows no stamp or clock ahead and no released
//! client left, so in every other account a new build must merge and adopt stamps exactly as a
//! released build does: holding there would stop sync from released devices, and bounded
//! adoption would make every new edit lose to values already stamped in the future.
//!
//! With the feature:
//! - a change stamped more than [`SKEW_BOUND_MS`] past the time the relay received it is held
//!   in `_vapor_sync_held` instead of applied (the relay's receive time, never this device's
//!   own clock, which may itself be wrong), and the sync position still moves past it;
//! - the local clock never adopts a remote stamp beyond this device's `now` plus the bound, so
//!   a stamp at the packed maximum is never adopted;
//! - a held change is applied once a later page shows the relay's clock within the bound of
//!   it, or as soon as a hello arrives without the feature.
//!
//! No relay sends the feature or a receive time yet, so this code is dormant in every account.
use std::collections::BTreeSet;

use vapor_proto::SyncChange;

use crate::{ApplySyncReport, SqlVal, SqliteConn, VaporStore, apply_change, reserve_stamp};

/// The relay hello feature that turns holding and bounded adoption on.
pub const CLOCK_BOUND_FEATURE: &str = "clock_bound";
/// How far past the relay's receive time a stamp may be before it is held: five minutes.
pub const SKEW_BOUND_MS: u64 = 5 * 60 * 1000;
const MAX_MS: u64 = 9_999_999_999_999;

/// What the relay's hello announced for this account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelayHello {
    pub features: BTreeSet<String>,
}

impl RelayHello {
    #[must_use]
    pub fn clock_bound(&self) -> bool {
        self.features.contains(CLOCK_BOUND_FEATURE)
    }
}

/// A pulled change with the time the relay received it, when the relay sent one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedChange {
    pub change: SyncChange,
    pub relay_received_ms: Option<u64>,
}

impl From<SyncChange> for ReceivedChange {
    fn from(change: SyncChange) -> Self {
        Self {
            change,
            relay_received_ms: None,
        }
    }
}

/// What one receive did: the usual apply report, the changes it held, and the held changes
/// it applied.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceiveReport {
    pub applied: ApplySyncReport,
    pub held: usize,
    pub released: usize,
}

const HELD_SQL: &str = "CREATE TABLE IF NOT EXISTS _vapor_sync_held (
    server_seq INTEGER PRIMARY KEY,
    relay_received_ms INTEGER NOT NULL,
    change_json TEXT NOT NULL
)";

fn stamp_ms(change: &SyncChange) -> Result<u64, String> {
    Ok(change.hlc.parse_parts().ok_or("invalid HLC")?.0)
}

fn packed(change: &SyncChange) -> Result<u64, String> {
    let (ms, counter, _) = change.hlc.parse_parts().ok_or("invalid HLC")?;
    Ok(ms * 10_000 + u64::from(counter))
}

/// The clock floor for receiving `change` at `now_ms`, as a released build computes it.
fn released_floor(change: &SyncChange, now_ms: u64) -> Result<u64, String> {
    Ok(packed(change)?.max(now_ms.min(MAX_MS) * 10_000))
}

/// The same floor with the remote part capped at `now_ms` plus the bound. The cap is a whole
/// millisecond with counter 0, so it stays below the packed maximum.
fn bounded_floor(change: &SyncChange, now_ms: u64) -> Result<u64, String> {
    let cap = now_ms.min(MAX_MS).saturating_add(SKEW_BOUND_MS).min(MAX_MS) * 10_000;
    Ok(packed(change)?.min(cap).max(now_ms.min(MAX_MS) * 10_000))
}

fn held_rows(conn: &SqliteConn) -> Result<Vec<(i64, u64, SyncChange)>, String> {
    let exists = !conn
        .query(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='_vapor_sync_held'",
            &[],
        )?
        .is_empty();
    if !exists {
        return Ok(Vec::new());
    }
    conn.query(
        "SELECT server_seq, relay_received_ms, change_json FROM _vapor_sync_held ORDER BY server_seq",
        &[],
    )?
    .into_iter()
    .map(|row| {
        let change = serde_json::from_str(&row.get_string(2)).map_err(|e| e.to_string())?;
        Ok((row.get_i64(0), row.get_u64(1), change))
    })
    .collect()
}

impl VaporStore {
    /// Applies pulled changes under what the relay's hello announced. Without
    /// [`CLOCK_BOUND_FEATURE`] this is [`VaporStore::apply_remote_changes`], after applying
    /// anything an earlier hello with the feature left held.
    pub fn apply_received_changes(
        &self,
        hello: &RelayHello,
        changes: &[ReceivedChange],
        now_ms: u64,
    ) -> Result<ReceiveReport, String> {
        if hello.clock_bound() {
            return self.apply_clock_bound(changes, now_ms);
        }
        let released = self.release_held(now_ms)?;
        let plain: Vec<SyncChange> = changes.iter().map(|c| c.change.clone()).collect();
        Ok(ReceiveReport {
            applied: self.apply_remote_changes(&plain, now_ms)?,
            held: 0,
            released,
        })
    }

    /// Applies every held change as a released build would have, and forgets it.
    fn release_held(&self, now_ms: u64) -> Result<usize, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let held = held_rows(&guard.conn)?;
        if held.is_empty() {
            return Ok(0);
        }
        for (_, _, change) in &held {
            reserve_stamp(
                &guard.conn,
                guard.clock.device_hex16(),
                released_floor(change, now_ms)?,
            )?;
        }
        let fts5_enabled = guard.fts5_enabled;
        guard.conn.with_tx(|conn| {
            apply_suppressed(conn, |conn| {
                let mut report = ApplySyncReport::default();
                for (seq, _, change) in &held {
                    apply_change(conn, fts5_enabled, change, &mut report)?;
                    conn.execute(
                        "DELETE FROM _vapor_sync_held WHERE server_seq=?1",
                        &[SqlVal::from(*seq)],
                    )?;
                }
                Ok(())
            })
        })?;
        Ok(held.len())
    }

    fn apply_clock_bound(
        &self,
        changes: &[ReceivedChange],
        now_ms: u64,
    ) -> Result<ReceiveReport, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.exec_batch(HELD_SQL)?;
        let relay_now = changes.iter().filter_map(|c| c.relay_received_ms).max();
        let ahead =
            |stamp_ms: u64, received: u64| stamp_ms > received.saturating_add(SKEW_BOUND_MS);
        let mut releasable = Vec::new();
        if let Some(relay_now) = relay_now {
            for (seq, _, change) in held_rows(&guard.conn)? {
                if !ahead(stamp_ms(&change)?, relay_now) {
                    releasable.push((seq, change));
                }
            }
        }
        let mut hold = Vec::with_capacity(changes.len());
        for received in changes {
            let held = match received.relay_received_ms {
                Some(at) => ahead(stamp_ms(&received.change)?, at),
                None => false,
            };
            if !held {
                reserve_stamp(
                    &guard.conn,
                    guard.clock.device_hex16(),
                    bounded_floor(&received.change, now_ms)?,
                )?;
            }
            hold.push(held);
        }
        for (_, change) in &releasable {
            reserve_stamp(
                &guard.conn,
                guard.clock.device_hex16(),
                bounded_floor(change, now_ms)?,
            )?;
        }

        let fts5_enabled = guard.fts5_enabled;
        let mut report = ReceiveReport::default();
        guard.conn.with_tx(|conn| {
            apply_suppressed(conn, |conn| {
                for (seq, change) in &releasable {
                    apply_change(conn, fts5_enabled, change, &mut report.applied)?;
                    conn.execute(
                        "DELETE FROM _vapor_sync_held WHERE server_seq=?1",
                        &[SqlVal::from(*seq)],
                    )?;
                    report.released += 1;
                }
                report.applied.head_watermark_seq = conn
                    .query(
                        "SELECT value FROM _vapor_meta WHERE key='sync_watermark_seq'",
                        &[],
                    )?
                    .first()
                    .and_then(|r| r.get_string(0).parse().ok())
                    .unwrap_or(0);
                for (received, held) in changes.iter().zip(&hold) {
                    let change = &received.change;
                    if change.server_seq <= report.applied.head_watermark_seq {
                        continue;
                    }
                    report.applied.head_watermark_seq = change.server_seq;
                    if *held {
                        conn.execute(
                            "INSERT OR IGNORE INTO _vapor_sync_held(server_seq, relay_received_ms, change_json)
                             VALUES(?1, ?2, ?3)",
                            &[
                                SqlVal::from(change.server_seq),
                                SqlVal::from(received.relay_received_ms.unwrap_or(0)),
                                SqlVal::from(
                                    serde_json::to_string(change).map_err(|e| e.to_string())?,
                                ),
                            ],
                        )?;
                        report.held += 1;
                    } else {
                        apply_change(conn, fts5_enabled, change, &mut report.applied)?;
                    }
                }
                conn.execute(
                    "INSERT OR REPLACE INTO _vapor_meta (key, value) VALUES ('sync_watermark_seq', ?1)",
                    &[SqlVal::from(report.applied.head_watermark_seq.to_string())],
                )?;
                Ok(())
            })
        })?;
        Ok(report)
    }
}

/// Runs `apply` with the outbox triggers off, as every remote apply does.
fn apply_suppressed(
    conn: &SqliteConn,
    apply: impl FnOnce(&SqliteConn) -> Result<(), String>,
) -> Result<(), String> {
    conn.execute(
        "UPDATE _vapor_sync_suppress SET suppress = 1 WHERE id = 1",
        &[],
    )?;
    let result = apply(conn);
    let _ = conn.execute(
        "UPDATE _vapor_sync_suppress SET suppress = 0 WHERE id = 1",
        &[],
    );
    result
}

#[cfg(test)]
pub(crate) mod replay;
#[cfg(test)]
mod tests;
