// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Decide what to report while input is locked. Only the core can commit the switch.
use super::{Duration, ProviderKind, RotationInput};

#[derive(Clone, Copy)]
pub(super) struct Observation {
    pub switching: bool,
    pub replacement_ready: bool,
    pub replacement_settling: bool,
    pub replacement_current: bool,
    pub original_current: bool,
    pub still_limited: bool,
    pub transcript_advanced: bool,
    pub rewritten: bool,
    pub agy_changed: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Withdrawal {
    Keep,
    Changed,
    RecheckLog,
}

/// Only a report holds the writer through the core step and possible retargeting.
/// Both other outcomes release it before the caller can wait or pump output.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision<G> {
    ObserveAgain {
        delay: Duration,
        drain_original: bool,
        drain_replacement: bool,
    },
    Discard {
        record_miss: bool,
        replacement_ready: bool,
        replacement_current: bool,
    },
    Report(Report<G>),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Report<G> {
    pub destination: G,
    pub withdrawal: Withdrawal,
    still_limited: bool,
    transcript_advanced: bool,
}

impl<G> Report<G> {
    pub(super) fn can_continue(&self) -> bool {
        self.still_limited && !self.transcript_advanced && self.withdrawal == Withdrawal::Keep
    }

    pub(super) fn input(&self, now_secs: u64) -> RotationInput {
        RotationInput::OriginalCheckResult {
            now_secs,
            still_limited: self.still_limited,
            transcript_advanced: self.transcript_advanced,
            quota_renewed: false,
        }
    }
}

impl Observation {
    pub(super) fn decide<G>(
        self,
        destination: G,
        provider: ProviderKind,
        retries: u64,
    ) -> Decision<G> {
        // A recovered original or new input takes precedence over a missing replacement.
        let missing = self.still_limited
            && !self.transcript_advanced
            && !(self.switching && self.replacement_ready && self.replacement_current);
        if self.switching
            && retries < 8
            && (!self.original_current
                || (missing && (self.replacement_ready || self.replacement_settling)))
        {
            return Decision::ObserveAgain {
                delay: Duration::from_millis(5 * (retries + 1)),
                drain_original: !self.original_current,
                drain_replacement: self.original_current && self.replacement_settling,
            };
        }
        if missing {
            return Decision::Discard {
                record_miss: self.switching,
                replacement_ready: self.replacement_ready,
                replacement_current: self.replacement_current,
            };
        }
        let withdrawal = if self.rewritten && self.still_limited {
            Withdrawal::Changed
        } else if (self.transcript_advanced && provider != ProviderKind::Antigravity)
            || (self.still_limited && self.agy_changed)
        {
            Withdrawal::RecheckLog
        } else {
            Withdrawal::Keep
        };
        Decision::Report(Report {
            destination,
            still_limited: self.still_limited,
            transcript_advanced: self.transcript_advanced,
            withdrawal,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // [limit.safe] Compare the former effect loop for every observation at the retry boundary.
    #[test]
    fn only_a_report_keeps_the_writer_locked() {
        let writer = Mutex::new(());
        for bits in 0..512 {
            let has = |n| bits & (1 << n) != 0;
            let o = Observation {
                switching: has(0),
                replacement_ready: has(1),
                replacement_current: has(2),
                original_current: has(3),
                still_limited: has(4),
                transcript_advanced: has(5),
                rewritten: has(6),
                agy_changed: has(7),
                replacement_settling: has(8),
            };
            for provider in [
                ProviderKind::Claude,
                ProviderKind::Codex,
                ProviderKind::Antigravity,
            ] {
                for retries in 0..=8 {
                    let missing = has(4) && !has(5) && !(has(0) && has(1) && has(2));
                    let result = o.decide(writer.lock().unwrap(), provider, retries);
                    let again = has(0) && (!has(3) || missing && (has(1) || has(8))) && retries < 8;
                    assert_eq!(writer.try_lock().is_ok(), again || missing);
                    match result {
                        Decision::ObserveAgain {
                            delay,
                            drain_original,
                            drain_replacement,
                        } => {
                            assert!(again);
                            assert_eq!(drain_original, !has(3));
                            assert_eq!(drain_replacement, has(3) && has(8));
                            assert_eq!(delay.as_millis(), u128::from(5 * (1 + retries)));
                        }
                        Decision::Discard {
                            record_miss,
                            replacement_ready,
                            replacement_current,
                        } => {
                            assert!(missing && !again);
                            assert_eq!(record_miss, has(0));
                            assert_eq!(replacement_ready, has(1));
                            assert_eq!(replacement_current, has(2));
                        }
                        Decision::Report(report) => {
                            assert!(!again && !missing);
                            assert_eq!(
                                report.input(13),
                                RotationInput::OriginalCheckResult {
                                    now_secs: 13,
                                    still_limited: has(4),
                                    transcript_advanced: has(5),
                                    quota_renewed: false,
                                }
                            );
                            let expected = match (has(4), has(5), has(6), has(7), provider) {
                                (true, _, true, _, _) => Withdrawal::Changed,
                                (true, _, _, true, _)
                                | (_, true, _, _, ProviderKind::Codex | ProviderKind::Claude) => {
                                    Withdrawal::RecheckLog
                                }
                                _ => Withdrawal::Keep,
                            };
                            assert_eq!(report.withdrawal, expected);
                        }
                    }
                }
            }
        }
    }
}
