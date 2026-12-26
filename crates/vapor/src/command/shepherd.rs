// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! On-demand advice. No daemon, session, or saved state.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vapor_core::capacity::{Decision, Reason, Request, bytes};
use vapor_os::disk::{self, Space};

const HELP: &str = "\
Check whether a job would leave enough disk space.

  vapor shepherd check --scratch <size|unknown> --reserve <size> [--pending <size>] [--dir <folder>] [--json]

  vapor shepherd check --scratch 2GiB --reserve 10GiB --dir target

Use whole numbers with B, KiB, MiB, GiB, or TiB. Give --scratch the
additional space the job needs at its peak. Use unknown if you lack
an estimate. Set --reserve to the space you want to leave free.
Use --pending only for other writes that have yet to use disk space.

The default folder is the current directory. For a missing folder,
Shepherd checks its nearest existing parent. Use the folder
where the job will write, including any redirected build cache.
The check creates nothing, reserves no space, and starts no job.

Exit codes
  0   Fits
  1   Short of space
  2   Invalid arguments
  3   Unknown estimate or unavailable volume";

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Action {
    Help,
    Check {
        directory: PathBuf,
        request: Request,
        json: bool,
    },
}

pub(super) fn parse(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    match args.next().as_deref() {
        None | Some("--help") => return Ok(Action::Help),
        Some("check") => {}
        _ => return Err("Use `vapor shepherd check --help` to see the disk check.".into()),
    }
    let mut scratch = None;
    let mut reserve = None;
    let mut pending = None;
    let mut directory = None;
    let mut json = false;
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or_else(|| format!("Give `{flag}` a value."))
        };
        let size = |s: &str| {
            bytes(s).ok_or_else(|| format!("Give `{flag}` a whole size such as 512MiB or 2GiB."))
        };
        match flag.as_str() {
            "--scratch" if scratch.is_none() => {
                let s = value()?;
                scratch = Some(if s == "unknown" {
                    None
                } else {
                    Some(size(&s)?)
                });
            }
            "--reserve" if reserve.is_none() => reserve = Some(size(&value()?)?),
            "--pending" if pending.is_none() => pending = Some(size(&value()?)?),
            "--dir" if directory.is_none() => directory = Some(PathBuf::from(value()?)),
            "--json" if !json => json = true,
            _ => return Err("Unexpected or repeated argument for `vapor shepherd check`.".into()),
        }
    }
    let scratch = scratch.ok_or("Give --scratch a size or unknown.")?;
    let reserve = reserve.ok_or("Use --reserve to say how much space to leave free.")?;
    let request = Request::new(scratch, reserve, pending.unwrap_or(0))
        .ok_or("The combined sizes exceed the range of the disk check.")?;
    Ok(Action::Check {
        directory: directory.unwrap_or_else(|| ".".into()),
        request,
        json,
    })
}

#[derive(serde::Serialize)]
struct Report {
    #[serde(flatten)]
    request: Request,
    #[serde(flatten)]
    decision: Decision,
    source: Option<&'static str>,
    available_bytes: Option<u64>,
    age_ms: Option<u64>,
}

impl Report {
    fn read(directory: &Path, request: Request) -> Self {
        let start = Instant::now();
        let reading = measure(directory);
        let available_bytes = reading.map(|r| r.available_bytes);
        Self {
            request,
            decision: request.check(available_bytes),
            source: reading.map(|s| if s.ancestor { "ancestor" } else { "directory" }),
            available_bytes,
            age_ms: reading.map(|_| start.elapsed().as_millis() as u64),
        }
    }

    fn text(&self) -> String {
        let mut line = match self.decision {
            Decision::Fits { remaining_bytes } => {
                format!("Fits. {} would remain.", amount(remaining_bytes))
            }
            Decision::Short {
                remaining_bytes,
                short_by_bytes,
            } => {
                let left = match remaining_bytes {
                    Some(n) => format!("{} would remain.", amount(n)),
                    None => "The writes alone exceed available space.".to_owned(),
                };
                format!("Short by {}. {left}", amount(short_by_bytes))
            }
            Decision::Unknown {
                reason: Reason::Estimate,
            } => "Unknown. Estimate peak additional space and pass it with --scratch.".to_owned(),
            Decision::Unknown {
                reason: Reason::Volume,
            } => {
                "Unknown. Check that --dir names a writable folder on a mounted volume.".to_owned()
            }
        };
        if let (Some(free), Some(age)) = (self.available_bytes, self.age_ms) {
            let location = if self.source == Some("ancestor") {
                " on the nearest existing parent"
            } else {
                ""
            };
            line.push_str(&format!(
                " {} available{location} ({age} ms ago).",
                amount(free)
            ));
        }
        line
    }
}

// A path can lead to an unresponsive mount. Let the CLI return unknown even
// when a filesystem call cannot be interrupted. Never queue a second attempt.
fn measure(path: &Path) -> Option<Space> {
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let path = path.to_owned();
    std::thread::Builder::new()
        .spawn(move || {
            let _ = send.send(disk::space(&path));
        })
        .ok()?;
    receive.recv_timeout(Duration::from_secs(2)).ok()?
}

fn amount(bytes: u64) -> String {
    for (unit, scale) in [
        ("TiB", 1 << 40),
        ("GiB", 1 << 30),
        ("MiB", 1 << 20),
        ("KiB", 1024),
    ] {
        if bytes >= scale {
            return format!("{:.2} {unit}", bytes as f64 / scale as f64);
        }
    }
    format!("{bytes} B")
}

pub(super) fn run(action: Action) -> Result<i32, String> {
    let Action::Check {
        directory,
        request,
        json,
    } = action
    else {
        println!("{HELP}");
        return Ok(0);
    };
    let report = Report::read(&directory, request);
    let text = if json {
        serde_json::to_string(&report).map_err(|e| e.to_string())?
    } else {
        report.text()
    };
    writeln!(std::io::stdout().lock(), "{text}").map_err(|e| e.to_string())?;
    Ok(match report.decision {
        Decision::Fits { .. } => 0,
        Decision::Short { .. } => 1,
        Decision::Unknown { .. } => 3,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_value_per_flag_and_no_command_to_launch() {
        let parse = |args: &str| parse(args.split_whitespace().map(str::to_owned));
        for invalid in [
            "run",
            "check",
            "check --scratch 1GiB",
            "check --reserve 0B",
            "check --scratch 1B --reserve 0B --dir --json",
            "check --scratch 1B --reserve 0B --scratch unknown",
            "check --scratch 1B --reserve 0B --json --json",
            "check --scratch 1B --reserve 0B -- echo",
            "check --scratch 18446744073709551615B --reserve 1B",
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
        assert_eq!(
            parse("check --json --pending 2MiB --reserve 1B --scratch 3KiB"),
            Ok(Action::Check {
                directory: ".".into(),
                request: Request::new(Some(3072), 1, 2 << 20).unwrap(),
                json: true,
            })
        );
    }
}
