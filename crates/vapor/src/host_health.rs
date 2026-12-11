// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

pub(crate) fn run() -> Result<i32, String> {
    let sample = vapor_os::host_health::sample().ok_or("Local host health is unavailable")?;
    let json =
        serde_json::to_string_pretty(&sample).map_err(|_| "Cannot encode local host health")?;
    println!("{json}");
    Ok(0)
}

use serde::Serialize;
use std::io::{self, Write};
use std::time::{Duration, Instant};
use vapor_os::host_health::{self, HostHealth, Measurement, RateIssues};

pub(crate) const USAGE: &str =
    "usage: vapor host health [--json] | record --count N [--every-ms M]";

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Recording {
    count: u32,
    every_ms: u32,
}

#[derive(Debug, Eq, PartialEq)]
enum Due {
    Wait(Duration),
    Read,
    Missed(u32),
}

#[derive(Serialize)]
struct Entry<'a> {
    version: u8,
    slot: u32,
    every_ms: u32,
    #[serde(flatten)]
    event: Event<'a>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Event<'a> {
    Sample {
        started_at_unix_ms: u64,
        rate_issues: RateIssues,
        between_windows: Option<RateIssues>,
        sample: &'a HostHealth,
    },
    Gap {
        slots: u32,
        observed_at_unix_ms: Option<u64>,
        reason: &'static str,
    },
}

impl Recording {
    pub(crate) fn parse(mut args: impl Iterator<Item = String>) -> Result<Self, String> {
        let (mut count, mut every_ms) = (None, None);
        while let Some(key) = args.next() {
            let dest = match key.as_str() {
                "--count" if count.is_none() => &mut count,
                "--every-ms" if every_ms.is_none() => &mut every_ms,
                _ => return Err(USAGE.into()),
            };
            let value = args.next().ok_or(USAGE)?;
            if !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(USAGE.into());
            }
            *dest = Some(value.parse::<u32>().map_err(|_| USAGE)?);
        }
        let count = count
            .filter(|n| (1..=3600).contains(n))
            .ok_or("count must be 1 through 3600")?;
        let every_ms = every_ms.unwrap_or(1000);
        if !(1000..=60_000).contains(&every_ms) || count * every_ms > 3_600_000 {
            return Err(
                "every-ms must be 1000 through 60000 and the recording at most one hour".into(),
            );
        }
        Ok(Self { count, every_ms })
    }

    fn due(&self, next: u32, elapsed: Duration) -> Due {
        let period = Duration::from_millis(self.every_ms.into());
        let start = period * next;
        if elapsed < start {
            return Due::Wait(start - elapsed);
        }
        let current =
            (elapsed.as_millis() / u128::from(self.every_ms)).min(u128::from(self.count)) as u32;
        if current > next {
            Due::Missed(current - next)
        } else {
            Due::Read
        }
    }

    pub(crate) fn run(&self) -> Result<i32, String> {
        match self.write(&mut io::stdout().lock()) {
            Ok(()) => Ok(0),
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(0),
            Err(e) => Err(format!("Cannot write host health recording: {e}")),
        }
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        let start = Instant::now();
        let period = Duration::from_millis(self.every_ms.into());
        let mut next = 0;
        let mut previous: Option<Measurement> = None;
        while next < self.count {
            let slot = next;
            match self.due(slot, start.elapsed()) {
                Due::Wait(wait) => std::thread::sleep(wait),
                Due::Missed(count) => {
                    self.emit(output, slot, gap(count, "missed_schedule"))?;
                    next += count;
                    previous = None;
                }
                Due::Read => {
                    let opens = start + period * slot;
                    let current = host_health::read(Some(opens));
                    match sample_event(current.as_ref(), previous.as_ref(), opens + period) {
                        Ok(event) => {
                            self.emit(output, slot, event)?;
                            previous = current;
                        }
                        Err(reason) => {
                            self.emit(output, slot, gap(1, reason))?;
                            previous = None;
                        }
                    }
                    next += 1;
                }
            }
        }
        Ok(())
    }

    fn emit(&self, out: &mut impl Write, slot: u32, event: Event<'_>) -> io::Result<()> {
        let entry = Entry {
            version: 1,
            slot,
            every_ms: self.every_ms,
            event,
        };
        serde_json::to_writer(&mut *out, &entry)?;
        out.write_all(b"\n")?;
        out.flush()
    }
}

fn sample_event<'a>(
    current: Option<&'a Measurement>,
    previous: Option<&Measurement>,
    closes: Instant,
) -> Result<Event<'a>, &'static str> {
    let reading = current.ok_or("reader_unavailable")?;
    if reading.finished_at() >= closes {
        return Err("missed_window");
    }
    let begin = reading.started_at_unix_ms.ok_or("clock_unavailable")?;
    let end = reading
        .sample
        .observed_at_unix_ms
        .ok_or("clock_unavailable")?;
    if clock_changed(begin, end, reading.sample.interval_ms) {
        return Err("clock_changed");
    }
    if let Some(prior) = previous {
        let old_end = prior
            .sample
            .observed_at_unix_ms
            .ok_or("clock_unavailable")?;
        let since = reading.finished_at().duration_since(prior.finished_at());
        if begin < old_end || clock_changed(old_end, end, since.as_millis() as u64) {
            return Err("clock_changed");
        }
    }
    Ok(Event::Sample {
        started_at_unix_ms: begin,
        rate_issues: reading.rate_issues,
        between_windows: previous.map(|prior| reading.issues_since(prior)),
        sample: &reading.sample,
    })
}

fn gap(slots: u32, reason: &'static str) -> Event<'static> {
    Event::Gap {
        slots,
        observed_at_unix_ms: host_health::utc_millis(),
        reason,
    }
}

// Bound UTC-to-monotonic disagreement while allowing small clock corrections.
fn clock_changed(first: u64, last: u64, elapsed: u64) -> bool {
    last.checked_sub(first)
        .is_none_or(|span| span.abs_diff(elapsed) > 1000)
}

#[cfg(test)]
mod recording_tests {
    use super::*;
    #[test]
    fn finite_schedule_waits_and_coalesces_missed_slots() {
        let recorder = Recording {
            count: 6,
            every_ms: 1000,
        };
        assert_eq!(
            recorder.due(2, Duration::from_millis(1950)),
            Due::Wait(Duration::from_millis(50))
        );
        assert_eq!(recorder.due(2, Duration::from_millis(2980)), Due::Read);
        assert_eq!(recorder.due(2, Duration::from_millis(3000)), Due::Missed(1));
        assert_eq!(recorder.due(2, Duration::MAX), Due::Missed(4));
        assert!(clock_changed(100, 99, 10));
        assert!(clock_changed(100, 3001, 500));
        assert!(!clock_changed(100, 351, 250));
    }
    #[test]
    fn requires_an_explicit_bounded_recording() {
        let parse = |s: &str| Recording::parse(s.split_whitespace().map(String::from));
        for bad in [
            "",
            "--count 0",
            "--count 3601",
            "--count 1 --count 2",
            "--count 2 --every-ms 1",
            "--count 61 --every-ms 60000",
            "--count -1",
            "--count 2 --extra 1",
            "--count 1 --every-ms 1001 --every-ms 1002",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(
            parse("--count 3600").unwrap(),
            Recording {
                count: 3600,
                every_ms: 1000
            }
        );
        assert!(parse("--every-ms 60000 --count 60").is_ok());
    }
}
