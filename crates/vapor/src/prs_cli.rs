// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor prs`: track, babysit, and sweep internal and external pull requests.

use crate::VaporClient;
use std::env;
use vapor_core::landing::valid_repo;
use vapor_proto::{
    PrFollowupObligation, RegisterTrackedPrRequest, SweepTrackedPrsRequest, TrackedPrKind,
};

const HELP: &str = "Track and babysit open internal and external pull requests in vapord.

  vapor prs list [--json]
  vapor prs track <url | owner/repo#number> [--external] [--session <id>]
                  [--followup-repo <owner/repo>] [--followup-goal <text>] [--followup-ref <ref>] [--json]
  vapor prs untrack <id | owner/repo#number> [--json]
  vapor prs sweep [--discover-owner <org>] [--discover-author <user>] [--stale-hours <hours>] [--json]
  vapor prs revivals [--json]
  vapor prs ack <event-key> [--json]

vapord sweeps tracked pull requests in the background, alerts live owning sessions
(via `/btw` for review feedback and staleness, or main-turn for conflicts, failed
checks, and post-merge follow-ups), persists ground-truth revival packets when the
original session ended, and triggers optional follow-up obligations once a tracked
pull request merges.";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Plan {
    Help,
    List {
        json: bool,
    },
    Revivals {
        json: bool,
    },
    Ack {
        event_key: String,
        json: bool,
    },
    Track {
        repo: String,
        pr: u64,
        url: String,
        kind: TrackedPrKind,
        origin_session: Option<String>,
        followup: Option<PrFollowupObligation>,
        json: bool,
    },
    Untrack {
        id: String,
        json: bool,
    },
    Sweep {
        discover_owner: Option<String>,
        discover_author: Option<String>,
        stale_after_secs: Option<u64>,
        json: bool,
    },
}

fn parse_pr_target(raw: &str) -> Result<(String, u64, String), String> {
    if let Some(rest) = raw.strip_prefix("https://github.com/") {
        let rest = rest.split(['?', '#']).next().unwrap_or("");
        let mut parts = rest.split('/');
        let owner = parts.next().unwrap_or("");
        let name = parts.next().unwrap_or("");
        let kind = parts.next().unwrap_or("");
        let num = parts.next().unwrap_or("");
        let repo = format!("{owner}/{name}");
        if kind == "pull"
            && valid_repo(&repo)
            && let Ok(pr) = num.parse::<u64>()
            && pr > 0
        {
            let repo_lc = repo.to_ascii_lowercase();
            let url = format!("https://github.com/{repo_lc}/pull/{pr}");
            return Ok((repo_lc, pr, url));
        }
        return Err(format!("invalid GitHub pull request URL `{raw}`"));
    }
    if let Some((repo, num)) = raw.rsplit_once('#')
        && valid_repo(repo)
        && let Ok(pr) = num.parse::<u64>()
        && pr > 0
    {
        let repo_lc = repo.to_ascii_lowercase();
        let url = format!("https://github.com/{repo_lc}/pull/{pr}");
        return Ok((repo_lc, pr, url));
    }
    Err(format!(
        "expected a GitHub PR URL or `owner/repo#number`, got `{raw}`"
    ))
}

fn parse(args: &[String]) -> Result<Plan, String> {
    let Some(first) = args.first().map(String::as_str) else {
        return Ok(Plan::List { json: false });
    };
    match first {
        "-h" | "--help" | "help" => Ok(Plan::Help),
        "list" | "ls" => {
            let mut json = false;
            for arg in &args[1..] {
                match arg.as_str() {
                    "--json" => json = true,
                    "-h" | "--help" => return Ok(Plan::Help),
                    other => return Err(format!("unknown flag `{other}` for `vapor prs list`")),
                }
            }
            Ok(Plan::List { json })
        }
        "revivals" => {
            let mut json = false;
            for arg in &args[1..] {
                match arg.as_str() {
                    "--json" => json = true,
                    "-h" | "--help" => return Ok(Plan::Help),
                    other => {
                        return Err(format!("unknown flag `{other}` for `vapor prs revivals`"));
                    }
                }
            }
            Ok(Plan::Revivals { json })
        }
        "ack" => parse_ack(&args[1..]),
        "track" => parse_track(&args[1..]),
        "untrack" | "rm" => parse_untrack(&args[1..]),
        "sweep" => parse_sweep(&args[1..]),
        other => Err(format!(
            "unknown `vapor prs` subcommand `{other}`. Run `vapor prs --help`."
        )),
    }
}

fn parse_ack(args: &[String]) -> Result<Plan, String> {
    let mut event_key = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Plan::Help),
            "--json" => json = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `vapor prs ack`"));
            }
            raw => {
                if event_key.is_some() {
                    return Err("specify one revival event key".to_owned());
                }
                event_key = Some(raw.to_owned());
            }
        }
    }
    let event_key = event_key.ok_or_else(|| "usage: vapor prs ack <event-key>".to_owned())?;
    Ok(Plan::Ack { event_key, json })
}

fn parse_track(args: &[String]) -> Result<Plan, String> {
    let mut target: Option<(String, u64, String)> = None;
    let mut kind = TrackedPrKind::Internal;
    let mut origin_session = None;
    let mut followup_repo = None;
    let mut followup_goal = None;
    let mut followup_ref = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(Plan::Help),
            "--external" => kind = TrackedPrKind::External,
            "--internal" => kind = TrackedPrKind::Internal,
            "--session" => {
                i += 1;
                origin_session = Some(
                    args.get(i)
                        .ok_or_else(|| "--session requires a session id".to_owned())?
                        .clone(),
                );
            }
            "--followup-repo" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--followup-repo requires owner/name".to_owned())?;
                if !valid_repo(value) {
                    return Err(format!("invalid --followup-repo `{value}`"));
                }
                followup_repo = Some(value.to_ascii_lowercase());
            }
            "--followup-goal" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--followup-goal requires text".to_owned())?;
                if value.trim().is_empty() {
                    return Err("--followup-goal must not be empty".to_owned());
                }
                followup_goal = Some(value.trim().to_owned());
            }
            "--followup-ref" => {
                i += 1;
                followup_ref = Some(
                    args.get(i)
                        .ok_or_else(|| "--followup-ref requires a reference".to_owned())?
                        .clone(),
                );
            }
            "--json" => json = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `vapor prs track`"));
            }
            raw => {
                if target.is_some() {
                    return Err("specify only one pull request to track".to_owned());
                }
                target = Some(parse_pr_target(raw)?);
            }
        }
        i += 1;
    }
    let (repo, pr, url) = target.ok_or_else(|| {
        "usage: vapor prs track <url | owner/repo#number> [--external] [--followup-repo <r> --followup-goal <g>]"
            .to_owned()
    })?;
    let followup = match (followup_repo, followup_goal) {
        (Some(target_repo), Some(goal)) => Some(PrFollowupObligation {
            target_repo,
            goal,
            context_ref: followup_ref,
            triggered_at_secs: None,
        }),
        (None, None) if followup_ref.is_none() => None,
        _ => {
            return Err(
                "specify both --followup-repo and --followup-goal when adding a follow-up"
                    .to_owned(),
            );
        }
    };
    Ok(Plan::Track {
        repo,
        pr,
        url,
        kind,
        origin_session,
        followup,
        json,
    })
}

fn parse_untrack(args: &[String]) -> Result<Plan, String> {
    let mut id = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Plan::Help),
            "--json" => json = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `vapor prs untrack`"));
            }
            raw => {
                if id.is_some() {
                    return Err(
                        "specify one tracked pull request id or owner/repo#number".to_owned()
                    );
                }
                id = Some(raw.to_owned());
            }
        }
    }
    let id = id.ok_or_else(|| "usage: vapor prs untrack <id | owner/repo#number>".to_owned())?;
    Ok(Plan::Untrack { id, json })
}

fn parse_sweep(args: &[String]) -> Result<Plan, String> {
    let mut discover_owner = None;
    let mut discover_author = None;
    let mut stale_after_secs = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(Plan::Help),
            "--discover-owner" => {
                i += 1;
                discover_owner = Some(
                    args.get(i)
                        .ok_or_else(|| "--discover-owner requires an org or user".to_owned())?
                        .clone(),
                );
            }
            "--discover-author" => {
                i += 1;
                discover_author = Some(
                    args.get(i)
                        .ok_or_else(|| "--discover-author requires a GitHub username".to_owned())?
                        .clone(),
                );
            }
            "--stale-hours" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--stale-hours requires a positive integer".to_owned())?;
                let hours = value
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --stale-hours `{value}`"))?;
                if hours == 0 {
                    return Err("--stale-hours must be a positive integer".to_owned());
                }
                stale_after_secs = Some(hours.saturating_mul(3600));
            }
            "--json" => json = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `vapor prs sweep`"));
            }
            other => {
                return Err(format!(
                    "unexpected argument `{other}` for `vapor prs sweep`"
                ));
            }
        }
        i += 1;
    }
    Ok(Plan::Sweep {
        discover_owner,
        discover_author,
        stale_after_secs,
        json,
    })
}

fn current_session_id() -> Option<String> {
    env::var("VAPOR_SESSION_ID")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            env::var("VAPOR_TASK_ID")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
}

pub async fn run(args: &[String]) -> Result<i32, String> {
    match parse(args)? {
        Plan::Help => {
            println!("{HELP}");
            Ok(0)
        }
        Plan::List { json } => {
            let client = VaporClient::from_env()?;
            let records = client.list_tracked_prs().await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&records).map_err(|e| e.to_string())?
                );
                return Ok(0);
            }
            if records.is_empty() {
                println!("No tracked pull requests.");
                return Ok(0);
            }
            println!(
                "{:<18} {:<28} {:<9} {:<8} {:<10} {:<18} FOLLOWUP",
                "ID", "PR", "KIND", "STATE", "FLAGS", "ACTION"
            );
            for rec in records {
                let pr_col = format!("{}#{}", rec.repo, rec.pr);
                let kind = rec.kind.as_str();
                let mut flags = Vec::new();
                if rec.is_draft {
                    flags.push("draft");
                }
                if rec.conflicting {
                    flags.push("conflict");
                }
                if rec.checks_failed {
                    flags.push("failed");
                }
                let flags_str = if flags.is_empty() {
                    "-".to_owned()
                } else {
                    flags.join(",")
                };
                let action = rec.last_action.as_str();
                let followup = match &rec.followup {
                    Some(f) if f.triggered_at_secs.is_some() => {
                        format!("[triggered] {}: {}", f.target_repo, f.goal)
                    }
                    Some(f) => format!("{}: {}", f.target_repo, f.goal),
                    None => "-".to_owned(),
                };
                println!(
                    "{:<18} {pr_col:<28} {kind:<9} {:<8} {flags_str:<10} {action:<18} {followup}",
                    rec.id, rec.state
                );
            }
            Ok(0)
        }
        Plan::Revivals { json } => {
            let client = VaporClient::from_env()?;
            let revivals = client.list_pr_revivals().await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&revivals).map_err(|e| e.to_string())?
                );
                return Ok(0);
            }
            if revivals.is_empty() {
                println!("No pending pull request revival packets.");
                return Ok(0);
            }
            for packet in revivals {
                println!(
                    "[{}] {}#{} ({}) key={}\n  {}",
                    packet.action.as_str(),
                    packet.repo,
                    packet.pr,
                    packet.url,
                    packet.event_key,
                    packet.evaluation_prompt
                );
            }
            Ok(0)
        }
        Plan::Ack { event_key, json } => {
            let client = VaporClient::from_env()?;
            let acked = client.ack_pr_revival(&event_key).await?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({ "event_key": event_key, "acknowledged": acked })
                );
            } else if acked {
                println!("Acknowledged revival packet {event_key}.");
            } else {
                println!("Revival packet `{event_key}` was not found or already acknowledged.");
            }
            Ok(0)
        }
        Plan::Track {
            repo,
            pr,
            url,
            kind,
            origin_session,
            followup,
            json,
        } => {
            let client = VaporClient::from_env()?;
            let req = RegisterTrackedPrRequest {
                repo,
                pr,
                url,
                kind,
                origin_session: origin_session.or_else(current_session_id),
                followup,
            };
            let record = client.track_pr(&req).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&record).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "Tracking {}#{} (id: {}, kind: {}).",
                    record.repo,
                    record.pr,
                    record.id,
                    record.kind.as_str()
                );
            }
            Ok(0)
        }
        Plan::Untrack { id, json } => {
            let client = VaporClient::from_env()?;
            let removed = client.untrack_pr(&id).await?;
            if json {
                println!("{}", serde_json::json!({ "id": id, "removed": removed }));
            } else if removed {
                println!("Untracked {id}.");
            } else {
                println!("Tracked pull request `{id}` was not found.");
            }
            Ok(0)
        }
        Plan::Sweep {
            discover_owner,
            discover_author,
            stale_after_secs,
            json,
        } => {
            let client = VaporClient::from_env()?;
            let req = SweepTrackedPrsRequest {
                discover_owner,
                discover_author,
                stale_after_secs,
            };
            let resp = client.sweep_tracked_prs(&req).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "Swept {} tracked pull request(s) ({} discovered): {} alert(s) queued, {} revival packet(s), {} follow-up(s) triggered.",
                    resp.checked,
                    resp.discovered,
                    resp.notifications_queued,
                    resp.revivals.len(),
                    resp.followups_triggered
                );
                for packet in &resp.revivals {
                    println!(
                        "  Revival needed for {}#{} [{}]: {} ({})",
                        packet.repo,
                        packet.pr,
                        packet.action.as_str(),
                        packet.summary,
                        packet.url
                    );
                }
            }
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_url_and_shorthand_targets() {
        assert_eq!(
            parse_pr_target("https://github.com/ystreet/turn-proto/pull/121").unwrap(),
            (
                "ystreet/turn-proto".into(),
                121,
                "https://github.com/ystreet/turn-proto/pull/121".into()
            )
        );
        assert_eq!(
            parse_pr_target("vaportown/vapor#290").unwrap(),
            (
                "vaportown/vapor".into(),
                290,
                "https://github.com/vaportown/vapor/pull/290".into()
            )
        );
        assert!(parse_pr_target("not-a-pr").is_err());
    }

    #[test]
    fn parses_track_with_external_followup_and_rejects_empty_goal() {
        let plan = parse(&vec_s(&[
            "track",
            "ystreet/turn-proto#121",
            "--external",
            "--followup-repo",
            "vaportown/vapor",
            "--followup-goal",
            "Bump turn-proto dependency",
            "--followup-ref",
            "PR#121",
        ]))
        .unwrap();
        assert_eq!(
            plan,
            Plan::Track {
                repo: "ystreet/turn-proto".into(),
                pr: 121,
                url: "https://github.com/ystreet/turn-proto/pull/121".into(),
                kind: TrackedPrKind::External,
                origin_session: None,
                followup: Some(PrFollowupObligation {
                    target_repo: "vaportown/vapor".into(),
                    goal: "Bump turn-proto dependency".into(),
                    context_ref: Some("PR#121".into()),
                    triggered_at_secs: None,
                }),
                json: false,
            }
        );

        assert!(
            parse(&vec_s(&[
                "track",
                "ystreet/turn-proto#121",
                "--followup-repo",
                "vaportown/vapor",
                "--followup-goal",
                "   ",
            ]))
            .is_err()
        );
    }

    #[test]
    fn parses_sweep_revivals_ack_and_rejects_zero_stale_hours() {
        let plan = parse(&vec_s(&[
            "sweep",
            "--discover-owner",
            "vaportown",
            "--discover-author",
            "hraness",
            "--stale-hours",
            "24",
            "--json",
        ]))
        .unwrap();
        assert_eq!(
            plan,
            Plan::Sweep {
                discover_owner: Some("vaportown".into()),
                discover_author: Some("hraness".into()),
                stale_after_secs: Some(24 * 3600),
                json: true,
            }
        );
        assert!(parse(&vec_s(&["sweep", "--stale-hours", "0"])).is_err());
        assert_eq!(
            parse(&vec_s(&["revivals", "--json"])).unwrap(),
            Plan::Revivals { json: true }
        );
        assert_eq!(
            parse(&vec_s(&["ack", "shepherd/pr-1/conflict/abc"])).unwrap(),
            Plan::Ack {
                event_key: "shepherd/pr-1/conflict/abc".into(),
                json: false,
            }
        );
    }
}
