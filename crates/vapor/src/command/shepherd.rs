// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Disk checks and a mission preview work offline. Watching or starting work takes an explicit command.

mod reclaim;

use crate::client::{self, VaporClient};
use crate::shared::label;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vapor_core::capacity::{Decision, Reason, Request, bytes};
use vapor_os::disk::{self, Space};
use vapor_proto::home::{self as wire, DiskAction, DiskReport, HomeReply, HomeRequest};
use vapor_proto::shepherd_sweep::{
    SWEEP_ROUTE, SessionSweepReport, SessionSweepRequest, SweepFinding, SweepReason, SweepRexStatus,
};

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Action {
    Help,
    Mission(Vec<String>),
    Reclaim {
        action: vapor_proto::reclaim::Action,
        json: bool,
    },
    Sweep {
        request: SessionSweepRequest,
        json: bool,
    },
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

fn parse_span_secs(raw: &str, allow_all: bool) -> Option<u64> {
    if allow_all && (raw == "0" || raw.eq_ignore_ascii_case("all")) {
        return Some(0);
    }
    let split = raw.find(|c: char| !c.is_ascii_digit())?;
    let (digits, unit) = raw.split_at(split);
    if digits.is_empty() {
        return None;
    }
    let count: u64 = digits.parse().ok()?;
    if count == 0 {
        return None;
    }
    let factor = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        "w" => 7 * 86_400,
        _ => return None,
    };
    count.checked_mul(factor)
}

fn parse_sweep(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut request = SessionSweepRequest::default();
    let mut seen_since = false;
    let mut seen_stale = false;
    let mut seen_dir = false;
    let mut seen_no_missions = false;
    let mut json = false;
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or_else(|| format!("Give `{flag}` a value."))
        };
        match flag.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "--json" if !json => json = true,
            "--github" if !request.github => request.github = true,
            "--no-missions" if !seen_no_missions => {
                seen_no_missions = true;
                request.include_missions = false;
            }
            "--since" if !seen_since => {
                seen_since = true;
                let raw = value()?;
                request.since_secs = parse_span_secs(&raw, true)
                    .ok_or("Write --since as 30m, 24h, 7d, 2w, or all.")?;
            }
            "--stale" if !seen_stale => {
                seen_stale = true;
                let raw = value()?;
                request.stale_after_secs =
                    parse_span_secs(&raw, false).ok_or("Write --stale as 5m, 30m, 2h, or 1d.")?;
            }
            "--dir" if !seen_dir => {
                seen_dir = true;
                let raw = value()?;
                let abs = std::path::absolute(Path::new(&raw))
                    .ok()
                    .and_then(|p| p.into_os_string().into_string().ok())
                    .filter(|s| !s.chars().any(char::is_control))
                    .ok_or("Choose a folder with a readable path.")?;
                request.folder = Some(abs);
            }
            _ => {
                return Err("Unexpected or repeated argument for `vapor shepherd sweep`.".into());
            }
        }
    }
    if request.github && (seen_dir || seen_no_missions) {
        return Err("Run the account-wide --github check without --dir or --no-missions.".into());
    }
    Ok(Action::Sweep { request, json })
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
        Some("reclaim") => return reclaim::parse(args),
        Some("sweep") => return parse_sweep(args),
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

fn plural(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("{count} {singular}")
    } else {
        format!("{count} {plural}")
    }
}

fn format_reason(reason: &SweepReason) -> String {
    match reason {
        SweepReason::ProcessDead { pid } => format!("process {pid} is dead"),
        SweepReason::PidReused { pid } => format!("pid {pid} was reused"),
        SweepReason::PaneMissingFromRex { block } => format!("Rex pane {block} is gone"),
        SweepReason::StuckInLaunching { age_secs } => format!("stuck launching for {age_secs}s"),
        SweepReason::PaneClosedInRex => "pane closed in Rex".into(),
        SweepReason::GroupClosedInRex => "Rex group closed".into(),
        SweepReason::CutOffMidTurn => "cut off mid-turn".into(),
        SweepReason::SessionFailed { exit_code: Some(c) } => format!("exited with status {c}"),
        SweepReason::SessionFailed { exit_code: None } => "session failed".into(),
        SweepReason::LostWithoutRecovery => "lost without recovery".into(),
        SweepReason::RecoveryExhausted => "automatic recovery exhausted".into(),
        SweepReason::UncommittedChanges { count } => {
            plural(*count, "uncommitted change", "uncommitted changes")
        }
        SweepReason::UntrackedFiles { count } => {
            plural(*count, "untracked file", "untracked files")
        }
        SweepReason::UnpushedCommits { count } => {
            plural(*count, "unpushed commit", "unpushed commits")
        }
        SweepReason::UnmergedCommits {
            branch,
            base,
            count,
        } => format!(
            "{} on {branch} vs {base}",
            plural(*count, "unmerged commit", "unmerged commits")
        ),
        SweepReason::DetachedHeadUnmerged { base, count } => format!(
            "{} vs {base}",
            plural(
                *count,
                "unmerged detached-HEAD commit",
                "unmerged detached-HEAD commits"
            )
        ),
        SweepReason::KeptIgnoredFiles { sample } => format!("kept ignored file ({sample})"),
        SweepReason::BrokenWorktree { detail } => format!("broken worktree ({detail})"),
        SweepReason::FolderMissing => "folder missing".into(),
        SweepReason::OpenPr {
            repo,
            pr,
            draft,
            conflicting,
            checks_failed,
        } => {
            let mut flags = Vec::new();
            if *draft {
                flags.push("draft");
            }
            if *conflicting {
                flags.push("conflicting");
            }
            if *checks_failed {
                flags.push("checks failed");
            }
            if flags.is_empty() {
                format!("open PR {repo}#{pr}")
            } else {
                format!("open PR {repo}#{pr} ({})", flags.join(", "))
            }
        }
        SweepReason::UnackedRevival {
            repo,
            pr,
            action: vapor_proto::TrackedPrAction::MergedFollowup,
        } => format!("pending follow-up after {repo}#{pr} merged"),
        SweepReason::UnackedRevival { repo, pr, .. } => {
            format!("unacknowledged revival for {repo}#{pr}")
        }
        SweepReason::StalledLanding { repo, pr, phase } => {
            format!("landing {repo}#{pr} in {phase}")
        }
        SweepReason::MissingNeedsNotification => "waiting without Needs you item".into(),
        SweepReason::WaitingTooLong { age_secs } => format!("waiting for {age_secs}s"),
        SweepReason::WorkingWithoutUpdate { age_secs } => format!("no update for {age_secs}s"),
        SweepReason::UnresolvedLimit { age_secs } => {
            format!("idle after a usage limit {age_secs}s ago with no recorded switch or reply")
        }
        SweepReason::HandoffUnconfirmed => "handoff delivery unconfirmed".into(),
        SweepReason::Work { work, age_secs } | SweepReason::Upgrade { work, age_secs } => {
            format!("work {work} · {age_secs}s")
        }
        SweepReason::MissionWorkerNoReport => "worker ended without mission log entry".into(),
        SweepReason::MissionNotActive { status } => format!("mission is {status}"),
    }
}

fn describe_finding(f: &SweepFinding) -> String {
    let mut head = format!("[{}] {}", f.severity.as_str(), f.kind.as_str());
    if let Some(id) = &f.session_id {
        head.push_str(&format!("  {}", label(id)));
    }
    if let Some(title) = &f.title {
        head.push_str(&format!("  {}", label(title)));
    }
    let reasons: Vec<String> = f.reasons.iter().map(format_reason).collect();
    let mut lines = vec![head];
    if let Some(folder) = &f.folder {
        lines.push(format!("  folder: {}", label(folder)));
    }
    if !reasons.is_empty() {
        lines.push(format!("  signals: {}", label(&reasons.join("; "))));
    }
    lines.push(format!("  next: {}", label(&f.next_step)));
    lines.join("\n")
}

fn describe_sweep(report: &SessionSweepReport) -> String {
    let rex = match report.rex_status {
        SweepRexStatus::Connected { panes } => {
            format!("Rex connected ({})", plural(panes, "pane", "panes"))
        }
        SweepRexStatus::Disconnected => "Rex disconnected".into(),
        SweepRexStatus::Unknown => "Rex unknown".into(),
    };
    let s = &report.summary;
    let mut out = vec![format!(
        "Session sweep: {} ({} high, {} medium, {} low) across {}, {}, {}, {}, {}, and {}. {}.",
        plural(s.findings_total, "finding", "findings"),
        s.high,
        s.medium,
        s.low,
        plural(s.sessions_scanned, "session", "sessions"),
        plural(s.worktrees_scanned, "worktree", "worktrees"),
        plural(s.prs_scanned, "PR", "PRs"),
        plural(s.landings_scanned, "landing", "landings"),
        plural(s.work_scanned, "work request", "work requests"),
        plural(s.upgrades_scanned, "upgrade", "upgrades"),
        rex
    )];
    let mut network = format!("Network {}.", report.network.state.as_str());
    if let Some(age) = report
        .network
        .last_online_secs
        .and_then(|at| report.checked_at_secs.checked_sub(at))
    {
        network.push_str(&format!(" Last reconnect {age}s ago."));
    }
    out.push(network);
    for id in &report.network_waits {
        out.push(format!(
            "Codex session {} is waiting for the network.",
            label(id)
        ));
    }
    if let Some(skipped) = s.worktrees_skipped {
        if skipped > 0 {
            out.push(format!(
                "Shepherd skipped Git checks for {} after reaching the sweep limit.",
                plural(skipped, "folder", "folders")
            ));
        }
        if s.worktrees_unreadable > 0 {
            out.push(format!(
                "Shepherd could not inspect {}.",
                plural(s.worktrees_unreadable, "folder", "folders")
            ));
        }
    } else if s.worktrees_unreadable > 0 {
        out.push(format!(
            "Git evidence is missing for {}. This count can include skipped checks.",
            plural(s.worktrees_unreadable, "folder", "folders")
        ));
    }
    if s.truncated {
        out.push("Partial sweep. Run vapor shepherd sweep --dir . to check this project.".into());
    }
    if let Some(github) = &report.github {
        out.push(format!(
            "Your GitHub account has {}. {} held, {} archived, {} linked, {} recently updated, {} to review.",
            plural(github.open, "open PR", "open PRs"),
            github.held, github.archived, github.linked, github.recent, github.review.len()
        ));
        for item in &github.review {
            let owner = match item.owner {
                vapor_proto::shepherd_sweep::PrOwner::SessionEnded => "linked session ended",
                vapor_proto::shepherd_sweep::PrOwner::Unknown => "owner unknown",
            };
            let draft = if item.draft { " draft" } else { "" };
            let auto_merge = if item.auto_merge {
                " (auto-merge on)"
            } else {
                ""
            };
            let signal = item.last_signal.map_or_else(String::new, |action| {
                format!(", last signal was {}", action.as_str().replace('_', " "))
            });
            out.push(format!(
                "  {}#{}{draft}{auto_merge} at {}. Updated {}d ago, {owner}{signal}.",
                label(&item.repo),
                item.pr,
                label(&item.head_sha).chars().take(12).collect::<String>(),
                item.age_secs / 86_400
            ));
        }
        if !github.review.is_empty() {
            out.push("Check the latest commit, owner, and review before acting.".into());
        }
    }
    for f in &report.findings {
        out.push(describe_finding(f));
    }
    for u in &report.unknowns {
        out.push(format!(
            "Unknown ({}): {}",
            label(&u.scope),
            label(&u.reason)
        ));
    }
    out.join("\n")
}

async fn sweep(mut request: SessionSweepRequest, json: bool) -> Result<i32, String> {
    if request.exclude_session.is_none()
        && let Ok(id) = std::env::var(crate::swap::SESSION_ID_ENV)
        && !id.trim().is_empty()
    {
        request.exclude_session = Some(id);
    }
    let daemon = VaporClient::local_from_env()?;
    let body = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
    let (status, reply) = crate::shared::send(
        &daemon,
        "POST",
        &format!(
            "{SWEEP_ROUTE}?{}",
            vapor_proto::shepherd_sweep::HANDOFF_QUERY
        ),
        Some(&body),
        Duration::from_secs(if request.github { 60 } else { 25 }),
    )
    .await?;
    if matches!(status, 404 | 422 | 426) {
        return Err(
            "This daemon doesn't support session sweeps. Update Vapor and restart the daemon."
                .into(),
        );
    }
    if status != 200 {
        return Err(format!(
            "The daemon refused the session sweep (HTTP {status})."
        ));
    }
    let report: SessionSweepReport = serde_json::from_slice(&reply)
        .map_err(|_| "Vapor couldn't read the session sweep reply.".to_owned())?;
    let text = if json {
        serde_json::to_string(&report).map_err(|e| e.to_string())?
    } else {
        describe_sweep(&report)
    };
    writeln!(std::io::stdout().lock(), "{text}").map_err(|e| e.to_string())?;
    Ok(0)
}

pub(super) async fn run(action: Action) -> Result<i32, String> {
    if let Action::Mission(args) = action {
        return crate::mission::shepherd(&args).await;
    }
    if let Action::Reclaim { action, json } = action {
        return reclaim::run(action, json).await;
    }
    if let Action::Sweep { request, json } = action {
        return sweep(request, json).await;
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
        print!("{}", crate::embedded_text::shepherd_help()?);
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

    // [shepherd.disk]
    #[test]
    fn an_incomplete_sweep_warns_even_with_zero_findings() {
        let mut report = SessionSweepReport {
            checked_at_secs: 1,
            since_secs: 0,
            stale_after_secs: 0,
            rex_status: SweepRexStatus::Connected { panes: 0 },
            network: Default::default(),
            network_waits: vec![],
            github: None,
            summary: Default::default(),
            findings: vec![],
            unknowns: vec![],
        };
        assert!(!describe_sweep(&report).contains("--dir"));
        report.summary.work_scanned = 1;
        assert!(describe_sweep(&report).contains("1 work request,"));
        report.summary.work_scanned = 2;
        assert!(describe_sweep(&report).contains("2 work requests,"));
        report.summary.truncated = true;
        assert!(describe_sweep(&report).contains("vapor shepherd sweep --dir ."));
        report.summary.worktrees_unreadable = 3;
        let old = serde_json::to_value(&report).unwrap();
        assert!(old["summary"].get("worktrees_skipped").is_none());
        let restored = serde_json::from_value(old).unwrap();
        let legacy = describe_sweep(&restored);
        assert!(legacy.contains("3 folders") && legacy.contains("can include skipped checks"));
        assert!(!legacy.contains("could not inspect"));
        report.summary.worktrees_skipped = Some(2);
        report.summary.worktrees_unreadable = 1;
        let latest = describe_sweep(&report);
        assert!(latest.contains("skipped Git checks for 2 folders"));
        assert!(latest.contains("could not inspect 1 folder."));
        assert!(latest.contains("vapor shepherd sweep --dir ."));
    }

    // [shepherd.disk]
    #[test]
    fn sweep_shows_a_network_wait_after_the_host_reconnects() {
        let report = SessionSweepReport {
            checked_at_secs: 100,
            since_secs: 0,
            stale_after_secs: 0,
            rex_status: SweepRexStatus::Unknown,
            network: vapor_proto::network::Reading {
                state: vapor_proto::network::State::Online,
                since_secs: 90,
                sampled_at_secs: 100,
                last_online_secs: Some(90),
            },
            network_waits: vec!["session-1".into()],
            github: None,
            summary: Default::default(),
            findings: vec![],
            unknowns: vec![],
        };
        let text = describe_sweep(&report);
        assert!(
            text.contains("online") && text.contains("10s ago"),
            "{text}"
        );
        assert!(text.contains("session-1"), "{text}");
    }

    #[test]
    fn sweep_parser_accepts_valid_options_and_rejects_bad_ones() {
        let parse = |args: &str| parse(args.split_whitespace().map(str::to_owned));
        assert_eq!(
            parse("sweep --since 24h --stale 15m --no-missions --json"),
            Ok(Action::Sweep {
                request: SessionSweepRequest {
                    since_secs: 24 * 3600,
                    stale_after_secs: 15 * 60,
                    folder: None,
                    exclude_session: None,
                    include_missions: false,
                    github: false,
                },
                json: true,
            })
        );
        assert_eq!(
            parse("sweep --since all"),
            Ok(Action::Sweep {
                request: SessionSweepRequest {
                    since_secs: 0,
                    ..SessionSweepRequest::default()
                },
                json: false,
            })
        );
        assert_eq!(
            parse("sweep --github --json"),
            Ok(Action::Sweep {
                request: SessionSweepRequest {
                    github: true,
                    ..Default::default()
                },
                json: true,
            })
        );
        for invalid in [
            "sweep --github --github",
            "sweep --github --dir .",
            "sweep --no-missions --github",
            "sweep --since 0m",
            "sweep --stale 0",
            "sweep --stale all",
            "sweep --since 1d --since 2d",
            "sweep --json --json",
            "sweep --unknown",
            "sweep extra",
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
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
