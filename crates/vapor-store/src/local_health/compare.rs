// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Compare the same mix of harnesses, models, and client builds. The two
//! windows retain every observation. Only the comparison is balanced.

use super::{
    AccountOutcome, DispatchOutcome, RecoveryKind, ReviewMode, Sample, Scope, SwitchOutcome,
};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    SwitchLatency,
    SwitchFailure,
    LimitCheckProblem,
    ResumeProblem,
    RecapProblem,
    TransientProblem,
    FollowupProblem,
    RecapReviewProblem,
    AccountLatency,
    AccountFailure,
    DispatchAdmission,
    DispatchWrapper,
    DispatchFailure,
    AutoReviewFailure,
    AutoReviewLatency,
    AutoReviewIntervention,
    AutoReviewWithdrawal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    TooFew,
    Overlap,
    Review,
    Improved,
}

#[derive(Debug, Serialize)]
pub struct Comparison {
    pub metric: Metric,
    /// Each side contributes this many observations.
    pub per_build: usize,
    pub groups: usize,
    pub previous: f64,
    pub current: f64,
    pub unit: Unit,
    pub signal: Signal,
}

#[derive(Debug, Clone, Copy, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    FailurePercent,
    InterventionPercent,
    WithdrawalPercent,
    MedianMs,
}

// Columns are already keyed by this installation. No group key is serialized.
type Group = [Vec<u8>; 3];

#[derive(Default)]
pub(super) struct Comparisons(BTreeMap<Metric, BTreeMap<Group, [Vec<u64>; 2]>>);

impl Comparisons {
    // Reads arrive newest first on each side.
    pub(super) fn observe(&mut self, current: bool, group: Group, sample: Sample) {
        use Metric::*;
        let mut add = |metric, value| {
            // Failed launches can end before we learn any of these keys.
            // Matching on them would remove failures from the denominator.
            let key = if metric == DispatchFailure {
                Group::default()
            } else {
                group.clone()
            };
            self.0.entry(metric).or_default().entry(key).or_default()[usize::from(current)]
                .push(value);
        };
        match sample {
            Sample::AccountChange {
                outcome,
                elapsed_ms,
                ..
            } => match outcome {
                AccountOutcome::Verified => {
                    add(AccountFailure, 0);
                    add(AccountLatency, elapsed_ms);
                }
                AccountOutcome::WrongAccount | AccountOutcome::Failed => add(AccountFailure, 1),
                AccountOutcome::Refused | AccountOutcome::Unconfirmed => {}
            },
            Sample::Switch {
                outcome,
                elapsed_ms,
                ..
            } => match outcome {
                SwitchOutcome::Continued => {
                    add(SwitchFailure, 0);
                    add(SwitchLatency, elapsed_ms);
                }
                SwitchOutcome::Failed => add(SwitchFailure, 1),
                _ => {}
            },
            Sample::Recovery(row) => {
                if let Some(problem) = row.outcome.problem() {
                    let metric = match row.kind {
                        RecoveryKind::LimitCheck => LimitCheckProblem,
                        RecoveryKind::Resume => ResumeProblem,
                        RecoveryKind::Recap => RecapProblem,
                        RecoveryKind::Transient => TransientProblem,
                        RecoveryKind::Followup => FollowupProblem,
                        RecoveryKind::RecapReview => RecapReviewProblem,
                        RecoveryKind::Question => return,
                    };
                    add(metric, u64::from(problem));
                }
            }
            Sample::Dispatch {
                outcome,
                admission_ms,
                wrapper_ms,
                ..
            } => match outcome {
                DispatchOutcome::Attached | DispatchOutcome::Output => {
                    add(DispatchFailure, 0);
                    if let Some(value) = admission_ms {
                        add(DispatchAdmission, value);
                    }
                    if let Some(value) = wrapper_ms {
                        add(DispatchWrapper, value);
                    }
                }
                DispatchOutcome::Failed => add(DispatchFailure, 1),
                _ => {}
            },
            Sample::Approval {
                mode: ReviewMode::Auto,
                outcome,
                cause,
                reached_person,
                review_ms,
                ..
            } => {
                // spec[impl health.development.revisions]
                if let Some(withdrawn) = outcome.withdrawal() {
                    add(AutoReviewWithdrawal, u64::from(withdrawn));
                }
                if let Some(interrupted) = outcome.intervention(reached_person) {
                    add(AutoReviewIntervention, u64::from(interrupted));
                    if !interrupted && let Some(elapsed) = review_ms {
                        add(AutoReviewLatency, elapsed);
                    }
                }
                if let Some(failed) = outcome.technical_failure(ReviewMode::Auto, cause) {
                    add(AutoReviewFailure, u64::from(failed));
                }
            }
            _ => {}
        }
    }

    pub(super) fn finish(self, scope: Scope<'_>) -> Vec<Comparison> {
        let mut result = Vec::new();
        for (metric, buckets) in self.0 {
            if metric == Metric::DispatchFailure && !scope.covers_dispatch_failures() {
                continue;
            }
            let (mut previous, mut current) = (Vec::new(), Vec::new());
            let mut groups = 0;
            for [before, after] in buckets.into_values() {
                let n = before.len().min(after.len());
                if n == 0 {
                    continue;
                }
                groups += 1;
                previous.extend_from_slice(&before[..n]);
                current.extend_from_slice(&after[..n]);
            }
            let per_build = current.len();
            if per_build == 0 {
                continue;
            }
            let unit = match metric {
                Metric::SwitchFailure
                | Metric::LimitCheckProblem
                | Metric::ResumeProblem
                | Metric::RecapProblem
                | Metric::TransientProblem
                | Metric::FollowupProblem
                | Metric::RecapReviewProblem
                | Metric::AccountFailure
                | Metric::DispatchFailure
                | Metric::AutoReviewFailure => Unit::FailurePercent,
                Metric::AutoReviewIntervention => Unit::InterventionPercent,
                Metric::AutoReviewWithdrawal => Unit::WithdrawalPercent,
                _ => Unit::MedianMs,
            };
            let (before, lo, hi) = unit.interval(previous);
            let (after, next_lo, next_hi) = unit.interval(current);
            let signal = if per_build < 20 {
                Signal::TooFew
            } else if next_lo > hi {
                Signal::Review
            } else if next_hi < lo {
                Signal::Improved
            } else {
                Signal::Overlap
            };
            result.push(Comparison {
                metric,
                per_build,
                groups,
                previous: before,
                current: after,
                unit,
                signal,
            });
        }
        result
    }
}

impl Unit {
    // Approximate 95% intervals are a screen for investigation. Measurements
    // from one machine can be correlated. They never authorize a rollback.
    fn interval(self, mut values: Vec<u64>) -> (f64, f64, f64) {
        let count = values.len();
        let n = count as f64;
        let z = 1.96;
        match self {
            Self::FailurePercent | Self::InterventionPercent | Self::WithdrawalPercent => {
                // Wilson score interval stays useful at zero observed failures.
                let p = values.iter().sum::<u64>() as f64 / n;
                let divisor = 1.0 + z * z / n;
                let center = (p + z * z / (2.0 * n)) / divisor;
                let margin = z * (p * (1.0 - p) / n + z * z / (4.0 * n * n)).sqrt() / divisor;
                (
                    100.0 * p,
                    100.0 * (center - margin).max(0.0),
                    100.0 * (center + margin).min(1.0),
                )
            }
            Self::MedianMs => {
                // Symmetric binomial ranks, rounded outward.
                values.sort_unstable();
                let lower = ((n - z * n.sqrt()) / 2.0).floor().max(1.0) as usize;
                (
                    values[(count - 1) / 2] as f64,
                    values[lower - 1] as f64,
                    values[count - lower] as f64,
                )
            }
        }
    }
}
