// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Reconcile non-final readings of one pending reply.
//! Only Home knows the target, owns the text and accepts a final receipt.
use vapor_proto::session_input::Timing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Sending,
    Queued,
    CheckingQueue { since: u64 },
    Confirming { since: u64 },
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observation {
    Inspect,
    Queued,
    Claimed,
    Missing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Watch {
    pub progress: Progress,
    pub cancel: bool,
    pub next: Option<u64>,
}

impl Progress {
    pub fn watch(self, timing: Timing, sample: Observation, now: u64) -> Watch {
        #[cfg(feature = "blood")]
        {
            // Keep the pending key and draft if the policy is unavailable.
            // A manual check can still resolve the original submission.
            self.policy(timing, sample, now).unwrap_or(Watch {
                progress: Self::Unconfirmed,
                cancel: false,
                next: None,
            })
        }
        #[cfg(not(feature = "blood"))]
        self.portable(timing, sample, now)
    }

    #[cfg(feature = "blood")]
    fn policy(self, timing: Timing, sample: Observation, now: u64) -> Option<Watch> {
        let (state, started) = match self {
            Self::Sending => (1, now),
            Self::Queued => (2, now),
            Self::CheckingQueue { since } => (3, since),
            Self::Confirming { since } => (4, since),
            Self::Unconfirmed => (5, now),
        };
        let kind = match timing {
            Timing::Reply => 0,
            Timing::Queue => 1,
            Timing::Steer => 2,
        };
        let event = match sample {
            Observation::Inspect => 0,
            Observation::Queued => 1,
            Observation::Claimed => 2,
            Observation::Missing => 3,
        };
        let bits = crate::blood::reply_watch(state, kind, event, now.saturating_sub(started))?;
        let since = if bits & 8 == 0 { now } else { started };
        let progress = match bits & 7 {
            1 => Self::Sending,
            2 => Self::Queued,
            3 => Self::CheckingQueue { since },
            4 => Self::Confirming { since },
            5 => Self::Unconfirmed,
            _ => return None,
        };
        let next = match (bits >> 5, progress) {
            (0, Self::Unconfirmed) => None,
            (_, Self::Unconfirmed) => return None,
            (1, _) => Some(now.saturating_add(500)),
            (2, _) => Some(now.saturating_add(2_000)),
            _ => return None,
        };
        let cancel = bits & 16 != 0;
        // A failed read must never make a claimed reply withdrawable.
        let can_still_cancel = match sample {
            Observation::Queued => true,
            Observation::Claimed => false,
            Observation::Inspect | Observation::Missing => {
                matches!(self, Self::Queued | Self::CheckingQueue { .. })
            }
        };
        if (sample == Observation::Inspect && progress != self)
            || (cancel
                && (timing == Timing::Steer
                    || !can_still_cancel
                    || !matches!(progress, Self::Queued | Self::CheckingQueue { .. })))
        {
            return None;
        }
        Some(Watch {
            progress,
            cancel,
            next,
        })
    }

    #[cfg(any(test, not(feature = "blood")))]
    fn portable(self, timing: Timing, sample: Observation, now: u64) -> Watch {
        let progress = match sample {
            Observation::Inspect => self,
            Observation::Queued if timing != Timing::Steer => Self::Queued,
            _ if self == Self::Unconfirmed => self,
            _ => {
                let queue = sample == Observation::Missing
                    && matches!(self, Self::Queued | Self::CheckingQueue { .. });
                let since = match self {
                    Self::CheckingQueue { since } if queue => since,
                    Self::Confirming { since } => since,
                    _ => now,
                };
                if now.saturating_sub(since) >= 75_000 {
                    Self::Unconfirmed
                } else if queue {
                    Self::CheckingQueue { since }
                } else {
                    Self::Confirming { since }
                }
            }
        };
        let cancel = timing != Timing::Steer
            && matches!(progress, Self::Queued | Self::CheckingQueue { .. });
        let delay = match progress {
            Self::Unconfirmed => None,
            Self::Queued if timing == Timing::Queue => Some(2_000),
            Self::CheckingQueue { .. } => Some(2_000),
            Self::Confirming { since } if now.saturating_sub(since) >= 3_000 => Some(2_000),
            _ => Some(500),
        };
        Watch {
            progress,
            cancel,
            next: delay.map(|ms| now.saturating_add(ms)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [sessions.open] A lost read leaves cancellation available until
    // a claim reaches Home. A late fresh receipt can restore the queue.
    #[test]
    fn separate_deadlines_for_a_lost_read_and_a_claim() {
        let lost = Progress::Queued.watch(Timing::Queue, Observation::Missing, 2_000);
        assert!(lost.cancel);
        assert_eq!(lost.next, Some(4_000));
        let claim = lost
            .progress
            .watch(Timing::Queue, Observation::Claimed, 77_000);
        assert_eq!(claim.progress, Progress::Confirming { since: 77_000 });
        assert_eq!(claim.next, Some(77_500));
        assert!(!claim.cancel);
        let timeout = claim
            .progress
            .watch(Timing::Queue, Observation::Missing, 152_000);
        assert_eq!(
            timeout,
            Watch {
                progress: Progress::Unconfirmed,
                next: None,
                cancel: false
            }
        );
        let read = timeout
            .progress
            .watch(Timing::Queue, Observation::Queued, 160_000);
        assert!(read.cancel);
        assert_eq!(read.next, Some(162_000));
        assert!(
            !timeout
                .progress
                .watch(Timing::Steer, Observation::Queued, u64::MAX)
                .cancel
        );
    }

    #[test]
    fn agreement_at_every_status_and_deadline_including_clock_reversal() {
        for start in [0u64, 10, 75_000, u64::MAX - 2_000, u64::MAX] {
            for ms in [
                0,
                start.saturating_sub(1),
                start,
                start.saturating_add(1),
                start.saturating_add(2_999),
                start.saturating_add(3_000),
                start.saturating_add(74_999),
                start.saturating_add(75_000),
                u64::MAX,
            ] {
                for timing in [Timing::Reply, Timing::Queue, Timing::Steer] {
                    for state in [
                        Progress::Sending,
                        Progress::Queued,
                        Progress::CheckingQueue { since: start },
                        Progress::Confirming { since: start },
                        Progress::Unconfirmed,
                    ] {
                        for sample in [
                            Observation::Inspect,
                            Observation::Queued,
                            Observation::Missing,
                            Observation::Claimed,
                        ] {
                            let result = state.watch(timing, sample, ms);
                            assert_eq!(result, state.portable(timing, sample, ms));
                            assert!(result.next.is_none_or(|n| n >= ms));
                            assert!(!result.cancel || timing != Timing::Steer);
                            #[cfg(feature = "blood")]
                            assert_eq!(state.policy(timing, sample, ms), Some(result));
                        }
                    }
                }
            }
        }
    }
}
