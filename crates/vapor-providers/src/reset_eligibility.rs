// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use vapor_proto::{BasisPoints, ProviderKind, QuotaWindow, UsageSnapshot};

const MAX_READING_AGE_SECS: u64 = 30;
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

fn all_usage_windows(usage: &UsageSnapshot) -> impl Iterator<Item = &QuotaWindow> {
    usage.five_hour.iter().chain(&usage.weekly).chain(
        usage
            .groups
            .iter()
            .flat_map(|group| group.five_hour.iter().chain(&group.weekly)),
    )
}

/// After a refusal, a newer reading for the same login can show a reset
/// even if the service keeps the old end or omits it on an idle meter.
/// The caller checks the reading time against the refusal.
pub fn session_renewed(
    provider: ProviderKind,
    previous: &UsageSnapshot,
    fresh: &UsageSnapshot,
    now_secs: u64,
) -> bool {
    // Reopening the shared five-hour allowance doesn't reopen a full Fable week.
    let claude = provider == ProviderKind::Claude;
    let room = if claude && !fresh.groups.is_empty() {
        crate::claude_usage::has_model_room(fresh, now_secs)
    } else {
        all_usage_windows(fresh)
            .all(|w| w.used < BasisPoints::FULL && w.resets_at_secs.is_none_or(|at| at > now_secs))
    };
    if !room {
        return false;
    }
    let mut changed =
        reset_evidence(previous, fresh, now_secs, ResetScope::Unknown) == Some(MeterChange::Reset);
    let shared = [
        (previous.five_hour.as_ref(), fresh.five_hour.as_ref()),
        (previous.weekly.as_ref(), fresh.weekly.as_ref()),
    ];
    // Only a reading for the same model can replace its full window.
    let models = previous.groups.iter().filter(|_| !claude).flat_map(|old| {
        let new = fresh.groups.iter().find(|g| g.name == old.name);
        [
            (
                old.five_hour.as_ref(),
                new.and_then(|g| g.five_hour.as_ref()),
            ),
            (old.weekly.as_ref(), new.and_then(|g| g.weekly.as_ref())),
        ]
    });
    for (old, new) in shared.into_iter().chain(models) {
        let Some(old) = old else { continue };
        if old.used < BasisPoints::FULL || old.resets_at_secs.is_some_and(|at| at <= now_secs) {
            continue;
        }
        if !new.is_some_and(|new| {
            new.window_secs == old.window_secs && meter_change(old, new) == MeterChange::Reset
        }) {
            return false;
        }
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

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
