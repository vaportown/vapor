// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use vapor_proto::{BasisPoints, UsageSnapshot};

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
        let valid_until = |window: Option<&vapor_proto::QuotaWindow>| {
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

    pub fn weekly_until(self) -> u64 {
        self.weekly
    }

    pub fn included_until(self) -> u64 {
        self.weekly.max(self.five_hour)
    }

    /// A legacy hook declares no coverage. Both base windows must be exhausted.
    pub fn both_base_windows_until(self) -> u64 {
        self.weekly.min(self.five_hour)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::QuotaWindow;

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
        assert_eq!(proof(&usage, 100).weekly_until(), 0);
        assert_eq!(proof(&usage, 100).both_base_windows_until(), 0);
        assert_eq!(proof(&usage, 106).included_until(), 0);
        assert_eq!(proof(&usage, 99).included_until(), 0);
        usage.weekly = window(10_000, Some(200));
        assert_eq!(proof(&usage, 100).weekly_until(), 130);
        assert_eq!(proof(&usage, 100).both_base_windows_until(), 106);
        assert_eq!(proof(&usage, 130).included_until(), 0);
        usage.weekly = window(10_000, None);
        assert_eq!(proof(&usage, 106).included_until(), 0);
    }
}
