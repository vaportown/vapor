// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Receive-time holding and bounded adoption of remote stamps.
//!
//! Both act only when the relay's hello announces [`CLOCK_BOUND_FEATURE`]. The relay turns
//! that on for an account only after its dry run shows no stamp or clock ahead and no released
//! client left, so in every other account a new build must merge and adopt stamps exactly as a
//! released build does: holding there would stop sync from released devices, and bounded
//! adoption would make every new edit lose to values already stamped in the future. Without
//! the feature, [`VaporStore::apply_received_changes`] calls the released receive loop,
//! [`VaporStore::apply_remote_changes`], unchanged.
//!
//! Two clocks are kept apart by type: [`RelayTimeMs`], a time the relay reported, and
//! [`DeviceNowMs`], this device's own clock. Neither converts into the other.
//!
//! The feature counts only with a relay time: a hello that lists it without `relay_time` is
//! treated as one that does not list it. The wire design must require the time whenever the
//! feature is sent.
//!
//! With the feature:
//! - A change whose row stamp or any field stamp is more than [`SKEW_BOUND_MS`] past the
//!   latest relay time this receive learned (the hello's, or any change's receive time) is held
//!   whole in `_vapor_sync_held` instead of applied, and the sync position still moves past it.
//!   It is applied whole at release, so the result is what applying it then gives.
//! - The local clock adopts a remote stamp only up to `max(device now, latest relay time)`
//!   plus the bound, never the device clock alone, and a held change is never adopted, so a
//!   stamp at the packed maximum is never adopted.
//! - Held changes are applied once any relay time learned (a hello's counts, so a quiet
//!   account drains) brings them within the bound, or as soon as a hello arrives without the
//!   feature.
//! - Holding stops at [`HoldLimits`]: the receive stops before the change that would pass the
//!   cap, leaves the sync position before it, and reports [`HoldState::Full`]; the caller must
//!   not pull further pages until a later receive releases rows. Nothing is dropped.
//! - A held row that cannot be read back is set aside: kept, marked with the error, reported,
//!   and no longer counted against the hold cap. Set-aside rows have their own cap
//!   ([`HoldLimits::set_aside`]); at it a receive takes no change and reports
//!   [`HoldState::Full`]. Nothing clears them except
//!   [`VaporStore::clear_set_aside_held_changes`], which the owner's repair runs after reading
//!   them.
//!
//! Downgrade: a released build does not know `_vapor_sync_held`. Rows held there stay
//! unapplied while it runs, and because the sync position has moved past them it does not
//! pull them again; they are kept, and the next build with this code applies them on its first
//! receive (with the feature once a relay time brings them within the bound, without it at
//! once).
//!
//! The flagged path has its own loop instead of sharing the released one: holding and the cap
//! stop each need a decision inside the loop, and adding them there would change the released
//! loop's code for every account.
//!
//! No relay sends the feature or a receive time yet, so this code is dormant in every account.
use std::collections::BTreeSet;

use vapor_proto::{HlcStamp, SyncChange};

use crate::{ApplySyncReport, SqlVal, SqliteConn, VaporStore, apply_change, facets, reserve_stamp};

/// The relay hello feature that turns holding and bounded adoption on.
pub const CLOCK_BOUND_FEATURE: &str = "clock_bound";
/// How far past the relay's time a stamp may be before it is held: five minutes.
pub const SKEW_BOUND_MS: u64 = 5 * 60 * 1000;
const MAX_MS: u64 = 9_999_999_999_999;

/// A time the relay reported, in Unix milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RelayTimeMs(u64);

impl RelayTimeMs {
    #[must_use]
    pub const fn from_relay(ms: u64) -> Self {
        Self(ms)
    }
}

/// This device's own clock, in Unix milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DeviceNowMs(u64);

impl DeviceNowMs {
    #[must_use]
    pub const fn from_device(ms: u64) -> Self {
        Self(ms)
    }
}

/// What the relay's hello announced for this account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelayHello {
    pub features: BTreeSet<String>,
    /// The relay's clock when it sent the hello.
    pub relay_time: Option<RelayTimeMs>,
}

impl RelayHello {
    /// The relay time when the hello announces [`CLOCK_BOUND_FEATURE`] with one; `None` when
    /// it does not announce the feature or announces it without a time.
    #[must_use]
    pub fn clock_bound(&self) -> Option<RelayTimeMs> {
        self.relay_time
            .filter(|_| self.features.contains(CLOCK_BOUND_FEATURE))
    }
}

/// A pulled change with the time the relay received it, when the relay sent one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedChange {
    pub change: SyncChange,
    pub relay_received: Option<RelayTimeMs>,
}

impl From<SyncChange> for ReceivedChange {
    fn from(change: SyncChange) -> Self {
        Self {
            change,
            relay_received: None,
        }
    }
}

/// The most `_vapor_sync_held` may keep: held rows and their bytes, and set-aside rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldLimits {
    pub rows: u64,
    pub bytes: u64,
    pub set_aside: u64,
}

impl HoldLimits {
    pub const DEFAULT: Self = Self {
        rows: 10_000,
        bytes: 16 * 1024 * 1024,
        set_aside: 1_000,
    };
}

/// What is held after a receive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HoldState {
    #[default]
    Empty,
    Holding {
        rows: u64,
        bytes: u64,
    },
    /// A cap was reached: the receive stopped before a change it could not hold, or took no
    /// change because the set-aside cap is reached. `rows` and `bytes` count held rows only.
    Full {
        rows: u64,
        bytes: u64,
    },
}

/// What one receive did: the usual apply report, the changes it held, the held changes it
/// applied, the held rows it set aside, how many set-aside rows there are, and what is held.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceiveReport {
    pub applied: ApplySyncReport,
    pub held: usize,
    pub released: usize,
    pub set_aside: usize,
    pub set_aside_total: u64,
    pub state: HoldState,
}

const HELD_SQL: &str = "CREATE TABLE IF NOT EXISTS _vapor_sync_held (
    server_seq INTEGER PRIMARY KEY,
    relay_received_ms INTEGER NOT NULL,
    change_json TEXT NOT NULL,
    set_aside TEXT
)";

fn ms_of(stamp: &HlcStamp) -> Result<u64, String> {
    Ok(stamp.parse_parts().ok_or("invalid HLC")?.0)
}

fn packed(stamp: &HlcStamp) -> Result<u64, String> {
    let (ms, counter, _) = stamp.parse_parts().ok_or("invalid HLC")?;
    Ok(ms * 10_000 + u64::from(counter))
}

/// The latest stamp in a change: its row stamp and every field stamp.
fn latest_ms(change: &SyncChange) -> Result<u64, String> {
    change
        .col_hlcs
        .values()
        .try_fold(ms_of(&change.hlc)?, |max, s| Ok(max.max(ms_of(s)?)))
}

fn within(ms: u64, relay: RelayTimeMs) -> bool {
    ms <= relay.0.saturating_add(SKEW_BOUND_MS)
}

/// The clock floor for receiving `change`, as a released build computes it.
fn released_floor(change: &SyncChange, now: DeviceNowMs) -> Result<u64, String> {
    Ok(packed(&change.hlc)?.max(now.0.min(MAX_MS) * 10_000))
}

/// The floor with the remote part capped at `max(now, relay) + bound`, a whole millisecond
/// with counter 0, so it stays below the packed maximum.
fn bounded_floor(change: &SyncChange, now: DeviceNowMs, relay: RelayTimeMs) -> Result<u64, String> {
    let cap = now
        .0
        .max(relay.0)
        .min(MAX_MS)
        .saturating_add(SKEW_BOUND_MS)
        .min(MAX_MS)
        * 10_000;
    Ok(packed(&change.hlc)?
        .min(cap)
        .max(now.0.min(MAX_MS) * 10_000))
}

fn held_exists(conn: &SqliteConn) -> Result<bool, String> {
    Ok(!conn
        .query(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='_vapor_sync_held'",
            &[],
        )?
        .is_empty())
}

/// The held rows that can be read, in order; rows that cannot are set aside and counted.
fn held_rows(conn: &SqliteConn, set_aside: &mut usize) -> Result<Vec<(i64, SyncChange)>, String> {
    if !held_exists(conn)? {
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    for row in conn.query(
        "SELECT server_seq, change_json FROM _vapor_sync_held WHERE set_aside IS NULL ORDER BY server_seq",
        &[],
    )? {
        let seq = row.get_i64(0);
        let read = serde_json::from_str::<SyncChange>(&row.get_string(1))
            .map_err(|e| e.to_string())
            .and_then(|change| latest_ms(&change).map(|_| change));
        match read {
            Ok(change) => rows.push((seq, change)),
            Err(error) => {
                conn.execute(
                    "UPDATE _vapor_sync_held SET set_aside=?2 WHERE server_seq=?1",
                    &[SqlVal::from(seq), SqlVal::from(error)],
                )?;
                *set_aside += 1;
            }
        }
    }
    Ok(rows)
}

fn hold_totals(conn: &SqliteConn) -> Result<(u64, u64), String> {
    if !held_exists(conn)? {
        return Ok((0, 0));
    }
    let rows = conn.query(
        "SELECT COUNT(*), COALESCE(SUM(LENGTH(change_json)), 0) FROM _vapor_sync_held WHERE set_aside IS NULL",
        &[],
    )?;
    let row = rows.first().ok_or("no totals")?;
    Ok((row.get_u64(0), row.get_u64(1)))
}

fn set_aside_total(conn: &SqliteConn) -> Result<u64, String> {
    if !held_exists(conn)? {
        return Ok(0);
    }
    Ok(conn
        .query(
            "SELECT COUNT(*) FROM _vapor_sync_held WHERE set_aside IS NOT NULL",
            &[],
        )?
        .first()
        .map_or(0, |r| r.get_u64(0)))
}

fn forget(conn: &SqliteConn, seq: i64) -> Result<(), String> {
    conn.execute(
        "DELETE FROM _vapor_sync_held WHERE server_seq=?1",
        &[SqlVal::from(seq)],
    )
    .map(|_| ())
}

impl VaporStore {
    /// Applies pulled changes under what the relay's hello announced. Without
    /// [`CLOCK_BOUND_FEATURE`] this is [`VaporStore::apply_remote_changes`], after applying
    /// anything an earlier hello with the feature left held.
    pub fn apply_received_changes(
        &self,
        hello: &RelayHello,
        changes: &[ReceivedChange],
        now: DeviceNowMs,
    ) -> Result<ReceiveReport, String> {
        self.apply_received_with_limits(hello, changes, now, HoldLimits::DEFAULT)
    }

    pub(crate) fn apply_received_with_limits(
        &self,
        hello: &RelayHello,
        changes: &[ReceivedChange],
        now: DeviceNowMs,
        limits: HoldLimits,
    ) -> Result<ReceiveReport, String> {
        if let Some(hello_time) = hello.clock_bound() {
            return self.apply_clock_bound(hello_time, changes, now, limits);
        }
        let mut report = self.release_held(now)?;
        let plain: Vec<SyncChange> = changes.iter().map(|c| c.change.clone()).collect();
        // This also rebuilds what the released held changes queued.
        report.applied = self.apply_remote_changes(&plain, now.0)?;
        Ok(report)
    }

    /// Deletes the held rows that were set aside as unreadable and returns how many. Only the
    /// owner's repair calls this, after reading them; nothing else clears them.
    pub fn clear_set_aside_held_changes(&self) -> Result<usize, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !held_exists(&guard.conn)? {
            return Ok(0);
        }
        guard.conn.execute(
            "DELETE FROM _vapor_sync_held WHERE set_aside IS NOT NULL",
            &[],
        )
    }

    /// Applies every held change as a released build would have, and forgets it.
    fn release_held(&self, now: DeviceNowMs) -> Result<ReceiveReport, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut report = ReceiveReport::default();
        if !held_exists(&guard.conn)? {
            return Ok(report);
        }
        let fts5_enabled = guard.fts5_enabled;
        let device = guard.clock.device_hex16();
        guard.conn.with_tx(|conn| {
            let held = held_rows(conn, &mut report.set_aside)?;
            for (_, change) in &held {
                reserve_stamp(conn, device, released_floor(change, now)?)?;
            }
            apply_suppressed(conn, |conn| {
                let mut applied = ApplySyncReport::default();
                for (seq, change) in &held {
                    apply_change(conn, fts5_enabled, device, change, &mut applied)?;
                    forget(conn, *seq)?;
                }
                Ok(())
            })?;
            report.released = held.len();
            report.set_aside_total = set_aside_total(conn)?;
            Ok(())
        })?;
        Ok(report)
    }

    fn apply_clock_bound(
        &self,
        hello_time: RelayTimeMs,
        changes: &[ReceivedChange],
        now: DeviceNowMs,
        limits: HoldLimits,
    ) -> Result<ReceiveReport, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.exec_batch(HELD_SQL)?;
        // A change without its own receive time is judged by the hello's time.
        let relay = changes
            .iter()
            .filter_map(|c| c.relay_received)
            .fold(hello_time, RelayTimeMs::max);
        let fts5_enabled = guard.fts5_enabled;
        let device = guard.clock.device_hex16();
        let mut report = ReceiveReport::default();
        guard.conn.with_tx(|conn| {
            apply_suppressed(conn, |conn| {
                // Held changes the latest relay time brings within the bound, applied whole.
                for (seq, change) in held_rows(conn, &mut report.set_aside)? {
                    if within(latest_ms(&change)?, relay) {
                        reserve_stamp(conn, device, bounded_floor(&change, now, relay)?)?;
                        apply_change(conn, fts5_enabled, device, &change, &mut report.applied)?;
                        forget(conn, seq)?;
                        report.released += 1;
                    }
                }
                report.set_aside_total = set_aside_total(conn)?;
                let (mut rows, mut bytes) = hold_totals(conn)?;
                let mut full = report.set_aside_total >= limits.set_aside;

                report.applied.head_watermark_seq = conn
                    .query(
                        "SELECT value FROM _vapor_meta WHERE key='sync_watermark_seq'",
                        &[],
                    )?
                    .first()
                    .and_then(|r| r.get_string(0).parse().ok())
                    .unwrap_or(0);
                for received in changes.iter().take_while(|_| !full) {
                    let change = &received.change;
                    if change.server_seq <= report.applied.head_watermark_seq {
                        continue;
                    }
                    if within(latest_ms(change)?, relay) {
                        report.applied.head_watermark_seq = change.server_seq;
                        reserve_stamp(conn, device, bounded_floor(change, now, relay)?)?;
                        apply_change(conn, fts5_enabled, device, change, &mut report.applied)?;
                        continue;
                    }
                    let json = serde_json::to_string(change).map_err(|e| e.to_string())?;
                    if rows + 1 > limits.rows || bytes + json.len() as u64 > limits.bytes {
                        full = true;
                        break;
                    }
                    report.applied.head_watermark_seq = change.server_seq;
                    conn.execute(
                        "INSERT OR IGNORE INTO _vapor_sync_held(server_seq, relay_received_ms, change_json)
                         VALUES(?1, ?2, ?3)",
                        &[
                            SqlVal::from(change.server_seq),
                            SqlVal::from(received.relay_received.unwrap_or(relay).0),
                            SqlVal::from(json.as_str()),
                        ],
                    )?;
                    rows += 1;
                    bytes += json.len() as u64;
                    report.held += 1;
                }
                conn.execute(
                    "INSERT OR REPLACE INTO _vapor_meta (key, value) VALUES ('sync_watermark_seq', ?1)",
                    &[SqlVal::from(report.applied.head_watermark_seq.to_string())],
                )?;
                report.state = match (full, rows) {
                    (true, _) => HoldState::Full { rows, bytes },
                    (false, 0) => HoldState::Empty,
                    (false, _) => HoldState::Holding { rows, bytes },
                };
                Ok(())
            })?;
            let rebuilds = facets::rebuild_queued(conn, fts5_enabled, device, now.0)?;
            report.applied.rebuilt = rebuilds.rebuilt;
            report.applied.rebuild_failed = rebuilds.failed;
            Ok(())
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
