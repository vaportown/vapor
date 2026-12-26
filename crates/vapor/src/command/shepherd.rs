// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Disk checks and a mission preview work offline. Watching or starting work takes an explicit command.

use crate::client::{self, VaporClient};
use crate::shared::label;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vapor_core::capacity::{Decision, Reason, Request, bytes};
use vapor_os::disk::{self, Space};
use vapor_proto::home::{self as wire, DiskAction, DiskReport, HomeReply, HomeRequest};

const HELP: &str = "\
Check space for a job or schedule a local health check.

  vapor shepherd check --scratch <size|unknown> --reserve <size> [--pending <size>] [--dir <folder>] [--json]
  vapor shepherd watch --reserve <size> --recover <size> [--dir <folder>] [--json]
  vapor shepherd status [--json]
  vapor shepherd pause [--json]
  vapor shepherd mission [--enable] [--folder PATH] [--every 2h]
                         [--model sol|sonnet|opus|neon] [--instructions-stdin] [--json]

  vapor shepherd check --scratch 2GiB --reserve 10GiB --dir target

Use whole numbers with B, KiB, MiB, GiB, or TiB. Give --scratch the
additional space the job needs at its peak. Use unknown if you lack
an estimate. Set --reserve to the space you want to leave free.
Use --pending only for other writes that have yet to use disk space.

The default folder is the current directory. For a missing folder,
Shepherd checks its nearest existing parent. Use the folder
where the job will write, including any redirected build cache.
The check creates nothing, reserves no space, and starts no job.

To watch one folder, run watch in your own terminal outside a session.
Choose a folder that exists, a positive reserve, and a larger recovery
threshold. The daemon samples once a minute. Needs you shows one item
below the reserve. Two readings at or above --recover close it. Dismiss
hides it for this incident. Run pause to stop and forget the watch.
Vapor never deletes files to make room.

Run mission to preview one worker on Sol at low effort every two hours.
Use --instructions-stdin to append project instructions to the brief.
Add --enable to start the first check and keep using your logins.
Repeating it for the same folder returns the mission with its edits and
pause intact. Use vapor mission show ID to read the log and see the next run.
Use vapor mission pause ID to stop new runs. The disk watch is separate.

Check exit codes
  0   Fits
  1   Short of space
  2   Invalid arguments
  3   Unknown estimate or unavailable volume";

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Action {
    Help,
    Mission(Vec<String>),
    Monitor {
        action: DiskAction,
        json: bool,
    },
    Check {
        directory: PathBuf,
        request: Request,
        json: bool,
    },
}

pub(super) fn parse(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let command = args.next();
    let command = match command.as_deref() {
        None | Some("-h" | "--help") => return Ok(Action::Help),
        Some("mission") => {
            let rest: Vec<_> = args.collect();
            return Ok(if rest.iter().any(|a| a == "--help" || a == "-h") {
                Action::Help
            } else {
                Action::Mission(rest)
            });
        }
        Some(cmd @ ("check" | "watch" | "status" | "pause")) => cmd,
        _ => return Err("Run `vapor shepherd --help` for the commands.".into()),
    };
    let mut recover = None;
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
            "-h" | "--help" => return Ok(Action::Help),
            "--json" if !json => json = true,
            _ if command == "status" || command == "pause" => {
                return Err("Only --json is available here.".into());
            }
            "--recover" if command == "watch" && recover.is_none() => {
                recover = Some(size(&value()?)?)
            }
            "--scratch" if command == "check" && scratch.is_none() => {
                let s = value()?;
                scratch = Some(if s == "unknown" {
                    None
                } else {
                    Some(size(&s)?)
                });
            }
            "--reserve" if reserve.is_none() => reserve = Some(size(&value()?)?),
            "--pending" if command == "check" && pending.is_none() => {
                pending = Some(size(&value()?)?)
            }
            "--dir" if directory.is_none() => directory = Some(PathBuf::from(value()?)),
            _ => {
                return Err(format!(
                    "Unexpected or repeated argument for `vapor shepherd {command}`."
                ));
            }
        }
    }
    if matches!(command, "pause" | "status") {
        let action = if command == "pause" {
            DiskAction::Pause
        } else {
            DiskAction::Status
        };
        return Ok(Action::Monitor { action, json });
    }
    let reserve = reserve.ok_or("Use --reserve to say how much space to leave free.")?;
    if command == "watch" {
        let recover = recover.ok_or("Give --recover a size larger than the reserve.")?;
        if reserve == 0 || recover <= reserve {
            return Err("Choose a positive reserve and a larger recovery threshold.".into());
        }
        let directory = std::path::absolute(directory.unwrap_or_else(|| ".".into()))
            .ok()
            .and_then(|path| path.into_os_string().into_string().ok())
            .filter(|s| !s.chars().any(char::is_control))
            .ok_or("Choose a folder with a readable path.")?;
        return Ok(Action::Monitor {
            action: DiskAction::Watch {
                directory,
                reserve_bytes: reserve,
                recover_bytes: recover,
            },
            json,
        });
    }
    let scratch = scratch.ok_or("Give --scratch a size or unknown.")?;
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

fn describe(watch: Option<&DiskReport>) -> String {
    let Some(w) = watch else {
        return "Disk watch is off.".into();
    };
    let reading = match (w.sampled_at_ms, w.available_bytes) {
        (_, Some(free)) => format!("{} available at the last reading.", amount(free)),
        (None, None) => "No recent reading. The daemon checks once a minute.".into(),
        (Some(_), None) => "Space unknown. Check the mount and folder permissions. If you replaced the folder, pause and start a new watch.".into(),
    };
    let condition = if w.update_pending && w.low_since_ms.is_some() {
        " Vapor couldn't save the low-space warning. It will try again."
    } else if w.update_pending {
        " Vapor couldn't save the recovery. It will try again."
    } else if w.low_since_ms.is_some() {
        " Waiting for two recovery readings."
    } else {
        ""
    };
    format!(
        "Watching {}. Reserve {}. Recover at {}. {reading}{condition}",
        label(&w.directory),
        amount(w.reserve_bytes),
        amount(w.recover_bytes)
    )
}

async fn monitor(action: DiskAction, json: bool) -> Result<i32, String> {
    const PERSON: &str = "Run this command in your own terminal outside a session.";
    const LOST: &str = "Vapor couldn't confirm the watch. Run `vapor shepherd status`.";
    client::require_person_context("Shepherd").map_err(|_| PERSON)?;
    let token = client::local_actor_token(Some(PERSON))?;
    let daemon = VaporClient::local_from_env()?;
    let body = serde_json::to_vec(&HomeRequest::DiskWatch { action }).map_err(|e| e.to_string())?;
    let (status, reply) = daemon
        .v2_send(
            "POST",
            wire::ACT,
            Some(&body),
            Some(&token),
            Duration::from_secs(8),
        )
        .await?;
    if status == 403 {
        return Err(PERSON.into());
    }
    if matches!(status, 404 | 422 | 426) {
        return Err(
            "This daemon doesn't support disk watches. Update Vapor and restart the daemon.".into(),
        );
    }
    if status != 200 {
        return Err(LOST.into());
    }
    let watch = match serde_json::from_slice(&reply) {
        Ok(HomeReply::DiskWatch { watch }) => watch,
        Ok(HomeReply::Refused { say, .. }) => return Err(label(&say)),
        _ => return Err(LOST.into()),
    };
    let text = if json {
        serde_json::to_string(&HomeReply::DiskWatch { watch }).map_err(|e| e.to_string())?
    } else {
        describe(watch.as_ref())
    };
    writeln!(std::io::stdout().lock(), "{text}").map_err(|e| e.to_string())?;
    Ok(0)
}

pub(super) async fn run(action: Action) -> Result<i32, String> {
    if let Action::Mission(args) = action {
        return crate::mission::shepherd(&args).await;
    }
    if let Action::Monitor { action, json } = action {
        return monitor(action, json).await;
    }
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
    fn missing_readings_and_retries_have_distinct_next_steps() {
        let mut w = DiskReport {
            directory: "/output".into(),
            reserve_bytes: 1,
            recover_bytes: 2,
            low_since_ms: None,
            sampled_at_ms: None,
            available_bytes: None,
            update_pending: false,
        };
        assert!(describe(Some(&w)).contains("No recent reading"));
        w.sampled_at_ms = Some(10);
        assert!(describe(Some(&w)).contains("Check the mount"));
        w.available_bytes = Some(0);
        assert!(describe(Some(&w)).contains("0 B available"));
        // The same free space can follow either a drop or a recovery.
        w.available_bytes = Some(1);
        w.update_pending = true;
        w.low_since_ms = Some(9);
        let opening = describe(Some(&w));
        assert!(opening.contains("1 B available"));
        assert!(opening.contains("low-space warning") && opening.contains("try again"));
        w.low_since_ms = None;
        let closing = describe(Some(&w));
        assert_ne!(closing, opening);
        assert!(closing.contains("1 B available"));
        assert!(closing.contains("recovery") && closing.contains("try again"));
    }

    #[test]
    fn only_one_value_per_flag_and_no_command_to_launch() {
        let parse = |args: &str| parse(args.split_whitespace().map(str::to_owned));
        for invalid in [
            "run",
            "watch --reserve 1GiB --recover 1GiB",
            "watch --reserve 0B --recover 1B",
            "watch --reserve 1B --recover 2B --scratch 1B",
            "watch --reserve 1B --recover 2B --pending 1B",
            "watch --reserve 1B",
            "status --dir .",
            "pause --json --json",
            "check --reserve 1B --scratch 1B --recover 2B",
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
