// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use vapor_proto::{BasisPoints, ProviderKind, QuotaWindow, UsageSnapshot};

pub(crate) const MAX_READING_AGE_SECS: u64 = 30;
pub const KEEP_RESET_REASON: &str = "Keep the reset until a usage window it covers is exhausted.";

/// Only a fresh native reading can authorize spending a reset. Each deadline
/// is capped at the natural refresh and at the age limit of the observation.
#[derive(Debug, Clone, Copy, Default)]
pub struct ResetEligibility {
    observed_at: u64,
    five_hour: u64,
    weekly: u64,
}

impl ResetEligibility {
    pub fn from_native(usage: &UsageSnapshot, now: u64) -> Self {
        let observed = usage.observed_at_secs;
        if observed == 0 || observed > now || now - observed >= MAX_READING_AGE_SECS {
            return Self::default();
        }
        let valid_until = |window: Option<&QuotaWindow>| {
            window
                .filter(|window| window.used >= BasisPoints::FULL)
                .and_then(|window| window.resets_at_secs)
                .filter(|reset| *reset > now)
                .map_or(0, |reset| {
                    reset.min(observed.saturating_add(MAX_READING_AGE_SECS))
                })
        };
        Self {
            observed_at: observed,
            five_hour: valid_until(usage.five_hour.as_ref()),
            weekly: valid_until(usage.weekly.as_ref()),
        }
    }

    pub fn observed_at(self) -> u64 {
        self.observed_at
    }

    pub fn included_until(self) -> u64 {
        self.weekly.max(self.five_hour)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MeterChange {
    Reset,
    SmallDrop,
    NoDrop,
}

/// Claude can keep the same end after a reset. An idle meter that stays idle
/// proves nothing, even when its end changes with every reading.
pub fn meter_change(before: &QuotaWindow, after: &QuotaWindow) -> MeterChange {
    if after.used >= before.used {
        MeterChange::NoDrop
    } else if after.used == BasisPoints::ZERO
        || before.used.0 - after.used.0 >= vapor_core::quota_history::RESET_DROP
    {
        MeterChange::Reset
    } else {
        MeterChange::SmallDrop
    }
}

/// What Vapor knows about the reset before comparing the readings.
#[derive(Clone, Copy)]
pub enum ResetScope {
    /// Vapor pressed “Weekly reset”.
    Weekly,
    /// Claude answered “Limits reset”. Either meter can show the change.
    Both,
    /// A session stopped and the person may have claimed a reset elsewhere.
    Unknown,
}

pub fn reset_evidence(
    before: &UsageSnapshot,
    after: &UsageSnapshot,
    now: u64,
    scope: ResetScope,
) -> Option<MeterChange> {
    // A meter that rolled over on its own cannot prove a claim.
    let active = |w: &&QuotaWindow| w.resets_at_secs.is_none_or(|at| at > now);
    let week = before.weekly.as_ref().filter(active);
    let five = before.five_hour.as_ref().filter(active);
    let compare = |old: Option<&QuotaWindow>, new: Option<&QuotaWindow>| {
        let (old, new) = (old?, new.filter(active)?);
        if old.used == BasisPoints::ZERO || old.window_secs != new.window_secs {
            return None;
        }
        Some(meter_change(old, new))
    };
    let weekly = || compare(week, after.weekly.as_ref());
    let five_hour = || compare(five, after.five_hour.as_ref());
    match scope {
        ResetScope::Both if five_hour() == Some(MeterChange::Reset) => Some(MeterChange::Reset),
        // Pick the higher meter before reading the new values. A missing
        // reading cannot be replaced by a fall in the other meter.
        ResetScope::Unknown if five.map(|w| w.used) > week.map(|w| w.used) => five_hour(),
        ResetScope::Weekly | ResetScope::Both | ResetScope::Unknown => weekly(),
    }
}

/// After a refusal, a newer reading for the same login can show a reset
/// even if the service keeps the old end or omits it on an idle meter.
/// The caller checks the reading time against the refusal.
///
/// The meter of one model closes a login only for that model, so it can neither
/// keep the login shut nor open it.
pub fn session_renewed(
    provider: ProviderKind,
    previous: &UsageSnapshot,
    fresh: &UsageSnapshot,
    now_secs: u64,
) -> bool {
    let room = if provider == ProviderKind::Claude && !fresh.groups.is_empty() {
        // With every model's week full, the shared room is of no use.
        crate::claude_usage::has_model_room(fresh, now_secs)
    } else {
        let mut shared = fresh.five_hour.iter().chain(&fresh.weekly);
        shared
            .all(|w| w.used < BasisPoints::FULL && w.resets_at_secs.is_none_or(|at| at > now_secs))
    };
    if !room {
        return false;
    }
    let shared = [
        (&previous.five_hour, &fresh.five_hour),
        (&previous.weekly, &fresh.weekly),
    ];
    let ended = |old: &QuotaWindow| old.resets_at_secs.is_some_and(|at| at <= now_secs);
    let fell = |old: &QuotaWindow, new: &Option<QuotaWindow>| {
        new.as_ref().is_some_and(|new| {
            new.window_secs == old.window_secs && meter_change(old, new) == MeterChange::Reset
        })
    };
    // The reading at a refusal lags, so it can show no full limit. Once one window ended on
    // its own, the login is open if the other one can't have been full either.
    let below = BasisPoints::FULL.0 - vapor_core::quota_history::RESET_DROP;
    let mut changed = reset_evidence(previous, fresh, now_secs, ResetScope::Unknown)
        == Some(MeterChange::Reset)
        || shared
            .iter()
            .any(|(old, new)| old.as_ref().is_some_and(|old| ended(old) && fell(old, new)))
            && shared
                .iter()
                .all(|(_, new)| new.as_ref().is_none_or(|new| new.used.0 <= below));
    for (old, new) in shared {
        let Some(old) = old else { continue };
        if old.used < BasisPoints::FULL || ended(old) {
            continue;
        }
        if !fell(old, new) {
            return false;
        }
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    // [limit.wait] A session comes back to a login that it left shortly before the end of the
    // five hours. Vapor's reading showed room then, and nobody looked in between.
    #[test]
    fn a_window_that_ended_opens_a_login_whose_other_limit_has_room() {
        let now = 1_800_000_000;
        let (past, next) = (now - 120, now + 17_880);
        let read = |(five_hours, end): (u16, u64), week| {
            let window = |used, end, window_secs| {
                Some(QuotaWindow {
                    used: BasisPoints(used),
                    resets_at_secs: Some(end),
                    window_secs,
                })
            };
            UsageSnapshot {
                five_hour: window(five_hours, end, 18_000),
                weekly: window(week, now + 300_000, 604_800),
                ..UsageSnapshot::default()
            }
        };
        for (before, after, week, open) in [
            ((9_300, past), (0, next), 9_500, true),
            ((9_300, past), (400, next), 9_500, true),
            // The week can have been the full one.
            ((9_300, past), (0, next), 9_501, false),
            // Nothing ended, and the reading can lag behind the client a while longer.
            ((9_300, next), (9_300, next), 9_500, false),
        ] {
            for provider in [
                ProviderKind::Claude,
                ProviderKind::Codex,
                ProviderKind::Antigravity,
            ] {
                let renewed =
                    session_renewed(provider, &read(before, 9_400), &read(after, week), now);
                assert_eq!(renewed, open, "{provider:?}: {before:?}, {after:?}, {week}");
            }
        }
    }

    #[test]
    fn only_exhausted_covered_windows_supply_a_deadline() {
        let window = |used, resets_at_secs| {
            Some(QuotaWindow {
                used: BasisPoints(used),
                resets_at_secs,
                window_secs: 18_000,
            })
        };
        let mut usage = UsageSnapshot {
            observed_at_secs: 100,
            five_hour: window(10_000, Some(106)),
            weekly: window(9_999, Some(200)),
            earned_reset_available: true,
            ..UsageSnapshot::default()
        };
        let proof = |usage: &UsageSnapshot, now| ResetEligibility::from_native(usage, now);
        assert_eq!(proof(&usage, 100).included_until(), 106);
        assert_eq!(proof(&usage, 106).included_until(), 0);
        assert_eq!(proof(&usage, 99).included_until(), 0);
        usage.weekly = window(10_000, Some(200));
        assert_eq!(proof(&usage, 100).included_until(), 130);
        assert_eq!(proof(&usage, 130).included_until(), 0);
        usage.weekly = window(10_000, None);
        assert_eq!(proof(&usage, 106).included_until(), 0);
    }
}
