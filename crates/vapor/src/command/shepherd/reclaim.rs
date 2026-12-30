// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::{Action, HomeReply, HomeRequest, VaporClient, amount, bytes, client, label, wire};
use std::io::Write;
use std::path::Path;
use std::time::Duration;
use vapor_proto::reclaim::{
    Action as Request, DEFAULT_DAYS, MAX_DAYS, Outcome, Project, Report, Run,
};

const INVALID: &str = "Choose one action. Run `vapor shepherd reclaim --help` for the options.";

fn directory(value: &str, missing_ok: bool) -> Result<String, String> {
    let path = Path::new(value);
    path.canonicalize()
        .or_else(|e| {
            if missing_ok && e.kind() == std::io::ErrorKind::NotFound {
                std::path::absolute(path)
            } else {
                Err(e)
            }
        })
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok())
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or_else(|| "Choose a readable checkout folder.".into())
}

pub(super) fn parse(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut mode = None;
    let mut folder = None;
    let mut days = None;
    let mut below = None;
    let mut plan = None;
    let mut json = false;
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or(INVALID)
        };
        match flag.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "--json" if !json => json = true,
            "--dir" if folder.is_none() => folder = Some(value()?),
            "--idle" if days.is_none() => {
                days = Some(
                    value()?
                        .strip_suffix('d')
                        .filter(|n| n.bytes().all(|c| c.is_ascii_digit()))
                        .and_then(|n| n.parse::<u16>().ok())
                        .filter(|n| (1..=MAX_DAYS).contains(n))
                        .ok_or("Give --idle a whole number of days from 1d to 365d.")?,
                );
            }
            "--below" if below.is_none() => {
                below = Some(
                    bytes(&value()?)
                        .filter(|n| *n > 0)
                        .ok_or("Give --below a positive size such as 10GiB.")?,
                );
            }
            "--apply" | "--schedule" if mode.is_none() => {
                plan = Some(value()?.trim().to_owned());
                mode = Some(flag);
            }
            "--dry-run" | "--status" | "--pause" if mode.is_none() => mode = Some(flag),
            _ => return Err(INVALID.into()),
        }
    }
    let mode = mode.as_deref().unwrap_or("--dry-run");
    if (mode == "--schedule") != below.is_some() {
        return Err("Use --schedule and --below together.".into());
    }
    let plan = || {
        plan.filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
            .ok_or("Use the plan ID from `vapor shepherd reclaim --dry-run`.")
    };
    let project = || -> Result<Project, String> {
        Ok(Project {
            directory: directory(folder.as_deref().unwrap_or("."), false)?,
            idle_days: days.unwrap_or(DEFAULT_DAYS),
        })
    };
    let action = match mode {
        "--status" if folder.is_none() && days.is_none() => Request::Status,
        "--pause" if days.is_none() => Request::Pause {
            directory: folder.as_deref().map(|s| directory(s, true)).transpose()?,
        },
        "--dry-run" => Request::Preview {
            project: project()?,
        },
        "--apply" => Request::Apply {
            project: project()?,
            plan: plan()?,
        },
        "--schedule" => Request::Schedule {
            project: project()?,
            plan: plan()?,
            below_bytes: below.ok_or(INVALID)?,
        },
        _ => return Err(INVALID.into()),
    };
    Ok(Action::Reclaim { action, json })
}

fn describe(run: &Run, lines: &mut Vec<String>) {
    lines.push(format!(
        "{} · idle for {}d · checked at {}",
        label(&run.project.directory),
        run.project.idle_days,
        vapor_os::time::rfc3339(run.checked_at_secs)
    ));
    if let Some(n) = run.available_bytes {
        let after = run
            .after_bytes
            .map(|a| format!(", {} after the pass", amount(a)))
            .unwrap_or_default();
        lines.push(format!("{} available{after}.", amount(n)));
    }
    if let Some(why) = &run.reason {
        lines.push(label(why));
    }
    for cache in &run.caches {
        let verb = match cache.outcome {
            Outcome::Skipped => "Skipped",
            Outcome::Eligible => "Eligible",
            Outcome::Removing => "Removal unconfirmed",
            Outcome::Removed => "Removed",
            Outcome::Stopped => "Stopped",
        };
        let estimate = cache
            .estimated_bytes
            .map(|n| format!(" (estimated {})", amount(n)))
            .unwrap_or_default();
        let reason = cache
            .reason
            .as_ref()
            .map(|s| format!("  {}", label(s)))
            .unwrap_or_default();
        lines.push(format!(
            "{verb}  {}{estimate}{reason}",
            label(&cache.relative)
        ));
    }
}

fn text(report: &Report) -> String {
    let mut lines = vec![];
    match report {
        Report::Preview { run, plan } => {
            lines.push("Preview only. Nothing changed.".into());
            describe(run, &mut lines);
            if let Some(id) = plan {
                let idle = format!("--idle {}d", run.project.idle_days);
                let id = label(id);
                lines.push("From this checkout, use the same idle period and plan ID.".into());
                if run.caches.iter().any(|c| c.outcome == Outcome::Eligible) {
                    lines.push(format!("Remove eligible caches once with `vapor shepherd reclaim {idle} --apply {id}`."));
                }
                let paths = run
                    .caches
                    .iter()
                    .filter(|c| c.can_schedule)
                    .map(|c| label(&c.relative))
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(format!(
                    "An hourly schedule covers {paths}, including future builds."
                ));
                lines.push(format!("To schedule removal below your free-space threshold, use `vapor shepherd reclaim {idle} --schedule {id} --below <size>`."));
            }
        }
        Report::Apply { run } => describe(run, &mut lines),
        Report::Status {
            schedules,
            last_apply,
        } => {
            if schedules.is_empty() {
                lines.push("Scheduled cleanup is off.".into());
            }
            for s in schedules {
                let next = if s.suspended() {
                    "Removal unconfirmed or stopped. Inspect the cache, pause, and preview again."
                        .into()
                } else {
                    format!(
                        "next check at {}",
                        vapor_os::time::rfc3339(s.next_check_secs)
                    )
                };
                lines.push(format!(
                    "{} · hourly below {} · idle for {}d · {next}",
                    label(&s.project.directory),
                    amount(s.below_bytes),
                    s.project.idle_days
                ));
                lines.push(format!("  {}", label(&s.caches.join(", "))));
                if let Some(run) = &s.last {
                    describe(run, &mut lines);
                }
            }
            if let Some(run) = last_apply
                && !schedules.iter().any(|s| s.last.as_ref() == Some(run))
            {
                lines.push("Last removal attempt".into());
                describe(run, &mut lines);
            }
        }
    }
    lines.join("\n")
}

pub(super) async fn run(action: Request, json: bool) -> Result<i32, String> {
    const PERSON: &str = "Run this command in your own terminal outside a session.";
    const LOST: &str = "Vapor couldn't confirm the result. Check `vapor shepherd reclaim --status` before retrying.";
    client::require_person_context("Shepherd").map_err(|_| PERSON)?;
    let token = client::local_actor_token(Some(PERSON))?;
    let daemon = VaporClient::local_from_env()?;
    let body = serde_json::to_vec(&HomeRequest::Reclaim {
        action: action.clone(),
    })
    .map_err(|_| INVALID)?;
    let (status, reply) = daemon
        .v2_send(
            "POST",
            wire::ACT,
            Some(&body),
            Some(&token),
            Duration::from_secs(135),
        )
        .await
        .map_err(|_| LOST)?;
    match status {
        200 => {}
        403 => return Err(PERSON.into()),
        404 | 422 | 426 => {
            return Err("Update Vapor and restart the daemon to use disk cleanup.".into());
        }
        _ => return Err(LOST.into()),
    }
    let report = match serde_json::from_slice(&reply) {
        Ok(HomeReply::Reclaim { report }) => report,
        Ok(HomeReply::Refused { say, .. }) => return Err(label(&say)),
        _ => return Err(LOST.into()),
    };
    let exit = match (&action, report.as_ref()) {
        (Request::Preview { project }, Report::Preview { run, .. }) if *project == run.project => 0,
        (Request::Apply { project, .. }, Report::Apply { run }) if *project == run.project => {
            if run.caches.iter().any(|c| c.outcome == Outcome::Stopped) {
                1
            } else if run.caches.iter().any(|c| c.outcome == Outcome::Removed)
                && run
                    .caches
                    .iter()
                    .all(|c| matches!(c.outcome, Outcome::Removed | Outcome::Skipped))
            {
                0
            } else {
                return Err(LOST.into());
            }
        }
        (Request::Status, Report::Status { .. }) => 0,
        (
            Request::Schedule {
                project,
                below_bytes,
                ..
            },
            Report::Status { schedules, .. },
        ) if schedules.iter().any(|s| {
            s.project == *project
                && s.below_bytes == *below_bytes
                && !s.caches.is_empty()
                && !s.suspended()
        }) =>
        {
            0
        }
        (Request::Pause { directory }, Report::Status { schedules, .. })
            if schedules.iter().all(|s| {
                directory
                    .as_ref()
                    .is_some_and(|p| p != &s.project.directory)
            }) =>
        {
            0
        }
        _ => return Err(LOST.into()),
    };
    let text = if json {
        serde_json::to_string(&report).map_err(|_| LOST)?
    } else {
        text(&report)
    };
    writeln!(std::io::stdout().lock(), "{text}").map_err(|e| e.to_string())?;
    Ok(exit)
}

#[cfg(test)]
mod tests {
    use super::*;

    // [shepherd.disk]
    #[test]
    fn preview_is_the_only_default_and_an_incomplete_command_never_grants_permission() {
        let parse = |args: &str| parse(args.split_whitespace().map(str::to_owned));
        let Action::Reclaim {
            action: Request::Preview { project },
            json,
        } = parse("").unwrap()
        else {
            panic!()
        };
        assert!(!json && project.valid());
        assert_eq!(project.idle_days, 7);
        let id = "a".repeat(64);
        for bad in [
            "--apply",
            "--apply bad",
            "--idle 0d",
            "--idle 366d",
            "--idle 30m",
            "--dir . --status",
            "--status --dry-run",
            "--pause --idle 1d",
            "--below 1GiB",
            "--json --json",
            "--dry-run --dry-run",
            "--dir . --dir .",
            "--idle 1d --idle 2d",
            &format!("--apply {id} --dry-run"),
            &format!("--pause --apply {id}"),
            &format!("--schedule {id}"),
            &format!("--schedule {id} --below 0B"),
            &format!("--apply {id} --below 10GiB"),
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(matches!(
            parse(&format!("--schedule {id} --below 1GiB --json --idle 2d")),
            Ok(Action::Reclaim {
                action: Request::Schedule {
                    below_bytes: 1_073_741_824,
                    ..
                },
                json: true
            })
        ));
    }
}
