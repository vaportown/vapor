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
    let mut worktrees = false;
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or(INVALID)
        };
        match flag.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "--worktrees" if !worktrees => worktrees = true,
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
            "--dry-run" | "--status" | "--pause" | "--resume" if mode.is_none() => {
                mode = Some(flag)
            }
            _ => return Err(INVALID.into()),
        }
    }
    let mode = mode.as_deref().unwrap_or("--dry-run");
    if worktrees && mode == "--status" {
        return Err(INVALID.into());
    }
    if mode == "--schedule" && worktrees && below.is_none() {
        below = Some(u64::MAX);
    }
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
            worktrees,
        })
    };
    let action = match mode {
        "--status" if folder.is_none() && days.is_none() => Request::Status,
        "--resume" | "--pause" if worktrees && days.is_none() => Request::Automatic {
            directory: folder.as_deref().map(|s| directory(s, true)).transpose()?,
            paused: mode == "--pause",
        },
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
    if run.automatic {
        lines.push("Automatic worktree cleanup".into());
    }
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
    for (name, outcome, estimated_bytes, reason) in run
        .caches
        .iter()
        .map(|c| (label(&c.relative), &c.outcome, c.estimated_bytes, &c.reason))
        .chain(run.worktrees.iter().map(|w| {
            (
                describe_tree(&w.worktree),
                &w.outcome,
                w.estimated_bytes,
                &w.reason,
            )
        }))
    {
        let verb = match outcome {
            Outcome::Skipped => "Skipped",
            Outcome::Eligible => "Eligible",
            Outcome::Removing => "Removal unconfirmed",
            Outcome::Removed => "Removed",
            Outcome::Stopped => "Stopped",
        };
        let estimate = estimated_bytes
            .map(|n| format!(" (estimated {})", amount(n)))
            .unwrap_or_default();
        let reason = reason
            .as_ref()
            .map(|s| format!("  {}", label(s)))
            .unwrap_or_default();
        lines.push(format!("{verb}  {name}{estimate}{reason}"));
    }
}

fn describe_tree(tree: &vapor_proto::reclaim::Worktree) -> String {
    format!(
        "{}  {}  {}",
        label(&tree.directory),
        label(&tree.branch),
        label(&tree.head)
    )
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
                if run.project.worktrees {
                    let command = format!("vapor shepherd reclaim --worktrees {idle}");
                    if run.outcomes().any(|o| *o == Outcome::Eligible) {
                        lines.push(format!(
                            "Remove eligible worktrees once with `{command} --apply {id}`."
                        ));
                    }
                    lines.push("A custom schedule replaces automatic cleanup here. It covers only these copies, including those waiting for the idle period.".into());
                    lines.extend(
                        run.worktrees
                            .iter()
                            .filter(|w| w.can_schedule)
                            .map(|w| describe_tree(&w.worktree)),
                    );
                    lines.push(format!("Use `{command} --schedule {id}` to remove them when eligible. Add `--below <size>` to require low disk space."));
                    lines.push("Shepherd keeps branches and session history. Recreate the directory before reopening a session there.".into());
                } else {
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
        }
        Report::Apply { run } => describe(run, &mut lines),
        Report::Status {
            shepherd,
            automatic,
            schedules,
            last_apply,
            worktree_history,
        } => {
            let state = if automatic.suspended {
                "stopped after an interrupted removal"
            } else if automatic.paused {
                "paused"
            } else if !shepherd {
                "off while Shepherd is off or unavailable"
            } else {
                "on, hourly after 7 idle days"
            };
            lines.push(format!("Automatic worktree cleanup is {state}."));
            if *shepherd && automatic.due(u64::MAX) && automatic.next_check_secs > 0 {
                lines.push(format!(
                    "Next check at {}.",
                    vapor_os::time::rfc3339(automatic.next_check_secs)
                ));
            }
            if automatic.suspended || automatic.paused {
                lines.push("Inspect the folders before running `vapor shepherd reclaim --worktrees --resume`.".into());
            }
            for path in &automatic.excluded {
                lines.push(format!("Excluded from automatic cleanup  {}", label(path)));
            }
            if schedules.is_empty() {
                lines.push("No custom schedules.".into());
            }
            for s in schedules {
                let next = if s.suspended() {
                    "Removal unconfirmed or stopped. Inspect the folder, pause, and preview again."
                        .into()
                } else {
                    format!(
                        "next check at {}",
                        vapor_os::time::rfc3339(s.next_check_secs)
                    )
                };
                let threshold = if s.project.worktrees && s.below_bytes == u64::MAX {
                    String::new()
                } else {
                    format!(" below {}", amount(s.below_bytes))
                };
                lines.push(format!(
                    "{} · hourly{threshold} · idle for {}d · {next}",
                    label(&s.project.directory),
                    s.project.idle_days
                ));
                if s.project.worktrees {
                    lines.extend(s.worktrees.iter().map(describe_tree));
                } else {
                    lines.push(format!("  {}", label(&s.caches.join(", "))));
                }
                if let Some(run) = &s.last {
                    describe(run, &mut lines);
                }
            }
            if !worktree_history.is_empty() {
                lines.push("Recent worktree removals and attempts".into());
                for run in worktree_history {
                    describe(run, &mut lines);
                }
            }
            if let Some(run) = last_apply
                && !run.project.worktrees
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
            if run.outcomes().any(|o| *o == Outcome::Stopped) {
                1
            } else if run.outcomes().any(|o| *o == Outcome::Removed)
                && run
                    .outcomes()
                    .all(|o| matches!(o, Outcome::Removed | Outcome::Skipped))
            {
                0
            } else {
                return Err(LOST.into());
            }
        }
        (Request::Status, Report::Status { .. }) => 0,
        (Request::Automatic { directory, paused }, Report::Status { automatic, .. })
            if directory
                .as_ref()
                .map_or(automatic.paused, |p| automatic.excluded.contains(p))
                == *paused =>
        {
            0
        }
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
                && if project.worktrees {
                    !s.worktrees.is_empty()
                } else {
                    !s.caches.is_empty()
                }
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
    fn custom_worktree_schedules_use_a_separate_plan() {
        let parse = |args: &str| parse(args.split_whitespace().map(str::to_owned));
        let id = "a".repeat(64);
        let Ok(Action::Reclaim {
            action: Request::Preview { project },
            ..
        }) = parse("--worktrees")
        else {
            panic!("expected a worktree preview");
        };
        assert_eq!(project.idle_days, 7);
        assert_eq!(serde_json::to_value(project).unwrap()["worktrees"], true);
        assert!(parse(&format!("--worktrees --schedule {id}")).is_ok());
        assert!(
            parse(&format!(
                "--worktrees --idle 2d --below 20GiB --schedule {id}"
            ))
            .is_ok()
        );
        for bad in [
            "--worktrees --worktrees",
            "--worktrees --status",
            "--worktrees --resume --idle 1d",
            "--resume",
            "--resume --pause --worktrees",
            "--worktrees --below 1GiB",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    // [shepherd.disk]
    #[test]
    fn automatic_controls_need_no_plan_and_do_not_recreate_custom_schedules() {
        for (command, expected) in [("--pause", true), ("--resume", false)] {
            let action = parse(
                ["--worktrees", command, "--dir", "."]
                    .into_iter()
                    .map(String::from),
            )
            .unwrap();
            assert!(
                matches!(action, Action::Reclaim { action: Request::Automatic { paused, directory: Some(_) }, .. } if paused == expected)
            );
        }
        let report = Report::Status {
            shepherd: true,
            automatic: Default::default(),
            schedules: vec![],
            last_apply: None,
            worktree_history: vec![],
        };
        assert!(text(&report).contains("Automatic worktree cleanup is on"));
    }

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
