// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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

/// Upper bound on rows returned by a single query.
pub const MAX_QUOTA_MARKS_PER_QUERY: usize = 50_000;

const COLUMNS: &str = "account_id, provider, kind, quota_window, quota_group, observed_at_secs, \
     previous_observed_at_secs, scheduled_reset_at_secs, used_before_bp, used_after_bp, \
     early_by_secs, cause";

fn parse_provider(raw: &str) -> Option<ProviderKind> {
    match raw {
        "claude" => Some(ProviderKind::Claude),
        "codex" => Some(ProviderKind::Codex),
        "antigravity" => Some(ProviderKind::Antigravity),
        _ => None,
    }
}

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
        provider: parse_provider(&row.get_string(1))?,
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
    /// `prune_now_secs`. A row already recorded for the same harness, kind, window,
    /// group, and time is left as it is, so a retried write adds nothing. Returns how
    /// many rows were new.
    pub fn record_quota_marks_at(
        &self,
        marks: &[HarnessQuotaMark],
        prune_now_secs: u64,
    ) -> Result<usize, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut added = 0;
        for mark in marks {
            added += guard.conn.execute(
                "INSERT OR IGNORE INTO harness_quota_history (account_id, provider, kind,
                    quota_window, quota_group, observed_at_secs, previous_observed_at_secs,
                    scheduled_reset_at_secs, used_before_bp, used_after_bp, early_by_secs, cause)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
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
                ],
            )?;
        }
        let prune_before = prune_now_secs.saturating_sub(QUOTA_HISTORY_RETENTION_SECS);
        if prune_before > 0 {
            let _ = guard.conn.execute(
                "DELETE FROM harness_quota_history WHERE observed_at_secs < ?1",
                &[SqlVal::from(prune_before)],
            );
        }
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
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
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
        )?;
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
        assert_eq!(store.record_quota_marks_at(&marks, NOW).unwrap(), 3);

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
        assert_eq!(store.record_quota_marks_at(&marks, NOW).unwrap(), 2);
        assert_eq!(store.record_quota_marks_at(&marks, NOW).unwrap(), 0);
        assert_eq!(store.load_quota_marks(None, 0).unwrap().len(), 2);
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
