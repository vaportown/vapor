// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Host-local history of each harness's usage resets and reached limits, so resets
//! can be counted per harness over months. Rows are about 100 bytes and the daemon
//! writes a few a day per harness, so they are kept for
//! [`QUOTA_HISTORY_RETENTION_SECS`] (400 days).

use crate::VaporStore;
use crate::sqlite_ffi::{SqlRow, SqlVal};
use vapor_proto::{
    AccountId, BasisPoints, HarnessQuotaMark, ProviderKind, QUOTA_HISTORY_RETENTION_SECS,
    QuotaMarkKind, QuotaResetCause, QuotaWindowName,
};

/// Limit reports for one harness with no full window known that come within this long
/// (ten minutes) of the last one are the same limit, reported by another session.
pub const LIMIT_REPEAT_SECS: u64 = 10 * 60;

/// Upper bound on rows returned by a single query.
pub const MAX_QUOTA_MARKS_PER_QUERY: usize = 50_000;

const COLUMNS: &str = "account_id, provider, kind, quota_window, quota_group, observed_at_secs, \
     previous_observed_at_secs, scheduled_reset_at_secs, used_before_bp, used_after_bp, \
     early_by_secs, cause";

fn opt_u64(row: &SqlRow, idx: usize) -> Option<u64> {
    row.0
        .get(idx)
        .and_then(SqlVal::as_i64)
        .and_then(|v| u64::try_from(v).ok())
}

fn opt_int(value: Option<u64>) -> SqlVal {
    value.map_or(SqlVal::Null, SqlVal::from)
}

fn row_to_mark(row: &SqlRow) -> Option<HarnessQuotaMark> {
    let bp = |idx| {
        opt_u64(row, idx)
            .and_then(|v| u16::try_from(v).ok())
            .map(BasisPoints)
    };
    let window = row.get_string(3);
    let group = row.get_string(4);
    Some(HarnessQuotaMark {
        account_id: AccountId(row.get_string(0)),
        provider: ProviderKind::parse_str(&row.get_string(1))?,
        kind: QuotaMarkKind::parse_str(&row.get_string(2))?,
        window: if window.is_empty() {
            None
        } else {
            Some(QuotaWindowName::parse_str(&window)?)
        },
        group: (!group.is_empty()).then_some(group),
        observed_at_secs: row.get_u64(5),
        previous_observed_at_secs: opt_u64(row, 6),
        scheduled_reset_at_secs: opt_u64(row, 7),
        used_before: bp(8),
        used_after: bp(9),
        early_by_secs: opt_u64(row, 10),
        cause: row
            .get_opt_string(11)
            .and_then(|c| QuotaResetCause::parse_str(&c)),
    })
}

impl VaporStore {
    /// Records quota history rows and prunes rows older than 400 days before
    /// `prune_now_secs`, and returns the rows that were new. A retried write adds
    /// nothing. Neither does a reset of a window already recorded from the same
    /// earlier reading, which a restart can find again, nor a limit another session
    /// on the harness reported for the same window and reset time with no reset of
    /// the window between (or, with neither known, within [`LIMIT_REPEAT_SECS`]).
    pub fn record_quota_marks_at(
        &self,
        marks: &[HarnessQuotaMark],
        prune_now_secs: u64,
    ) -> Result<Vec<HarnessQuotaMark>, String> {
        let guard = self.lock();
        let mut added = Vec::new();
        for mark in marks {
            // One reset per pair of readings: a restart that finds it again compares
            // the same saved reading. One limit per window and scheduled time until the
            // window resets, or with neither known, per report within
            // LIMIT_REPEAT_SECS of the last.
            let inserted = guard.conn.execute(
                "INSERT OR IGNORE INTO harness_quota_history (account_id, provider, kind,
                    quota_window, quota_group, observed_at_secs, previous_observed_at_secs,
                    scheduled_reset_at_secs, used_before_bp, used_after_bp, early_by_secs, cause)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12
                 WHERE NOT EXISTS (
                    SELECT 1 FROM harness_quota_history AS seen
                    WHERE account_id = ?1 AND kind = ?3 AND quota_window = ?4
                      AND quota_group = ?5
                      AND ((?3 = 'reset' AND ?7 IS NOT NULL
                            AND previous_observed_at_secs = ?7)
                        OR (?3 = 'limit_reached' AND ?8 IS NOT NULL
                            AND scheduled_reset_at_secs = ?8
                            AND NOT EXISTS (
                                SELECT 1 FROM harness_quota_history
                                WHERE account_id = ?1 AND kind = 'reset'
                                  AND quota_window = ?4 AND quota_group = ?5
                                  AND observed_at_secs > seen.observed_at_secs
                                  AND observed_at_secs <= ?6))
                        OR (?3 = 'limit_reached' AND ?8 IS NULL
                            AND scheduled_reset_at_secs IS NULL
                            AND observed_at_secs > ?6 - ?13 AND observed_at_secs <= ?6)))",
                &[
                    SqlVal::from(mark.account_id.0.as_str()),
                    SqlVal::from(mark.provider.as_str()),
                    SqlVal::from(mark.kind.as_str()),
                    SqlVal::from(mark.window.map_or("", QuotaWindowName::as_str)),
                    SqlVal::from(mark.group.as_deref().unwrap_or_default()),
                    SqlVal::from(mark.observed_at_secs),
                    opt_int(mark.previous_observed_at_secs),
                    opt_int(mark.scheduled_reset_at_secs),
                    opt_int(mark.used_before.map(|b| u64::from(b.0))),
                    opt_int(mark.used_after.map(|b| u64::from(b.0))),
                    opt_int(mark.early_by_secs),
                    SqlVal::from(mark.cause.map(|c| c.as_str().to_owned())),
                    SqlVal::from(LIMIT_REPEAT_SECS),
                ],
            )?;
            if inserted > 0 {
                added.push(mark.clone());
            }
        }
        let prune_before = prune_now_secs.saturating_sub(QUOTA_HISTORY_RETENTION_SECS);
        if prune_before > 0 {
            let _ = guard.conn.execute(
                "DELETE FROM harness_quota_history WHERE observed_at_secs < ?1",
                &[SqlVal::from(prune_before)],
            );
        }
        self.record_commit();
        Ok(added)
    }

    /// Loads quota history rows seen at or after `since_secs`, oldest first, for one
    /// harness or, with `None`, for all of them. Past [`MAX_QUOTA_MARKS_PER_QUERY`]
    /// rows, the newest are kept.
    pub fn load_quota_marks(
        &self,
        account_id: Option<&AccountId>,
        since_secs: u64,
    ) -> Result<Vec<HarnessQuotaMark>, String> {
        let rows = self.read(|conn| {
            conn.query(
                &format!(
                    "SELECT {COLUMNS} FROM harness_quota_history
                     WHERE observed_at_secs >= ?1 AND (?2 IS NULL OR account_id = ?2)
                     ORDER BY observed_at_secs DESC, id DESC
                     LIMIT ?3"
                ),
                &[
                    SqlVal::from(since_secs),
                    SqlVal::from(account_id.map(|a| a.0.clone())),
                    SqlVal::from(MAX_QUOTA_MARKS_PER_QUERY as i64),
                ],
            )
        })?;
        let mut marks: Vec<HarnessQuotaMark> = rows.iter().filter_map(row_to_mark).collect();
        marks.reverse();
        Ok(marks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn reset(account: &str, at: u64) -> HarnessQuotaMark {
        HarnessQuotaMark {
            account_id: AccountId(account.into()),
            provider: ProviderKind::Codex,
            kind: QuotaMarkKind::Reset,
            window: Some(QuotaWindowName::Weekly),
            group: None,
            observed_at_secs: at,
            previous_observed_at_secs: Some(at - 60),
            scheduled_reset_at_secs: Some(at + 3_600),
            used_before: Some(BasisPoints::FULL),
            used_after: Some(BasisPoints::ZERO),
            early_by_secs: Some(3_600),
            cause: Some(QuotaResetCause::Observed),
        }
    }

    fn limit(account: &str, at: u64) -> HarnessQuotaMark {
        HarnessQuotaMark {
            account_id: AccountId(account.into()),
            provider: ProviderKind::Claude,
            kind: QuotaMarkKind::LimitReached,
            window: None,
            group: None,
            observed_at_secs: at,
            previous_observed_at_secs: None,
            scheduled_reset_at_secs: None,
            used_before: None,
            used_after: None,
            early_by_secs: None,
            cause: None,
        }
    }

    // [usage.actions]
    #[test]
    fn quota_history_keeps_every_subscription() {
        let store = VaporStore::open_in_memory("test-host").unwrap();
        for provider in ProviderKind::ALL {
            let mark = HarnessQuotaMark {
                provider,
                ..reset(&format!("{}:work", provider.as_str()), NOW)
            };
            store
                .record_quota_marks_at(std::slice::from_ref(&mark), NOW)
                .unwrap();
            assert_eq!(
                store.load_quota_marks(Some(&mark.account_id), 0).unwrap(),
                [mark]
            );
        }
    }

    #[test]
    fn quota_marks_round_trip_by_harness_and_time() {
        let store = VaporStore::open_in_memory("test-host").expect("open store");
        let mut grouped = reset("codex:team", NOW - 100);
        grouped.group = Some("Pro".into());
        grouped.window = Some(QuotaWindowName::FiveHour);
        let marks = [
            reset("codex:team", NOW - 200),
            grouped.clone(),
            limit("claude:work", NOW - 50),
        ];
        assert_eq!(store.record_quota_marks_at(&marks, NOW).unwrap(), marks);

        assert_eq!(store.load_quota_marks(None, 0).unwrap(), marks);
        assert_eq!(
            store
                .load_quota_marks(Some(&AccountId("codex:team".into())), NOW - 150)
                .unwrap(),
            vec![grouped]
        );
        assert!(
            store
                .load_quota_marks(Some(&AccountId("codex:other".into())), 0)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_repeated_write_adds_no_row() {
        let store = VaporStore::open_in_memory("test-host").expect("open store");
        let marks = [reset("codex:team", NOW), limit("codex:team", NOW)];
        assert_eq!(store.record_quota_marks_at(&marks, NOW).unwrap().len(), 2);
        assert!(store.record_quota_marks_at(&marks, NOW).unwrap().is_empty());
        assert_eq!(store.load_quota_marks(None, 0).unwrap().len(), 2);
    }

    #[test]
    fn a_reset_found_again_after_a_restart_adds_no_row() {
        // The snapshot write failed, so the next start compares the same two readings.
        let store = VaporStore::open_in_memory("test-host").expect("open store");
        let first = reset("codex:team", NOW);
        assert_eq!(
            store
                .record_quota_marks_at(std::slice::from_ref(&first), NOW)
                .unwrap(),
            std::slice::from_ref(&first)
        );
        // It compares the same saved reading, found a later second.
        let mut again = reset("codex:team", NOW + 300);
        again.scheduled_reset_at_secs = first.scheduled_reset_at_secs;
        again.previous_observed_at_secs = first.previous_observed_at_secs;
        assert!(
            store
                .record_quota_marks_at(&[again], NOW)
                .unwrap()
                .is_empty()
        );
        // Another window, or the next scheduled reset, is a reset of its own.
        let mut five = reset("codex:team", NOW + 300);
        five.window = Some(QuotaWindowName::FiveHour);
        five.previous_observed_at_secs = first.previous_observed_at_secs;
        let next = reset("codex:team", NOW + 7 * 86_400);
        assert_eq!(
            store
                .record_quota_marks_at(&[five, next], NOW)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn an_early_reset_and_the_rollover_at_the_same_time_are_two_rows() {
        // The provider resets early but keeps the scheduled time; use climbs again and
        // the window rolls over at that time.
        let store = VaporStore::open_in_memory("test-host").expect("open store");
        let due = NOW + 3 * 86_400;
        let mut early = reset("codex:team", NOW);
        early.scheduled_reset_at_secs = Some(due);
        let mut rollover = reset("codex:team", due + 60);
        rollover.scheduled_reset_at_secs = Some(due);
        rollover.early_by_secs = None;
        assert_eq!(
            store
                .record_quota_marks_at(&[early.clone(), rollover.clone()], NOW)
                .unwrap(),
            [early, rollover.clone()]
        );
        // A restart that finds the rollover again compares the same saved reading.
        let mut repeat = rollover.clone();
        repeat.observed_at_secs = due + 400;
        assert!(
            store
                .record_quota_marks_at(&[repeat], NOW)
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.load_quota_marks(None, 0).unwrap().len(), 2);
    }

    #[test]
    fn a_reset_with_no_scheduled_time_found_again_after_a_restart_adds_no_row() {
        let store = VaporStore::open_in_memory("test-host").expect("open store");
        let mut first = reset("codex:team", NOW);
        first.scheduled_reset_at_secs = None;
        first.early_by_secs = None;
        let mut repeat = first.clone();
        repeat.observed_at_secs = NOW + 300;
        assert_eq!(
            store
                .record_quota_marks_at(&[first.clone(), repeat], NOW)
                .unwrap(),
            [first]
        );
    }

    #[test]
    fn a_limit_after_a_reset_with_the_same_time_counts_again() {
        let store = VaporStore::open_in_memory("test-host").expect("open store");
        let due = NOW + 3 * 86_400;
        let mut hit = limit("codex:team", NOW);
        hit.window = Some(QuotaWindowName::Weekly);
        hit.scheduled_reset_at_secs = Some(due);
        let mut early = reset("codex:team", NOW + 100);
        early.scheduled_reset_at_secs = Some(due);
        let mut again = hit.clone();
        again.observed_at_secs = NOW + 86_400;
        let mut repeat = again.clone();
        repeat.observed_at_secs = NOW + 86_405;
        assert_eq!(
            store
                .record_quota_marks_at(&[hit.clone(), early.clone(), again.clone(), repeat], NOW)
                .unwrap(),
            [hit, early, again]
        );
    }

    #[test]
    fn limits_from_several_sessions_on_one_harness_are_one_row() {
        let store = VaporStore::open_in_memory("test-host").expect("open store");
        let mut full = limit("codex:team", NOW);
        full.window = Some(QuotaWindowName::Weekly);
        full.scheduled_reset_at_secs = Some(NOW + 86_400);
        let mut later = full.clone();
        later.observed_at_secs = NOW + 5;
        assert_eq!(
            store
                .record_quota_marks_at(&[full.clone(), later], NOW)
                .unwrap(),
            [full.clone()]
        );
        // With no full window known, reports within ten minutes collapse.
        let bare = limit("codex:team", NOW);
        let soon = limit("codex:team", NOW + LIMIT_REPEAT_SECS - 1);
        let after = limit("codex:team", NOW + LIMIT_REPEAT_SECS);
        assert_eq!(
            store
                .record_quota_marks_at(&[bare.clone(), soon, after.clone()], NOW)
                .unwrap(),
            [bare, after]
        );
        // The next window's limit, and another harness's, count.
        let mut next = full.clone();
        next.scheduled_reset_at_secs = Some(NOW + 8 * 86_400);
        next.observed_at_secs = NOW + 7 * 86_400;
        let other = limit("codex:other", NOW);
        assert_eq!(
            store
                .record_quota_marks_at(&[next, other], NOW)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn quota_marks_last_400_days() {
        let store = VaporStore::open_in_memory("test-host").expect("open store");
        let kept = NOW - QUOTA_HISTORY_RETENTION_SECS;
        let marks = [reset("codex:team", kept - 1), reset("codex:team", kept)];
        store.record_quota_marks_at(&marks, 0).unwrap();
        assert_eq!(store.load_quota_marks(None, 0).unwrap().len(), 2);
        // A write 400 days on keeps the row from exactly 400 days before it.
        store.record_quota_marks_at(&[], NOW).unwrap();
        assert_eq!(
            store.load_quota_marks(None, 0).unwrap(),
            vec![reset("codex:team", kept)]
        );
        const { assert!(QUOTA_HISTORY_RETENTION_SECS >= 400 * 24 * 60 * 60) };
    }
}
