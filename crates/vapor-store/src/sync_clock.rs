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
//! With the feature:
//! - A change stamped more than [`SKEW_BOUND_MS`] past the relay's receive time is held in
//!   `_vapor_sync_held` instead of applied, and the sync position still moves past it. The
//!   reference is the latest relay time this receive learned (the hello's, or any change's
//!   receive time), so a change the relay's clock has since caught up with is not held. When
//!   no relay time is known at all, every change is held: this device's own clock never
//!   decides.
//! - When the row stamp is ahead only because some fields are, a `core_tasks` upsert to a live
//!   row is split: fields whose own stamps are within the bound are applied, and the rest are
//!   held. Forum rows, deletes, new rows, and parked tables are held whole, because their
//!   released apply takes the row stamp for every field.
//! - The local clock adopts a remote stamp only up to `max(device now, latest relay time)`
//!   plus the bound, never the device clock alone, and a held change is never adopted, so a
//!   stamp at the packed maximum is never adopted.
//! - Held changes are applied once any relay time learned (a hello's counts, so a quiet
//!   account drains) brings them within the bound, or as soon as a hello arrives without the
//!   feature.
//! - Holding stops at [`HoldLimits`]: the receive stops before the change that would pass the
//!   cap, leaves the sync position before it, and reports [`HoldState::Full`]; the caller must
//!   not pull further pages until a later receive releases rows. Nothing is dropped.
//! - A held row that cannot be read back is set aside (kept, marked with the error) and
//!   counted in the report; it no longer counts as held for release.
//!
//! Downgrade: a released build does not know `_vapor_sync_held`. Rows held there stay
//! unapplied while it runs, and because the sync position has moved past them it does not
//! pull them again; they are kept, and the next build with this code applies them on its first
//! receive (with the feature once a relay time brings them within the bound, without it at
//! once).
//!
//! The flagged path has its own loop instead of sharing the released one: holding, the cap
//! stop, and the field split each need a decision inside the loop, and adding them there would
//! change the released loop's code for every account.
//!
//! No relay sends the feature or a receive time yet, so this code is dormant in every account.
use std::collections::{BTreeMap, BTreeSet};

use vapor_proto::{HlcStamp, SyncChange};

use crate::{ApplySyncReport, SqlVal, SqliteConn, VaporStore, apply_change, reserve_stamp};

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
    #[must_use]
    pub fn clock_bound(&self) -> bool {
        self.features.contains(CLOCK_BOUND_FEATURE)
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

/// The most `_vapor_sync_held` may keep, counting set-aside rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldLimits {
    pub rows: u64,
    pub bytes: u64,
}

impl HoldLimits {
    pub const DEFAULT: Self = Self {
        rows: 10_000,
        bytes: 16 * 1024 * 1024,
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
    /// The cap was reached: the receive stopped before a change it could not hold.
    Full {
        rows: u64,
        bytes: u64,
    },
}

/// What one receive did: the usual apply report, the changes (or field parts) it held, the
/// held changes it applied, the held rows it set aside, and what is held now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceiveReport {
    pub applied: ApplySyncReport,
    pub held: usize,
    pub released: usize,
    pub set_aside: usize,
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
        "SELECT COUNT(*), COALESCE(SUM(LENGTH(change_json)), 0) FROM _vapor_sync_held",
        &[],
    )?;
    let row = rows.first().ok_or("no totals")?;
    Ok((row.get_u64(0), row.get_u64(1)))
}

fn forget(conn: &SqliteConn, seq: i64) -> Result<(), String> {
    conn.execute(
        "DELETE FROM _vapor_sync_held WHERE server_seq=?1",
        &[SqlVal::from(seq)],
    )
    .map(|_| ())
}

/// Splits a `core_tasks` upsert to a live row into the fields within the bound of `relay` and
/// the rest. `None` when the change must be held whole.
fn split(
    conn: &SqliteConn,
    change: &SyncChange,
    relay: RelayTimeMs,
) -> Result<Option<(SyncChange, SyncChange)>, String> {
    if change.namespace != "core" || change.table != "core_tasks" || change.op != "upsert" {
        return Ok(None);
    }
    let live = conn.query(
        "SELECT 1 FROM core_tasks WHERE id=?1 AND deleted=0",
        &[SqlVal::from(change.pk.as_str())],
    )?;
    if live.is_empty() {
        return Ok(None);
    }
    // The fields the released apply considers, with the stamp it gives each.
    let fields: Vec<String> = if change.changed_cols.is_empty() {
        let mut keys: BTreeSet<String> = change.col_hlcs.keys().cloned().collect();
        if let Some(envelope) = change.envelope.as_object() {
            keys.extend(envelope.keys().cloned());
        }
        keys.into_iter().collect()
    } else {
        change.changed_cols.clone()
    };
    let mut near = Vec::new();
    let mut far = Vec::new();
    for field in fields {
        let stamp = change.col_hlcs.get(&field).unwrap_or(&change.hlc);
        if within(ms_of(stamp)?, relay) {
            near.push(field);
        } else {
            far.push(field);
        }
    }
    if near.is_empty() || far.is_empty() {
        return Ok(None);
    }
    let part = |fields: Vec<String>, hlc: HlcStamp| {
        let mut part = change.clone();
        part.col_hlcs = fields
            .iter()
            .filter_map(|f| change.col_hlcs.get(f).map(|s| (f.clone(), s.clone())))
            .collect::<BTreeMap<_, _>>();
        part.changed_cols = fields;
        part.hlc = hlc;
        part
    };
    let near_hlc = near
        .iter()
        .filter_map(|f| change.col_hlcs.get(f))
        .max()
        .cloned()
        .ok_or("a near field has its own stamp")?;
    Ok(Some((part(near, near_hlc), part(far, change.hlc.clone()))))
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
        if hello.clock_bound() {
            return self.apply_clock_bound(hello, changes, now, limits);
        }
        let mut report = self.release_held(now)?;
        let plain: Vec<SyncChange> = changes.iter().map(|c| c.change.clone()).collect();
        report.applied = self.apply_remote_changes(&plain, now.0)?;
        Ok(report)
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
                    apply_change(conn, fts5_enabled, change, &mut applied)?;
                    forget(conn, *seq)?;
                }
                Ok(())
            })?;
            report.released = held.len();
            let (rows, bytes) = hold_totals(conn)?;
            report.state = if rows == 0 {
                HoldState::Empty
            } else {
                HoldState::Holding { rows, bytes }
            };
            Ok(())
        })?;
        Ok(report)
    }

    fn apply_clock_bound(
        &self,
        hello: &RelayHello,
        changes: &[ReceivedChange],
        now: DeviceNowMs,
        limits: HoldLimits,
    ) -> Result<ReceiveReport, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.exec_batch(HELD_SQL)?;
        let latest_relay = changes
            .iter()
            .filter_map(|c| c.relay_received)
            .chain(hello.relay_time)
            .max();
        let fts5_enabled = guard.fts5_enabled;
        let device = guard.clock.device_hex16();
        let mut report = ReceiveReport::default();
        guard.conn.with_tx(|conn| {
            apply_suppressed(conn, |conn| {
                // Held changes the latest relay time brings within the bound.
                if let Some(relay) = latest_relay {
                    for (seq, change) in held_rows(conn, &mut report.set_aside)? {
                        if within(latest_ms(&change)?, relay) {
                            reserve_stamp(conn, device, bounded_floor(&change, now, relay)?)?;
                            apply_change(conn, fts5_enabled, &change, &mut report.applied)?;
                            forget(conn, seq)?;
                            report.released += 1;
                        }
                    }
                } else {
                    held_rows(conn, &mut report.set_aside)?;
                }
                let (mut rows, mut bytes) = hold_totals(conn)?;
                let mut full = false;

                report.applied.head_watermark_seq = conn
                    .query(
                        "SELECT value FROM _vapor_meta WHERE key='sync_watermark_seq'",
                        &[],
                    )?
                    .first()
                    .and_then(|r| r.get_string(0).parse().ok())
                    .unwrap_or(0);
                for received in changes {
                    let change = &received.change;
                    if change.server_seq <= report.applied.head_watermark_seq {
                        continue;
                    }
                    let reference = latest_relay;
                    let (apply, hold) = match reference {
                        Some(relay) if within(latest_ms(change)?, relay) => {
                            (Some(change.clone()), None)
                        }
                        Some(relay) => match split(conn, change, relay)? {
                            Some((near, far)) => (Some(near), Some(far)),
                            None => (None, Some(change.clone())),
                        },
                        None => (None, Some(change.clone())),
                    };
                    let hold_json = hold
                        .map(|c| serde_json::to_string(&c).map_err(|e| e.to_string()))
                        .transpose()?;
                    if let Some(json) = &hold_json
                        && (rows + 1 > limits.rows || bytes + json.len() as u64 > limits.bytes)
                    {
                        full = true;
                        break;
                    }
                    report.applied.head_watermark_seq = change.server_seq;
                    if let Some(apply) = apply {
                        let relay = reference.ok_or("an applied change has a relay time")?;
                        reserve_stamp(conn, device, bounded_floor(&apply, now, relay)?)?;
                        apply_change(conn, fts5_enabled, &apply, &mut report.applied)?;
                    }
                    if let Some(json) = hold_json {
                        conn.execute(
                            "INSERT OR IGNORE INTO _vapor_sync_held(server_seq, relay_received_ms, change_json)
                             VALUES(?1, ?2, ?3)",
                            &[
                                SqlVal::from(change.server_seq),
                                SqlVal::from(received.relay_received.map_or(0, |r| r.0)),
                                SqlVal::from(json.as_str()),
                            ],
                        )?;
                        rows += 1;
                        bytes += json.len() as u64;
                        report.held += 1;
                    }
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
