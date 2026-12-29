// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What each login's limits read over time. The daemon reads them every three minutes and
//! they rarely change, so a row covers a whole run of equal readings. Ten busy logins fill
//! about 140 rows a day.

use crate::VaporStore;
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};
use std::collections::BTreeMap;
use vapor_proto::{AccountId, BasisPoints, QuotaWindow, UsageReading, UsageSnapshot};

/// Long enough to compare forecasts with what happened over two months.
const KEEP_SECS: u64 = 90 * 24 * 3_600;
/// Providers name a reset to the minute or the hour, and not always the same one.
const SAME_RESET_SECS: u64 = 10 * 60;
const FIVE_HOURS: u64 = 5 * 3_600;

/// Suffix key for Antigravity's third-party (`3p`) quota group readings.
pub const THIRD_PARTY_GROUP: &str = "3p";

/// Composite key used in `usage_readings` for a login's independent quota group.
pub fn group_reading_key(id: &AccountId, group: &str) -> AccountId {
    AccountId(format!("{}::{group}", id.0))
}

fn is_third_party_group_name(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "3p" | "claude and gpt models"
    )
}

fn keep_window_reading(
    conn: &SqliteConn,
    key: &str,
    at: u64,
    weekly: &QuotaWindow,
    five_hour: Option<&QuotaWindow>,
    latest: u64,
) -> Result<(), String> {
    let newest = || {
        conn.query(
            &format!(
                "SELECT {COLUMNS} FROM usage_readings WHERE account_id = ?1
                 ORDER BY from_secs DESC LIMIT 1"
            ),
            &[SqlVal::from(key)],
        )
        .map(|rows| rows.first().and_then(reading))
    };
    let mut last = newest()?;
    if last.as_ref().is_some_and(|r| r.to_secs > latest) {
        discard_future(conn, latest)?;
        last = newest()?;
    }
    let optional = |value: Option<u64>| value.map_or(SqlVal::Null, SqlVal::from);
    let five_used = optional(five_hour.map(|w| u64::from(w.used.0)));
    let five_resets = optional(five_hour.and_then(|w| w.resets_at_secs));
    if let Some(last) = last {
        if at <= last.to_secs {
            return Ok(());
        }
        let same_five = match (&last.five_hour, five_hour) {
            (Some(old), Some(new)) => same(old, new),
            (old, new) => old.is_none() && new.is_none(),
        };
        if same(&last.weekly, weekly) && same_five {
            conn.execute(
                "UPDATE usage_readings
                 SET to_secs = ?3, week_resets_secs = ?4, five_resets_secs = ?5
                 WHERE account_id = ?1 AND from_secs = ?2",
                &[
                    SqlVal::from(key),
                    SqlVal::from(last.from_secs),
                    SqlVal::from(at),
                    optional(weekly.resets_at_secs),
                    five_resets,
                ],
            )?;
            return Ok(());
        }
    }
    conn.execute(
        &format!("INSERT INTO usage_readings ({COLUMNS}) VALUES (?1, ?2, ?2, ?3, ?4, ?5, ?6, ?7)"),
        &[
            SqlVal::from(key),
            SqlVal::from(at),
            SqlVal::from(u64::from(weekly.used.0)),
            optional(weekly.resets_at_secs),
            SqlVal::from(weekly.window_secs),
            five_used,
            five_resets,
        ],
    )?;
    conn.execute(
        "DELETE FROM usage_readings WHERE to_secs < ?1",
        &[SqlVal::from(at.saturating_sub(KEEP_SECS))],
    )?;
    Ok(())
}

const COLUMNS: &str = "account_id, from_secs, to_secs, week_used_bp, week_resets_secs, \
     week_secs, five_used_bp, five_resets_secs";

fn number(row: &SqlRow, column: usize) -> Option<u64> {
    let value = row.0.get(column).and_then(SqlVal::as_i64)?;
    u64::try_from(value).ok()
}

fn window(row: &SqlRow, column: usize, secs: u64) -> Option<QuotaWindow> {
    Some(QuotaWindow {
        used: BasisPoints(u16::try_from(number(row, column)?).ok()?),
        resets_at_secs: number(row, column + 1),
        window_secs: secs,
    })
}

fn reading(row: &SqlRow) -> Option<UsageReading> {
    Some(UsageReading {
        from_secs: number(row, 1)?,
        to_secs: number(row, 2)?,
        weekly: window(row, 3, number(row, 5)?)?,
        five_hour: window(row, 6, FIVE_HOURS),
    })
}

/// The reset of an unused limit may move with every reading, which changes nothing.
fn same(old: &QuotaWindow, new: &QuotaWindow) -> bool {
    let resets = match (old.resets_at_secs, new.resets_at_secs) {
        (Some(a), Some(b)) => a.abs_diff(b) <= SAME_RESET_SECS,
        (a, b) => a == b,
    };
    old.window_secs == new.window_secs
        && old.used == new.used
        && (resets || new.used == BasisPoints::ZERO)
}

/// Allow a small difference between the provider's clock and ours.
pub fn latest_reading_time(now: u64) -> u64 {
    now.saturating_add(120)
}

/// If a run straddles the clock correction, only its first observation is certain.
fn discard_future(conn: &SqliteConn, latest: u64) -> Result<(), String> {
    conn.execute(
        "DELETE FROM usage_readings WHERE from_secs > ?1",
        &[latest.into()],
    )?;
    conn.execute(
        "UPDATE usage_readings SET to_secs = from_secs WHERE to_secs > ?1",
        &[latest.into()],
    )?;
    Ok(())
}

impl VaporStore {
    /// Compare against the clock separately from the observation. A late reply must
    /// never erase a newer reading.
    pub fn keep_usage_reading(
        &self,
        id: &AccountId,
        usage: &UsageSnapshot,
        now: u64,
    ) -> Result<(), String> {
        let third_party = usage
            .groups
            .iter()
            .find(|g| is_third_party_group_name(&g.name))
            .and_then(|g| g.weekly.as_ref().map(|w| (w, g.five_hour.as_ref())));
        let (long, five_hour) = usage.shared_limits();
        if long.is_none() && third_party.is_none() {
            return Ok(());
        }
        let latest = latest_reading_time(now);
        let at = usage.observed_at_secs;
        if at > latest {
            return Ok(());
        }
        self.write_tx(|conn| {
            if let Some(weekly) = long {
                keep_window_reading(conn, id.0.as_str(), at, weekly, five_hour, latest)?;
            }
            if let Some((tp_weekly, tp_five)) = third_party {
                let tp_key = group_reading_key(id, THIRD_PARTY_GROUP);
                keep_window_reading(conn, tp_key.0.as_str(), at, tp_weekly, tp_five, latest)?;
            }
            Ok(())
        })
    }

    /// Each login's readings since `since_secs`, oldest first, and always its newest one.
    pub fn usage_readings(
        &self,
        since_secs: u64,
        now: u64,
    ) -> Result<BTreeMap<AccountId, Vec<UsageReading>>, String> {
        let load = |conn: &SqliteConn| {
            conn.query(
                &format!(
                    "SELECT {COLUMNS} FROM usage_readings AS r
                 WHERE to_secs >= ?1 OR from_secs = (
                     SELECT MAX(from_secs) FROM usage_readings WHERE account_id = r.account_id)
                 ORDER BY account_id, from_secs"
                ),
                &[SqlVal::from(since_secs)],
            )
        };
        let mut rows = self.read(load)?;
        let latest = latest_reading_time(now);
        if rows.iter().any(|row| row.get_u64(2) > latest) {
            rows = self.write_tx(|conn| {
                discard_future(conn, latest)?;
                load(conn)
            })?;
        }
        let mut readings = BTreeMap::<_, Vec<_>>::new();
        for row in &rows {
            if let Some(reading) = reading(row) {
                let id = AccountId(row.get_string(0));
                readings.entry(id).or_default().push(reading);
            }
        }
        Ok(readings)
    }

    /// The last reading at or before `at_secs`, then any changes through `until_secs`.
    pub fn usage_readings_from(
        &self,
        id: &AccountId,
        at_secs: u64,
        until_secs: u64,
    ) -> Result<Vec<UsageReading>, String> {
        let rows = self.read(|conn| {
            conn.query(
                &format!(
                    "SELECT {COLUMNS} FROM usage_readings WHERE account_id = ?1
                     AND from_secs BETWEEN COALESCE((
                         SELECT MAX(from_secs) FROM usage_readings
                         WHERE account_id = ?1 AND from_secs <= ?2
                     ), ?2) AND ?3
                     ORDER BY from_secs"
                ),
                &[id.0.as_str().into(), at_secs.into(), until_secs.into()],
            )
        })?;
        Ok(rows.iter().filter_map(reading).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;
    const RESET: u64 = NOW + 86_400;

    fn percent(used: u8, resets: u64, secs: u64) -> Option<QuotaWindow> {
        Some(QuotaWindow {
            used: BasisPoints::from_percent(used),
            resets_at_secs: Some(resets),
            window_secs: secs,
        })
    }

    struct Kept(VaporStore, AccountId);

    impl Kept {
        fn new() -> Self {
            let store = VaporStore::open_in_memory("test-host").expect("open store");
            Self(store, AccountId("claude:work".into()))
        }

        fn read(&self, at: u64, weekly: Option<QuotaWindow>, five_hour: Option<QuotaWindow>) {
            let usage = UsageSnapshot {
                observed_at_secs: at,
                weekly,
                five_hour,
                ..Default::default()
            };
            self.0.keep_usage_reading(&self.1, &usage, at).unwrap();
        }

        /// When each run began and ended, and the percent used.
        fn runs(&self, since: u64) -> Vec<(u64, u64, u16)> {
            let all = self
                .0
                .usage_readings(since, NOW + KEEP_SECS + 3_600)
                .unwrap();
            all.get(&self.1).map_or(Vec::new(), |rows| {
                rows.iter()
                    .map(|r| (r.from_secs - NOW, r.to_secs - NOW, r.weekly.used.0 / 100))
                    .collect()
            })
        }
    }

    #[test]
    fn a_monthly_limit_has_its_own_history_even_at_the_same_percentage() {
        let kept = Kept::new();
        let month = |n| percent(n, RESET, 30 * 86_400);
        kept.read(NOW, percent(10, RESET, 604_800), None);
        kept.read(NOW + 180, None, month(10));
        kept.read(NOW + 360, None, month(20));
        assert_eq!(kept.runs(0), [(0, 0, 10), (180, 180, 10), (360, 360, 20)]);
        let all = kept.0.usage_readings(0, NOW + 360).unwrap();
        assert_eq!(all[&kept.1][1].weekly, month(10).unwrap());
        assert!(all[&kept.1][1].five_hour.is_none());
    }

    #[test]
    fn equal_readings_share_a_row_and_a_change_starts_one() {
        let kept = Kept::new();
        let five = |used| percent(used, NOW + 3_600, FIVE_HOURS);
        for (at, week, hours) in [(0, 10, 5), (180, 10, 5), (360, 11, 5), (540, 11, 6)] {
            kept.read(NOW + at, percent(week, RESET, 604_800), five(hours));
        }
        assert_eq!(kept.runs(0), [(0, 180, 10), (360, 360, 11), (540, 540, 11)]);
        let rows = kept.0.usage_readings(0, NOW + 3_600).unwrap();
        let last = rows[&kept.1].last().unwrap();
        assert_eq!(last.weekly, percent(11, RESET, 604_800).unwrap());
        assert_eq!(last.five_hour, five(6));
    }

    #[test]
    fn a_reset_that_moves_a_little_or_while_unused_is_not_a_change() {
        let kept = Kept::new();
        let week = |used, resets| percent(used, resets, 604_800);
        kept.read(NOW, week(10, RESET), None);
        kept.read(NOW + 180, week(10, RESET + 60), None);
        kept.read(NOW + 360, week(10, RESET + 86_400), None);
        assert_eq!(kept.runs(0), [(0, 180, 10), (360, 360, 10)]);
        let kept = Kept::new();
        kept.read(NOW, week(0, RESET), None);
        kept.read(NOW + 3_600, week(0, RESET + 3_600), None);
        assert_eq!(kept.runs(0), [(0, 3_600, 0)]);
        let rows = kept.0.usage_readings(0, NOW + 3_600).unwrap();
        assert_eq!(
            rows[&kept.1][0].weekly.resets_at_secs,
            Some(RESET + 3_600),
            "the newest reset counts"
        );
    }

    #[test]
    fn a_reading_that_is_old_or_has_no_week_changes_nothing() {
        let kept = Kept::new();
        let week = |used| percent(used, RESET, 604_800);
        kept.read(NOW + 180, week(10), None);
        kept.read(NOW + 180, week(12), None);
        // The observation arrived late. The clock itself hasn't moved backwards.
        let old = UsageSnapshot {
            observed_at_secs: NOW,
            weekly: week(9),
            ..Default::default()
        };
        kept.0.keep_usage_reading(&kept.1, &old, NOW + 180).unwrap();
        kept.read(NOW + 360, None, week(50));
        assert_eq!(kept.runs(0), [(180, 180, 10)]);
    }

    // Finding 3. [usage.forecast]
    #[test]
    fn the_first_corrected_reading_replaces_future_history_even_inside_a_run() {
        let kept = Kept::new();
        let week = |used| percent(used, RESET, 604_800);
        let noon = NOW + 3 * 3_600;
        kept.read(NOW, week(98), None);
        kept.read(noon + 600, week(98), None);
        kept.read(noon + 3_600, week(99), None);
        kept.read(noon + 3_900, week(100), None);
        kept.read(noon, week(100), None);
        assert_eq!(kept.runs(0), [(0, 0, 98), (10_800, 10_800, 100)]);
        kept.read(noon + 180, week(100), None);
        assert_eq!(kept.runs(0), [(0, 0, 98), (10_800, 10_980, 100)]);
    }

    #[test]
    fn reading_history_after_a_clock_change_keeps_exactly_two_minutes_of_slack() {
        let kept = Kept::new();
        for (at, used) in [(0, 98), (120, 99), (121, 100)] {
            kept.read(NOW + at, percent(used, RESET, 604_800), None);
        }
        let history = kept.0.usage_readings(0, NOW).unwrap();
        assert_eq!(history[&kept.1].len(), 2);
        assert_eq!(kept.runs(0), [(0, 0, 98), (120, 120, 99)]);
    }

    #[test]
    fn third_party_group_readings_are_persisted_independently() {
        use vapor_proto::QuotaGroup;
        let store = VaporStore::open_in_memory("test-host").expect("open store");
        let id = AccountId("antigravity:a".into());
        let tp_id = group_reading_key(&id, THIRD_PARTY_GROUP);
        let snap = |at: u64, gem_used: u8, tp_used: u8| UsageSnapshot {
            observed_at_secs: at,
            weekly: percent(gem_used, RESET, 604_800),
            five_hour: percent(gem_used, NOW + 18_000, 18_000),
            groups: vec![
                QuotaGroup {
                    name: "gemini".into(),
                    models: vec!["Gemini Neon".into()],
                    weekly: percent(gem_used, RESET, 604_800),
                    five_hour: percent(gem_used, NOW + 18_000, 18_000),
                },
                QuotaGroup {
                    name: "3p".into(),
                    models: vec!["Claude Opus 5.5".into()],
                    weekly: percent(tp_used, RESET + 86_400, 604_800),
                    five_hour: percent(tp_used, NOW + 18_000, 18_000),
                },
            ],
            earned_reset_available: false,
        };
        store
            .keep_usage_reading(&id, &snap(NOW, 30, 5), NOW)
            .unwrap();
        store
            .keep_usage_reading(&id, &snap(NOW + 180, 30, 12), NOW + 180)
            .unwrap();
        let history = store.usage_readings(0, NOW + 3_600).unwrap();
        assert_eq!(history[&id].len(), 1);
        assert_eq!(history[&id][0].to_secs, NOW + 180);
        assert_eq!(history[&tp_id].len(), 2);
        assert_eq!(history[&tp_id][0].weekly.used, BasisPoints::from_percent(5));
        assert_eq!(
            history[&tp_id][1].weekly.used,
            BasisPoints::from_percent(12)
        );
    }

    #[test]
    fn an_interrupted_clock_correction_can_be_retried() {
        let kept = Kept::new();
        kept.read(NOW + 3_600, percent(99, RESET, 604_800), None);
        let corrected = UsageSnapshot {
            observed_at_secs: NOW,
            weekly: percent(100, RESET, 604_800),
            ..Default::default()
        };
        let save = || kept.0.keep_usage_reading(&kept.1, &corrected, NOW);
        let sql = |stmt| kept.0.lock().conn.exec_batch(stmt).unwrap();
        sql(
            "CREATE TEMP TRIGGER fail_save BEFORE INSERT ON usage_readings
             BEGIN SELECT RAISE(ABORT, 'interrupted save'); END;",
        );
        assert!(save().is_err());
        assert_eq!(kept.runs(0), [(3_600, 3_600, 99)]);
        sql("DROP TRIGGER fail_save");
        save().unwrap();
        assert_eq!(kept.runs(0), [(0, 0, 100)]);
    }

    #[test]
    fn old_rows_leave_but_the_newest_reading_of_a_login_is_always_there() {
        let kept = Kept::new();
        let week = |used| percent(used, RESET, 604_800);
        kept.read(NOW, week(10), None);
        kept.read(NOW + 3_600, week(11), None);
        assert_eq!(kept.runs(NOW + 3_600), [(3_600, 3_600, 11)]);
        assert_eq!(kept.runs(NOW + 7_200), [(3_600, 3_600, 11)]);
        kept.read(NOW + KEEP_SECS + 3_600, week(12), None);
        let last = KEEP_SECS + 3_600;
        assert_eq!(kept.runs(0), [(3_600, 3_600, 11), (last, last, 12)]);
    }
}
