// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! `vapor monitor`: watch a schedule or GitHub Actions run from `vapord` so
//! session wake-ups survive login switches, harness switches, and restarts.

use std::env;
use std::time::{SystemTime, UNIX_EPOCH};

use vapor_core::monitors::{
    DEFAULT_GITHUB_RUN_INTERVAL_SECS, format_checks, format_duration_secs, parse_duration_secs,
    parse_github_run_target, valid_monitor_id, valid_monitor_key, validate_create_request,
};
use vapor_proto::monitors::{
    CompleteMonitorRequest, CreateMonitorRequest, MonitorPhase, MonitorRecord, MonitorRegistration,
    MonitorTarget,
};

use crate::VaporClient;
use crate::shared::label;

const HELP: &str = "Wake an open session on a timer or when a GitHub Actions run finishes.

Closing or resetting the conversation ends its monitors. For work that must
continue, such as checking a beta until approval, use vapor mission create.

  vapor monitor add --in <duration> [--until <duration>] [--label <text>] [--key <key>] [--session <id>] [--json] [--] <prompt...>
  vapor monitor add --every <duration> [--max-checks <n>] [--until <duration>] [--label <text>] [--key <key>] [--session <id>] [--json] [--] <prompt...>
  vapor monitor add --github-run <url | owner/repo#id[@attempt]> [--every <duration>] [--until <duration>] [--label <text>] [--key <key>] [--session <id>] [--json] [--] [prompt...]
  vapor monitor ls [--all] [--session <id>] [--json]
  vapor monitor show <id> [--json]
  vapor monitor done <id> [--note <text>] [--json]
  vapor monitor rm <id> [--json]

Use owner/repo#42@2 or a run URL ending in /attempts/2 to follow only the
second attempt. Without an attempt number, Vapor follows the latest attempt.

The local service keeps watching across login switches and delivers the
`Vapor:` prompt to the same session. A timer wakes the agent to do the check.

Durations use positive numbers with s, m, h, or d (such as 30s, 10m, or 2h).
Retry with --key to get the same active monitor. If the settings differ,
Vapor warns on stderr and keeps the active monitor unchanged. Run `vapor monitor done <id>` once the watched work finishes.";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Plan {
    Help,
    List {
        all: bool,
        session_id: Option<String>,
        json: bool,
    },
    Show {
        id: String,
        json: bool,
    },
    Add {
        request: CreateMonitorRequest,
        json: bool,
    },
    Done {
        id: String,
        note: Option<String>,
        json: bool,
    },
    Remove {
        id: String,
        json: bool,
    },
}

fn parse(args: &[String]) -> Result<Plan, String> {
    let Some(first) = args.first().map(String::as_str) else {
        return Ok(Plan::List {
            all: false,
            session_id: None,
            json: false,
        });
    };
    match first {
        "-h" | "--help" | "help" => Ok(Plan::Help),
        "ls" | "list" => parse_list(&args[1..]),
        "show" => parse_show(&args[1..]),
        "add" => parse_add(&args[1..]),
        "done" => parse_done(&args[1..]),
        "rm" | "cancel" => parse_remove(&args[1..]),
        other => Err(format!(
            "unknown `vapor monitor` subcommand `{other}`. Run `vapor monitor --help`."
        )),
    }
}

fn parse_list(args: &[String]) -> Result<Plan, String> {
    let mut all = false;
    let mut session_id = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(Plan::Help),
            "--all" => all = true,
            "--json" => json = true,
            "--session" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--session requires a session ID".to_owned())?;
                session_id = Some(value.clone());
            }
            other => return Err(format!("unknown flag `{other}` for `vapor monitor ls`")),
        }
        i += 1;
    }
    Ok(Plan::List {
        all,
        session_id,
        json,
    })
}

fn parse_show(args: &[String]) -> Result<Plan, String> {
    let mut id = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Plan::Help),
            "--json" => json = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `vapor monitor show`"));
            }
            raw => {
                if id.is_some() {
                    return Err("specify one monitor ID".to_owned());
                }
                if !valid_monitor_id(raw) {
                    return Err(format!("invalid monitor ID `{raw}`"));
                }
                id = Some(raw.to_owned());
            }
        }
    }
    let id = id.ok_or_else(|| "usage: vapor monitor show <id> [--json]".to_owned())?;
    Ok(Plan::Show { id, json })
}

fn parse_done(args: &[String]) -> Result<Plan, String> {
    let mut id = None;
    let mut note = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(Plan::Help),
            "--json" => json = true,
            "--note" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--note requires text".to_owned())?;
                note = Some(value.clone());
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `vapor monitor done`"));
            }
            raw => {
                if id.is_some() {
                    return Err("specify one monitor ID".to_owned());
                }
                if !valid_monitor_id(raw) {
                    return Err(format!("invalid monitor ID `{raw}`"));
                }
                id = Some(raw.to_owned());
            }
        }
        i += 1;
    }
    let id =
        id.ok_or_else(|| "usage: vapor monitor done <id> [--note <text>] [--json]".to_owned())?;
    Ok(Plan::Done { id, note, json })
}

fn parse_remove(args: &[String]) -> Result<Plan, String> {
    let mut id = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Plan::Help),
            "--json" => json = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `vapor monitor rm`"));
            }
            raw => {
                if id.is_some() {
                    return Err("specify one monitor ID".to_owned());
                }
                if !valid_monitor_id(raw) {
                    return Err(format!("invalid monitor ID `{raw}`"));
                }
                id = Some(raw.to_owned());
            }
        }
    }
    let id = id.ok_or_else(|| "usage: vapor monitor rm <id> [--json]".to_owned())?;
    Ok(Plan::Remove { id, json })
}

fn parse_add(args: &[String]) -> Result<Plan, String> {
    let mut once_in: Option<u64> = None;
    let mut every: Option<u64> = None;
    let mut github_run: Option<MonitorTarget> = None;
    let mut max_checks: Option<u32> = None;
    let mut ttl_secs: Option<u64> = None;
    let mut label_text = String::new();
    let mut key: Option<String> = None;
    let mut session_id: Option<String> = None;
    let mut json = false;
    let mut prompt_words: Vec<String> = Vec::new();
    let mut after_sep = false;

    let mut i = 0;
    while i < args.len() {
        if after_sep {
            prompt_words.push(args[i].clone());
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--" => after_sep = true,
            "-h" | "--help" => return Ok(Plan::Help),
            "--in" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--in requires a duration such as 10m".to_owned())?;
                once_in = Some(parse_duration_secs(value)?);
            }
            "--every" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--every requires a duration such as 10m".to_owned())?;
                every = Some(parse_duration_secs(value)?);
            }
            "--github-run" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--github-run requires a run URL or owner/repo#id".to_owned())?;
                github_run = Some(parse_github_run_target(value)?);
            }
            "--max-checks" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--max-checks requires a positive integer".to_owned())?;
                let parsed = value
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --max-checks `{value}`"))?;
                max_checks = Some(parsed);
            }
            "--until" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--until requires a duration such as 6h or 1d".to_owned())?;
                ttl_secs = Some(parse_duration_secs(value)?);
            }
            "--label" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--label requires text".to_owned())?;
                label_text = value.clone();
            }
            "--key" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--key requires a key".to_owned())?;
                if !valid_monitor_key(value) {
                    return Err(format!(
                        "invalid --key `{value}` (use 1 to 64 ASCII [A-Za-z0-9._:-] characters)"
                    ));
                }
                key = Some(value.clone());
            }
            "--session" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--session requires a session ID".to_owned())?;
                session_id = Some(value.clone());
            }
            "--json" => json = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `vapor monitor add`"));
            }
            word => prompt_words.push(word.to_owned()),
        }
        i += 1;
    }

    let (target, interval_secs, resolved_max_checks) = match (github_run, once_in, every) {
        (Some(_), Some(_), _) => {
            return Err("use --github-run or --in, not both".to_owned());
        }
        (Some(target), None, poll_every) => {
            if max_checks.is_some() {
                return Err("--max-checks does not go with --github-run".to_owned());
            }
            (
                target,
                poll_every.unwrap_or(DEFAULT_GITHUB_RUN_INTERVAL_SECS),
                Some(1),
            )
        }
        (None, Some(_), Some(_)) => {
            return Err(
                "use --in for a one-shot wake or --every for recurring checks, not both".to_owned(),
            );
        }
        (None, Some(delay), None) => {
            if max_checks.is_some_and(|n| n != 1) {
                return Err("--in runs once; use --every with --max-checks".to_owned());
            }
            (MonitorTarget::Timer, delay, Some(1))
        }
        (None, None, Some(interval)) => (MonitorTarget::Timer, interval, max_checks),
        (None, None, None) => {
            return Err(
                "specify --in <duration>, --every <duration>, or --github-run <url>. Run `vapor monitor --help`."
                    .to_owned(),
            );
        }
    };

    let request = CreateMonitorRequest {
        target,
        interval_secs,
        max_checks: resolved_max_checks,
        ttl_secs,
        label: label_text,
        prompt: prompt_words.join(" "),
        key,
        session_id,
    };
    validate_create_request(&request)?;
    Ok(Plan::Add { request, json })
}

fn current_session_id() -> Option<String> {
    env::var("VAPOR_SESSION_ID")
        .ok()
        .filter(|v| !v.trim().is_empty())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn format_next(rec: &MonitorRecord, now: u64) -> String {
    if rec.phase != MonitorPhase::Active {
        return rec
            .detail
            .clone()
            .or_else(|| rec.last_conclusion.clone())
            .unwrap_or_else(|| "-".to_owned());
    }
    let next = match rec.next_check_at_secs {
        Some(at) if at <= now => "due now".to_owned(),
        Some(at) => format!("in {}", format_duration_secs(at.saturating_sub(now))),
        None => "-".to_owned(),
    };
    match rec.last_status.as_deref() {
        Some(status) => format!("{status} ({next})"),
        None => next,
    }
}

fn target_summary(target: &MonitorTarget) -> String {
    target.github_label().unwrap_or_else(|| "timer".into())
}

// Compare the returned settings even with daemons that predate the
// registration header. Never put either prompt in a diagnostic.
fn registration_warning(
    wanted: &MonitorRegistration,
    active: &MonitorRegistration,
    id: &str,
) -> Option<String> {
    let key = wanted.key.as_deref()?;
    if wanted == active {
        return None;
    }
    let describe = |r: &MonitorRegistration| {
        let target = match &r.target {
            MonitorTarget::GithubRun { url, .. } | MonitorTarget::GithubAttempt { url, .. } => {
                url.clone()
            }
            MonitorTarget::Timer => "timer".to_owned(),
        };
        let interval = format_duration_secs(r.interval_secs);
        if matches!(r.target, MonitorTarget::Timer) && r.max_checks == 1 {
            format!("{target} after {interval}")
        } else {
            format!("{target} every {interval}")
        }
    };
    let differences: Vec<_> = [
        (wanted.target != active.target, "target"),
        (wanted.interval_secs != active.interval_secs, "interval"),
        (wanted.ttl_secs != active.ttl_secs, "lifetime"),
        (wanted.max_checks != active.max_checks, "check limit"),
        (wanted.label != active.label, "label"),
        (wanted.prompt != active.prompt, "prompt"),
    ]
    .into_iter()
    .filter_map(|(changed, field)| changed.then_some(field))
    .collect();
    Some(format!(
        "Key {key} already belongs to monitor {id} ({}). You requested {}. The settings differ ({}). Vapor kept {id} unchanged. Use another --key to start a separate monitor.",
        describe(active),
        describe(wanted),
        differences.join(", ")
    ))
}

fn print_detail(rec: &MonitorRecord) {
    let now = now_secs();
    println!("ID:       {}", label(&rec.id));
    println!("Session:  {}", label(&rec.session_id));
    println!("Kind:     {}", rec.kind().as_str());
    println!("Phase:    {}", rec.phase.as_str());
    if !rec.label.is_empty() {
        println!("Label:    {}", label(&rec.label));
    }
    if let MonitorTarget::GithubRun { url, .. } | MonitorTarget::GithubAttempt { url, .. } =
        &rec.target
    {
        println!("Run:      {}", label(url));
    }
    if !rec.prompt.is_empty() {
        println!("Prompt:   {}", label(&rec.prompt));
    }
    println!(
        "Cadence:  {} ({} of {})",
        match rec.target {
            MonitorTarget::Timer if rec.max_checks == 1 => {
                format!("once after {}", format_duration_secs(rec.interval_secs))
            }
            MonitorTarget::Timer => format!("every {}", format_duration_secs(rec.interval_secs)),
            MonitorTarget::GithubRun { .. } | MonitorTarget::GithubAttempt { .. } => {
                format!("poll every {}", format_duration_secs(rec.interval_secs))
            }
        },
        rec.checks_fired,
        format_checks(rec.max_checks)
    );
    println!("Status:   {}", label(&format_next(rec, now)));
    if let Some(err) = &rec.last_error {
        println!("Error:    {}", label(err));
    }
    if let Some(key) = &rec.key {
        println!("Key:      {}", label(key));
    }
}

pub async fn run(args: &[String]) -> Result<i32, String> {
    match parse(args)? {
        Plan::Help => {
            println!("{HELP}");
            Ok(0)
        }
        Plan::List {
            all,
            session_id,
            json,
        } => {
            let client = VaporClient::from_env()?;
            let session = session_id.or_else(current_session_id);
            let records = client.list_monitors(session.as_deref(), all).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&records).map_err(|e| e.to_string())?
                );
                return Ok(0);
            }
            if records.is_empty() {
                println!("No session monitors.");
                return Ok(0);
            }
            let now = now_secs();
            println!(
                "{:<22} {:<10} {:<14} {:<7} {:<24} TARGET / LABEL",
                "ID", "KIND", "PHASE", "CHECKS", "STATUS"
            );
            for rec in records {
                let checks = format!("{}/{}", rec.checks_fired, rec.max_checks);
                let status = format_next(&rec, now);
                let about = if rec.label.is_empty() {
                    target_summary(&rec.target)
                } else if !matches!(rec.target, MonitorTarget::Timer) {
                    format!("{} ({})", rec.label, target_summary(&rec.target))
                } else {
                    rec.label.clone()
                };
                let row = format!(
                    "{:<22} {:<10} {:<14} {:<7} {:<24} {about}",
                    rec.id,
                    rec.kind().as_str(),
                    rec.phase.as_str(),
                    checks,
                    status
                );
                println!("{}", label(&row));
            }
            Ok(0)
        }
        Plan::Show { id, json } => {
            let client = VaporClient::from_env()?;
            let rec = client.get_monitor(&id).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rec).map_err(|e| e.to_string())?
                );
            } else {
                print_detail(&rec);
            }
            Ok(0)
        }
        Plan::Add { mut request, json } => {
            if request.session_id.is_none() {
                request.session_id = current_session_id();
            }
            let client = VaporClient::from_env()?;
            let wanted = validate_create_request(&request)?;
            let rec = client.create_monitor(&request).await?;
            if let Some(warning) = registration_warning(&wanted, &rec.registration(), &rec.id) {
                eprintln!("Warning: {}", label(&warning));
                if !json {
                    return Ok(0);
                }
            }
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rec).map_err(|e| e.to_string())?
                );
            } else {
                let name = if rec.label.is_empty() {
                    target_summary(&rec.target)
                } else {
                    rec.label.clone()
                };
                let summary = match &rec.target {
                    MonitorTarget::Timer if rec.max_checks == 1 => format!(
                        "Scheduled {} ({}, in {}, session {}).",
                        name,
                        rec.id,
                        format_duration_secs(rec.interval_secs),
                        rec.session_id,
                    ),
                    MonitorTarget::Timer => format!(
                        "Monitoring {} ({}, every {}, up to {}, session {}). Run `vapor monitor done {}` when finished.",
                        name,
                        rec.id,
                        format_duration_secs(rec.interval_secs),
                        format_checks(rec.max_checks),
                        rec.session_id,
                        rec.id,
                    ),
                    MonitorTarget::GithubRun { .. } | MonitorTarget::GithubAttempt { .. } => {
                        format!(
                            "Watching {} ({}, polling every {}, session {}).",
                            name,
                            rec.id,
                            format_duration_secs(rec.interval_secs),
                            rec.session_id,
                        )
                    }
                };
                println!(
                    "{} Closing or resetting that session ends the monitor.",
                    label(&summary)
                );
            }
            Ok(0)
        }
        Plan::Done { id, note, json } => {
            let client = VaporClient::from_env()?;
            let rec = client
                .complete_monitor(&id, &CompleteMonitorRequest { note })
                .await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rec).map_err(|e| e.to_string())?
                );
            } else if rec.phase == MonitorPhase::Completed {
                println!("{}", label(&format!("Completed monitor {}.", rec.id)));
            } else {
                println!(
                    "{}",
                    label(&format!(
                        "Monitor {} is already {}.",
                        rec.id,
                        rec.phase.as_str()
                    ))
                );
            }
            Ok(0)
        }
        Plan::Remove { id, json } => {
            let client = VaporClient::from_env()?;
            let rec = client.cancel_monitor(&id).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rec).map_err(|e| e.to_string())?
                );
            } else if rec.phase == MonitorPhase::Cancelled {
                println!("{}", label(&format!("Removed monitor {}.", rec.id)));
            } else {
                println!(
                    "{}",
                    label(&format!(
                        "Monitor {} is already {}.",
                        rec.id,
                        rec.phase.as_str()
                    ))
                );
            }
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_key_warning_shows_both_runs_even_with_the_same_label() {
        let request = |target: &str| {
            let Plan::Add { request, .. } = parse(&vec_s(&[
                "add",
                "--github-run",
                target,
                "--label",
                "Release",
                "--key",
                "release",
                "Private prompt",
            ]))
            .unwrap() else {
                panic!()
            };
            validate_create_request(&request).unwrap()
        };
        let active = request("example/demo#101");
        assert!(
            registration_warning(
                &request("https://github.com/Example/Demo/actions/runs/101"),
                &active,
                "mon-1"
            )
            .is_none()
        );
        let warning = registration_warning(&request("example/demo#202"), &active, "mon-1").unwrap();
        assert!(warning.contains("/101") && warning.contains("/202") && warning.contains("mon-1"));
        assert!(!warning.contains("Private prompt"));
    }

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_timer_one_shot_recurring_and_github_run_monitors() {
        let one_shot = parse(&vec_s(&[
            "add",
            "--in",
            "10m",
            "--label",
            "TestFlight 158",
            "--key",
            "tf-158",
            "Check",
            "build",
            "158.",
        ]))
        .unwrap();
        assert_eq!(
            one_shot,
            Plan::Add {
                request: CreateMonitorRequest {
                    target: MonitorTarget::Timer,
                    interval_secs: 600,
                    max_checks: Some(1),
                    ttl_secs: None,
                    label: "TestFlight 158".into(),
                    prompt: "Check build 158.".into(),
                    key: Some("tf-158".into()),
                    session_id: None,
                },
                json: false,
            }
        );

        let recurring = parse(&vec_s(&[
            "add",
            "--every",
            "5m",
            "--max-checks",
            "12",
            "--until",
            "4h",
            "--",
            "Reload Vapor beta.",
        ]))
        .unwrap();
        assert_eq!(
            recurring,
            Plan::Add {
                request: CreateMonitorRequest {
                    target: MonitorTarget::Timer,
                    interval_secs: 300,
                    max_checks: Some(12),
                    ttl_secs: Some(14_400),
                    label: String::new(),
                    prompt: "Reload Vapor beta.".into(),
                    key: None,
                    session_id: None,
                },
                json: false,
            }
        );

        let gh = parse(&vec_s(&[
            "add",
            "--github-run",
            "https://github.com/vaportown/vapor-mac/actions/runs/52010677056",
            "--every",
            "1m",
            "--json",
        ]))
        .unwrap();
        assert_eq!(
            gh,
            Plan::Add {
                request: CreateMonitorRequest {
                    target: MonitorTarget::GithubRun {
                        host: String::new(),
                        repo: "vaportown/vapor-mac".into(),
                        run_id: 52_010_677_056,
                        url: "https://github.com/vaportown/vapor-mac/actions/runs/52010677056"
                            .into(),
                    },
                    interval_secs: 60,
                    max_checks: Some(1),
                    ttl_secs: None,
                    label: String::new(),
                    prompt: String::new(),
                    key: None,
                    session_id: None,
                },
                json: true,
            }
        );
    }

    #[test]
    fn keeps_the_attempt_from_a_url_or_short_target() {
        for target in [
            "Org/Tool#77@2",
            "https://github.com/org/tool/actions/runs/77/attempts/2",
        ] {
            let Plan::Add { request, .. } =
                parse(&vec_s(&["add", "--github-run", target])).unwrap()
            else {
                panic!()
            };
            assert_eq!(target_summary(&request.target), "org/tool#77@2");
            assert!(matches!(
                request.target,
                MonitorTarget::GithubAttempt {
                    run_id: 77,
                    attempt: 2,
                    ..
                }
            ));
        }
    }

    #[test]
    fn rejects_conflicting_or_missing_monitor_flags() {
        for bad in [
            &["add"][..],
            &["add", "--in", "5m", "--every", "5m", "Check"][..],
            &["add", "--in", "5m"][..],
            &[
                "add",
                "--github-run",
                "vaportown/vapor#1",
                "--max-checks",
                "3",
            ][..],
            &["add", "--every", "5s", "Too fast"][..],
            &["done"][..],
            &["rm", "../bad"][..],
            &["show", "mon/bad"][..],
        ] {
            assert!(parse(&vec_s(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn parses_list_show_done_and_rm() {
        assert_eq!(
            parse(&[]).unwrap(),
            Plan::List {
                all: false,
                session_id: None,
                json: false,
            }
        );
        assert_eq!(
            parse(&vec_s(&["ls", "--all", "--json"])).unwrap(),
            Plan::List {
                all: true,
                session_id: None,
                json: true,
            }
        );
        assert_eq!(
            parse(&vec_s(&["show", "mon-1"])).unwrap(),
            Plan::Show {
                id: "mon-1".into(),
                json: false,
            }
        );
        assert_eq!(
            parse(&vec_s(&["done", "mon-1", "--note", "Approved"])).unwrap(),
            Plan::Done {
                id: "mon-1".into(),
                note: Some("Approved".into()),
                json: false,
            }
        );
        assert_eq!(
            parse(&vec_s(&["cancel", "mon-1", "--json"])).unwrap(),
            Plan::Remove {
                id: "mon-1".into(),
                json: true,
            }
        );
    }
}
