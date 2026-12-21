// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Usage resets and limits as a harness's quota history: which change between two
//! usage readings counts as a window starting over, and the totals the history adds
//! up to.
//!
//! A reading names each window's use and the time the provider says it resets. A
//! window counts as reset when its use falls by at least [`RESET_DROP`], or when its
//! scheduled reset time has passed and the next reading shows a later window with
//! less use. Two cases look like resets and are not:
//!
//! - An unused window. Some providers move an unused window's reset time forward on
//!   every reading until the first request, so the time keeps sliding while use stays
//!   at zero. Use that never falls is never a reset.
//! - Jitter. Use can move down by a fraction of a point between readings of the same
//!   window. A fall under [`RESET_DROP`] before the scheduled time is not a reset.

use std::collections::BTreeMap;

use vapor_proto::{
    AccountId, BasisPoints, HarnessQuotaMark, HarnessQuotaSummary, ProviderKind, QuotaMarkKind,
    QuotaResetCause, QuotaWindow, QuotaWindowName, UsageSnapshot,
};

/// The smallest fall in use, five percentage points, that counts as a reset before
/// the window's scheduled reset time. Larger than rounding jitter between readings,
/// and smaller than any reset worth recording.
pub const RESET_DROP: u16 = 500;

/// A reset seen less than this long before its scheduled time (15 minutes) is a
/// normal rollover, not an early one: providers round reset times, and readings
/// come about a minute apart.
pub const EARLY_GRACE_SECS: u64 = 15 * 60;

/// The resets between two readings of one harness, one per window that started
/// over, seen at `at_secs`. `before` is the reading the daemon held before `after`.
/// With none (a new harness, or a reading the daemon cleared), there is nothing to
/// compare and no reset, and none when `before`'s reading is later than `at_secs`.
/// Pass only a reading taken at `at_secs`: an older cached reading can show less use
/// without any reset.
///
/// The reset is timed by `at_secs`, not by `after`, whose clock a provider can carry
/// forward from an older reading. A claimed reset also counts a full window that
/// fell at all, since the provider confirmed it.
#[must_use]
pub fn detect_resets(
    account_id: &AccountId,
    provider: ProviderKind,
    before: Option<&UsageSnapshot>,
    after: &UsageSnapshot,
    at_secs: u64,
    cause: QuotaResetCause,
) -> Vec<HarnessQuotaMark> {
    let Some(before) = before.filter(|before| at_secs >= before.observed_at_secs) else {
        return Vec::new();
    };
    let mut marks = Vec::new();
    let mut compare = |group: Option<&str>,
                       name: QuotaWindowName,
                       old: Option<&QuotaWindow>,
                       new: Option<&QuotaWindow>| {
        let (Some(old), Some(new)) = (old, new) else {
            return;
        };
        if let Some(mut mark) = window_reset(old, new, before, at_secs, cause) {
            mark.account_id.clone_from(account_id);
            mark.provider = provider;
            mark.window = Some(name);
            mark.group = group.map(str::to_owned);
            marks.push(mark);
        }
    };
    compare(
        None,
        QuotaWindowName::FiveHour,
        before.five_hour.as_ref(),
        after.five_hour.as_ref(),
    );
    compare(
        None,
        QuotaWindowName::Weekly,
        before.weekly.as_ref(),
        after.weekly.as_ref(),
    );
    for new in &after.groups {
        let Some(old) = before.groups.iter().find(|g| g.name == new.name) else {
            continue;
        };
        compare(
            Some(&new.name),
            QuotaWindowName::FiveHour,
            old.five_hour.as_ref(),
            new.five_hour.as_ref(),
        );
        compare(
            Some(&new.name),
            QuotaWindowName::Weekly,
            old.weekly.as_ref(),
            new.weekly.as_ref(),
        );
    }
    marks
}

/// The reset of one window between two readings. The caller fills in the harness,
/// provider, window, and group.
fn window_reset(
    old: &QuotaWindow,
    new: &QuotaWindow,
    before: &UsageSnapshot,
    observed: u64,
    cause: QuotaResetCause,
) -> Option<HarnessQuotaMark> {
    if new.used >= old.used {
        return None;
    }
    let fell = old.used.0 - new.used.0;
    let rolled_over = old
        .resets_at_secs
        .is_some_and(|due| due <= observed && new.resets_at_secs.is_none_or(|next| next > due));
    let counts = match cause {
        QuotaResetCause::Claimed => {
            fell >= RESET_DROP || rolled_over || old.used >= BasisPoints::FULL
        }
        QuotaResetCause::Observed => fell >= RESET_DROP || rolled_over,
    };
    if !counts {
        return None;
    }
    let early_by_secs = old
        .resets_at_secs
        .filter(|due| *due > observed.saturating_add(EARLY_GRACE_SECS))
        .map(|due| due - observed);
    Some(HarnessQuotaMark {
        account_id: AccountId(String::new()),
        provider: ProviderKind::Codex,
        kind: QuotaMarkKind::Reset,
        window: None,
        group: None,
        observed_at_secs: observed,
        previous_observed_at_secs: Some(before.observed_at_secs),
        scheduled_reset_at_secs: old.resets_at_secs,
        used_before: Some(old.used),
        used_after: Some(new.used),
        early_by_secs,
        cause: Some(cause),
    })
}

/// The quota history row for a usage limit a session reached, with the window that
/// was full in the harness's last reading: the weekly window when both are.
#[must_use]
pub fn limit_reached(
    account_id: &AccountId,
    provider: ProviderKind,
    usage: Option<&UsageSnapshot>,
    at_secs: u64,
) -> HarnessQuotaMark {
    let full = |w: Option<&QuotaWindow>| w.filter(|w| w.used >= BasisPoints::FULL).cloned();
    let (window, full) = match usage {
        Some(u) => full(u.weekly.as_ref())
            .map(|w| (Some(QuotaWindowName::Weekly), Some(w)))
            .or_else(|| {
                full(u.five_hour.as_ref()).map(|w| (Some(QuotaWindowName::FiveHour), Some(w)))
            })
            .unwrap_or((None, None)),
        None => (None, None),
    };
    HarnessQuotaMark {
        account_id: account_id.clone(),
        provider,
        kind: QuotaMarkKind::LimitReached,
        window,
        group: None,
        observed_at_secs: at_secs,
        previous_observed_at_secs: None,
        scheduled_reset_at_secs: full.as_ref().and_then(|w| w.resets_at_secs),
        used_before: full.map(|w| w.used),
        used_after: None,
        early_by_secs: None,
        cause: None,
    }
}

/// Totals for each harness window in `marks`, ordered by harness, window, and group.
#[must_use]
pub fn summarize(marks: &[HarnessQuotaMark]) -> Vec<HarnessQuotaSummary> {
    type Key<'a> = (&'a str, Option<QuotaWindowName>, Option<&'a str>);
    let mut rows: BTreeMap<Key<'_>, (HarnessQuotaSummary, u64, u32)> = BTreeMap::new();
    for mark in marks {
        let key = (
            mark.account_id.0.as_str(),
            mark.window,
            mark.group.as_deref(),
        );
        let (row, used_total, used_count) = rows.entry(key).or_insert_with(|| {
            (
                HarnessQuotaSummary {
                    account_id: mark.account_id.clone(),
                    provider: mark.provider,
                    window: mark.window,
                    group: mark.group.clone(),
                    resets: 0,
                    early_resets: 0,
                    claimed_resets: 0,
                    limits_reached: 0,
                    average_used_before: None,
                    last_reset_at_secs: None,
                    last_limit_at_secs: None,
                },
                0,
                0,
            )
        });
        let at = Some(mark.observed_at_secs);
        match mark.kind {
            QuotaMarkKind::Reset => {
                row.resets += 1;
                row.early_resets += u32::from(mark.early_by_secs.is_some());
                row.claimed_resets += u32::from(mark.cause == Some(QuotaResetCause::Claimed));
                row.last_reset_at_secs = row.last_reset_at_secs.max(at);
                if let Some(used) = mark.used_before {
                    *used_total += u64::from(used.0);
                    *used_count += 1;
                }
            }
            QuotaMarkKind::LimitReached => {
                row.limits_reached += 1;
                row.last_limit_at_secs = row.last_limit_at_secs.max(at);
            }
        }
    }
    rows.into_values()
        .map(|(mut row, total, count)| {
            row.average_used_before = (count > 0).then(|| {
                let mean = (total + u64::from(count) / 2) / u64::from(count);
                BasisPoints(u16::try_from(mean).unwrap_or(u16::MAX))
            });
            row
        })
        .collect()
}

#[cfg(test)]
#[path = "quota_history_tests.rs"]
mod tests;
