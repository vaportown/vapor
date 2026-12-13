// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor prs`: follow reviews, checks, and post-merge work
//! across GitHub, GitLab, Bitbucket, Forgejo/Gitea/Codeberg, Azure DevOps,
//! SourceHut (`sr.ht`), Gerrit, Phabricator/Phorge, Tangled, and AWS CodeCommit.

use crate::VaporClient;
use std::env;
use vapor_core::forge::{
    FORGE_COVERAGE_MATRIX, parse_change_request_target, valid_forge_host, valid_forge_repo,
};
use vapor_proto::{
    ForgeKind, PrFollowupObligation, RegisterTrackedPrRequest, SweepTrackedPrsRequest,
    TrackedPrKind,
};

const SUPPORTED_FORGES: &str =
    "github|gitlab|bitbucket|forgejo|azure_devops|sourcehut|gerrit|phabricator|tangled|codecommit";

const HELP: &str = "Follow an open change across sessions and remember work to do after it merges.

  vapor prs list [--json]
  vapor prs forges [--json]
  vapor prs track <url | owner/repo#number | group/project!number | ~owner/list#number>
                  [--forge <forge>] [--host <hostname>]
                  [--external] [--session <id>]
                  [--followup-repo <repo>] [--followup-goal <text>] [--followup-ref <ref>] [--json]
  vapor prs untrack <id | owner/repo#number | group/project!number> [--json]
  vapor prs sweep [--forge <forge>] [--host <hostname>]
                  [--discover-owner <org>] [--discover-author <user>] [--stale-hours <hours>] [--json]
  vapor prs revivals [--json]
  vapor prs ack <event-key> [--json]

Use track with a full HTTPS URL. Add --external for an upstream change.
To request a reminder after a merge, supply both --followup-repo and
--followup-goal. If the session ends, check revivals and use ack after
you handle a reminder. Tracking a change leaves merging to you.

Run `vapor prs forges` for discovery and merge support on each host.
See docs/forge-coverage.md for credentials and URL examples.";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Plan {
    Help,
    List {
        json: bool,
    },
    Forges {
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
        forge: ForgeKind,
        forge_host: String,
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
        forge: Option<ForgeKind>,
        forge_host: Option<String>,
        discover_owner: Option<String>,
        discover_author: Option<String>,
        stale_after_secs: Option<u64>,
        json: bool,
    },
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
        "forges" | "matrix" => {
            let mut json = false;
            for arg in &args[1..] {
                match arg.as_str() {
                    "--json" => json = true,
                    "-h" | "--help" => return Ok(Plan::Help),
                    other => return Err(format!("unknown flag `{other}` for `vapor prs forges`")),
                }
            }
            Ok(Plan::Forges { json })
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
    let mut raw_target: Option<String> = None;
    let mut forge_hint: Option<ForgeKind> = None;
    let mut host_hint: Option<String> = None;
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
            "--forge" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| format!("--forge requires {SUPPORTED_FORGES}"))?;
                forge_hint = Some(ForgeKind::parse(value).ok_or_else(|| {
                    format!("unknown --forge `{value}` (supported: {SUPPORTED_FORGES})")
                })?);
            }
            "--host" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--host requires a hostname".to_owned())?;
                if !valid_forge_host(value) {
                    return Err(format!("invalid --host `{value}`"));
                }
                host_hint = Some(value.to_ascii_lowercase());
            }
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
                    .ok_or_else(|| "--followup-repo requires a repository path".to_owned())?;
                let valid = [
                    ForgeKind::GitHub,
                    ForgeKind::GitLab,
                    ForgeKind::AzureDevOps,
                    ForgeKind::SourceHut,
                    ForgeKind::Gerrit,
                    ForgeKind::Tangled,
                    ForgeKind::CodeCommit,
                ]
                .into_iter()
                .any(|f| valid_forge_repo(f, value));
                if !valid {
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
                if raw_target.is_some() {
                    return Err("specify only one pull or merge request to track".to_owned());
                }
                raw_target = Some(raw.to_owned());
            }
        }
        i += 1;
    }
    let raw_target = raw_target.ok_or_else(|| {
        "usage: vapor prs track <url | owner/repo#number> [--forge <forge>] [--host <host>] [--external]"
            .to_owned()
    })?;
    let parsed = parse_change_request_target(&raw_target, forge_hint, host_hint.as_deref())?;
    let stored_host = if parsed
        .host
        .eq_ignore_ascii_case(parsed.forge.default_host())
    {
        String::new()
    } else {
        parsed.host
    };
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
        forge: parsed.forge,
        forge_host: stored_host,
        repo: parsed.repo,
        pr: parsed.number,
        url: parsed.url,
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
                    return Err("specify one tracked id or owner/repo#number".to_owned());
                }
                id = Some(raw.to_owned());
            }
        }
    }
    let id = id.ok_or_else(|| "usage: vapor prs untrack <id | owner/repo#number>".to_owned())?;
    Ok(Plan::Untrack { id, json })
}

fn parse_sweep(args: &[String]) -> Result<Plan, String> {
    let mut forge = None;
    let mut forge_host = None;
    let mut discover_owner = None;
    let mut discover_author = None;
    let mut stale_after_secs = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(Plan::Help),
            "--forge" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| format!("--forge requires {SUPPORTED_FORGES}"))?;
                forge = Some(ForgeKind::parse(value).ok_or_else(|| {
                    format!("unknown --forge `{value}` (supported: {SUPPORTED_FORGES})")
                })?);
            }
            "--host" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--host requires a hostname".to_owned())?;
                if !valid_forge_host(value) {
                    return Err(format!("invalid --host `{value}`"));
                }
                forge_host = Some(value.to_ascii_lowercase());
            }
            "--discover-owner" => {
                i += 1;
                discover_owner = Some(
                    args.get(i)
                        .ok_or_else(|| "--discover-owner requires an org or group".to_owned())?
                        .clone(),
                );
            }
            "--discover-author" => {
                i += 1;
                discover_author = Some(
                    args.get(i)
                        .ok_or_else(|| "--discover-author requires a username".to_owned())?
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
        forge,
        forge_host,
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
        Plan::Forges { json } => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(FORGE_COVERAGE_MATRIX)
                        .map_err(|e| e.to_string())?
                );
                return Ok(0);
            }
            println!(
                "{:<26} {:<16} {:<24} {:<28} Self-hosted",
                "Forge", "Discovery", "Landing checks", "Merge and recall"
            );
            for row in FORGE_COVERAGE_MATRIX {
                println!(
                    "{:<26} {:<16} {:<24} {:<28} {}",
                    row.display_name,
                    row.prs_discovery,
                    row.land_watch_and_checks,
                    row.land_merge_and_recall,
                    row.self_hosted
                );
            }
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
                println!("No tracked pull or merge requests.");
                return Ok(0);
            }
            println!(
                "{:<16} {:<12} {:<28} {:<9} {:<8} {:<10} {:<16} FOLLOWUP",
                "ID", "FORGE", "PR", "KIND", "STATE", "FLAGS", "ACTION"
            );
            for rec in records {
                let sep = if rec.forge == ForgeKind::GitLab {
                    '!'
                } else {
                    '#'
                };
                let pr_col = format!("{}{sep}{}", rec.repo, rec.pr);
                let forge_col = if rec.forge_host.is_empty() {
                    rec.forge.as_str().to_owned()
                } else {
                    format!("{}@{}", rec.forge.as_str(), rec.forge_host)
                };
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
                    "{:<16} {:<12} {pr_col:<28} {kind:<9} {:<8} {flags_str:<10} {action:<16} {followup}",
                    rec.id, forge_col, rec.state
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
                    "[{} / {}] {}#{} ({}) key={}\n  {}",
                    packet.forge.as_str(),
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
            forge,
            forge_host,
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
                forge,
                forge_host,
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
                    "Tracking {} {}#{} (id: {}, kind: {}).",
                    record.forge.as_str(),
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
            forge,
            forge_host,
            discover_owner,
            discover_author,
            stale_after_secs,
            json,
        } => {
            let client = VaporClient::from_env()?;
            let req = SweepTrackedPrsRequest {
                forge,
                forge_host,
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
                    "Swept {} tracked request(s) ({} discovered): {} alert(s) queued, {} revival packet(s), {} follow-up(s) triggered.",
                    resp.checked,
                    resp.discovered,
                    resp.notifications_queued,
                    resp.revivals.len(),
                    resp.followups_triggered
                );
                for packet in &resp.revivals {
                    println!(
                        "  Revival needed for {} {}#{} [{}]: {} ({})",
                        packet.forge.as_str(),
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
    fn parses_multi_forge_urls_and_shorthands() {
        let gl = parse(&vec_s(&[
            "track",
            "https://gitlab.com/acme/sub/api/-/merge_requests/42",
            "--external",
        ]))
        .unwrap();
        assert_eq!(
            gl,
            Plan::Track {
                forge: ForgeKind::GitLab,
                forge_host: String::new(),
                repo: "acme/sub/api".into(),
                pr: 42,
                url: "https://gitlab.com/acme/sub/api/-/merge_requests/42".into(),
                kind: TrackedPrKind::External,
                origin_session: None,
                followup: None,
                json: false,
            }
        );

        let fj = parse(&vec_s(&[
            "track",
            "https://codeberg.org/alice/crate/pulls/7",
        ]))
        .unwrap();
        assert!(matches!(
            fj,
            Plan::Track {
                forge: ForgeKind::Forgejo,
                pr: 7,
                ..
            }
        ));

        let ado = parse(&vec_s(&[
            "track",
            "https://dev.azure.com/contoso/web/_git/app/pullrequest/99",
        ]))
        .unwrap();
        assert!(matches!(
            ado,
            Plan::Track {
                forge: ForgeKind::AzureDevOps,
                pr: 99,
                ..
            }
        ));

        assert_eq!(
            parse(&vec_s(&["forges", "--json"])).unwrap(),
            Plan::Forges { json: true }
        );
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
                forge: ForgeKind::GitHub,
                forge_host: String::new(),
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
            "--forge",
            "gitlab",
            "--host",
            "git.corp.example",
            "--discover-owner",
            "acme",
            "--discover-author",
            "alice",
            "--stale-hours",
            "24",
            "--json",
        ]))
        .unwrap();
        assert_eq!(
            plan,
            Plan::Sweep {
                forge: Some(ForgeKind::GitLab),
                forge_host: Some("git.corp.example".into()),
                discover_owner: Some("acme".into()),
                discover_author: Some("alice".into()),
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
