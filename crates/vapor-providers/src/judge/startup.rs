// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One optional clock per request. Only the first process attempt owns
//! its output marker, even when a retry races a late reader.
use std::io::{self, Read};
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use vapor_proto::session_approval::ReviewerStartup;

// spec[impl health.measurement.content] spec[impl health.progress.no-effect]
#[derive(Default, Clone)]
pub struct ReviewClock(Arc<OnceLock<First>>);

enum First {
    Standby,
    Cold {
        start: Instant,
        returned: OnceLock<(Instant, bool)>,
        output: OnceLock<Instant>,
    },
}

impl ReviewClock {
    pub(super) fn standby(&self) {
        let _ = self.0.set(First::Standby);
    }

    pub(super) fn begin(&self, start: Instant) -> Option<Self> {
        self.0
            .set(First::Cold {
                start,
                returned: OnceLock::new(),
                output: OnceLock::new(),
            })
            .ok()?;
        Some(self.clone())
    }

    pub(super) fn returned(&self, at: Instant, started: bool) {
        if let Some(First::Cold { returned, .. }) = self.0.get() {
            let _ = returned.set((at, started));
        }
    }

    fn output(&self, at: Instant) {
        if let Some(First::Cold { output, .. }) = self.0.get() {
            let _ = output.set(at);
        }
    }

    /// The process returning from spawn is separate from the first bytes
    /// observed on stdout. Neither event implies a valid decision.
    #[must_use]
    pub fn snapshot(&self) -> Option<ReviewerStartup> {
        let First::Cold {
            start,
            returned,
            output,
        } = self.0.get()?
        else {
            return Some(ReviewerStartup::Standby);
        };
        let Some(&(end, started)) = returned.get() else {
            return Some(ReviewerStartup::Starting);
        };
        let ms =
            |a: Instant, b: Instant| u64::try_from(b.checked_duration_since(a)?.as_millis()).ok();
        let spawn_ms = ms(*start, end)?;
        Some(if started {
            ReviewerStartup::Started {
                spawn_ms,
                first_output_ms: output.get().and_then(|&at| ms(end, at)),
            }
        } else {
            ReviewerStartup::Failed { spawn_ms }
        })
    }
}

pub(super) struct Output<R>(pub R, pub Option<ReviewClock>);

impl<R: Read> Read for Output<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        if n > 0
            && let Some(clock) = self.1.take()
        {
            clock.output(Instant::now());
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    // spec[verify health.sample.evidence]
    #[test]
    fn startup_does_not_mix_processes_or_assign_an_absent_first_byte() {
        let clock = ReviewClock::default();
        let start = Instant::now();
        let at = |n| start + Duration::from_millis(n);
        assert_eq!(clock.snapshot(), None);
        let first = clock.begin(start).unwrap();
        assert_eq!(clock.snapshot(), Some(ReviewerStartup::Starting));
        first.returned(at(37), true);
        assert!(clock.begin(at(46)).is_none());
        clock.standby();
        assert_eq!(
            clock.snapshot(),
            Some(ReviewerStartup::Started {
                spawn_ms: 37,
                first_output_ms: None
            })
        );
        first.output(at(4978));
        first.output(at(4990));
        assert_eq!(
            clock.snapshot(),
            Some(ReviewerStartup::Started {
                spawn_ms: 37,
                first_output_ms: Some(4941)
            })
        );
        let failed = ReviewClock::default();
        failed.begin(start).unwrap().returned(at(17), false);
        assert_eq!(
            failed.snapshot(),
            Some(ReviewerStartup::Failed { spawn_ms: 17 })
        );
        let ready = ReviewClock::default();
        ready.standby();
        assert!(ready.begin(start).is_none());
        assert_eq!(ready.snapshot(), Some(ReviewerStartup::Standby));
    }
}
